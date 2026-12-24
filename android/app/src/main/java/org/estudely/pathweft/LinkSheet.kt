package org.estudely.pathweft

import android.app.Activity
import android.app.AlertDialog
import android.content.ActivityNotFoundException
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.text.Layout
import android.view.View
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.Toast

/**
 * The check before a link opens (design B): the host whole and large, the full address exactly as
 * it will be opened, the http and encoded-name warnings when they apply, and Copy / Cancel / Open.
 * One sheet at a time for one message; the chat dismisses it on destroy and when the message is
 * retracted. Nothing is loaded or looked up before **Open**, and no address is ever logged.
 */
internal class LinkSheets(private val look: Look) {
    private var dialog: AlertDialog? = null
    /**
     * The 500 ms guard (M1) starts when the dialog's window first has focus, so a tap that lands
     * the moment it appears cannot count. Until then Open, picks and outside touches are ignored
     * too; if focus never comes, 500 ms after `show()` is the fallback, so the guard cannot stick.
     */
    private var shownAt = 0L
    private var focusAt: Long? = null
    private var guardGen = 0

    private fun guarded(): Boolean {
        val start = focusAt
        val now = SystemClock.uptimeMillis()
        return if (start == null) now - shownAt < 500 else now - start < 500
    }

    /** Outside touches cannot cancel the dialog during the guard; Cancel and Back still work at once. */
    private fun guardOutside(shown: AlertDialog) {
        shown.setCanceledOnTouchOutside(false)
        val gen = ++guardGen
        Handler(Looper.getMainLooper()).postDelayed({
            if (shown.isShowing && gen == guardGen) shown.setCanceledOnTouchOutside(true)
        }, 500)
    }

    /** Start the guard for a dialog that has just been shown, at its first window focus. */
    private fun startGuard(shown: AlertDialog) {
        shownAt = SystemClock.uptimeMillis()
        focusAt = null
        guardOutside(shown)
        shown.window?.decorView?.viewTreeObserver?.addOnWindowFocusChangeListener { hasFocus ->
            if (hasFocus && focusAt == null) {
                focusAt = SystemClock.uptimeMillis()
                guardOutside(shown)
            }
        }
    }

    /** The message the showing sheet (or chooser) belongs to. */
    var messageId: String? = null
        private set

    fun showing(): Boolean = dialog?.isShowing == true

    fun dismiss() {
        dialog?.dismiss()
    }

    private fun track(shown: AlertDialog, forMessage: String) {
        dialog = shown
        messageId = forMessage
        shown.setOnDismissListener {
            if (dialog === shown) {
                dialog = null
                messageId = null
            }
        }
    }

    /** Show the sheet for [link]. False (and nothing shown) when a sheet is already up. */
    fun show(activity: Activity, forMessage: String, link: LinkText.Link): Boolean {
        if (showing()) return false
        val column = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(look.px(20f), look.px(16f), look.px(20f), look.px(8f))
        }
        // Host and address always left-to-right and wrapping; nothing is shortened or cut.
        val host = look.label(21f, look.ink, look.bold).apply {
            id = R.id.link_host
            text = link.host
            hyphenationFrequency = Layout.HYPHENATION_FREQUENCY_NONE
            textDirection = View.TEXT_DIRECTION_LTR
            layoutDirection = View.LAYOUT_DIRECTION_LTR
        }
        column.addView(host)
        val warnings = listOfNotNull(
            if (link.http) activity.getString(R.string.link_http) else null,
            if (link.encoded) activity.getString(R.string.link_encoded) else null,
        )
        val warning = look.label(14.5f, look.wait, look.semibold).apply {
            id = R.id.link_warning
            if (warnings.isEmpty()) visibility = View.GONE else text = warnings.joinToString("\n")
            setPadding(0, look.px(8f), 0, 0)
        }
        column.addView(warning)
        column.addView(look.label(13.5f, look.soft, look.semibold).apply {
            text = activity.getString(R.string.link_full)
            setPadding(0, look.px(14f), 0, look.px(2f))
        })
        column.addView(look.label(16f, look.ink).apply {
            id = R.id.link_address
            text = link.url
            hyphenationFrequency = Layout.HYPHENATION_FREQUENCY_NONE
            textDirection = View.TEXT_DIRECTION_LTR
            layoutDirection = View.LAYOUT_DIRECTION_LTR
        })
        column.addView(look.label(14.5f, look.soft).apply {
            text = activity.getString(R.string.link_note)
            setPadding(0, look.px(12f), 0, 0)
        })
        val problem = look.label(14.5f, look.wait, look.semibold).apply {
            id = R.id.link_problem
            visibility = View.GONE
            accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
            setPadding(0, look.px(12f), 0, 0)
        }
        column.addView(problem)
        val scroll = ScrollView(activity).apply {
            isScrollbarFadingEnabled = false
            addView(column)
        }
        val shown = AlertDialog.Builder(activity)
            .setTitle(R.string.link_open_title)
            .setView(scroll)
            .setNeutralButton(R.string.link_copy, null)
            .setNegativeButton(android.R.string.cancel, null)
            .setPositiveButton(R.string.link_open, null)
            .create()
        track(shown, forMessage)
        shown.show()
        startGuard(shown)
        // Open and Copy keep the sheet when they must (no app) or may (copy still to open or cancel).
        shown.getButton(AlertDialog.BUTTON_POSITIVE).apply {
            filterTouchesWhenObscured = true
            setOnClickListener {
                if (guarded()) return@setOnClickListener
                if (open(activity, link)) shown.dismiss() else {
                    problem.text = activity.getString(R.string.link_no_app)
                    problem.visibility = View.VISIBLE
                    scroll.post { scroll.scrollTo(0, problem.top) }
                }
            }
        }
        shown.getButton(AlertDialog.BUTTON_NEUTRAL).setOnClickListener {
            activity.getSystemService(ClipboardManager::class.java)
                .setPrimaryClip(ClipData.newPlainText(activity.getString(R.string.link_copy_label), link.url))
            if (Build.VERSION.SDK_INT <= Build.VERSION_CODES.S_V2) {
                Toast.makeText(activity, R.string.link_copied, Toast.LENGTH_SHORT).show()
            }
        }
        return true
    }

    /**
     * The chooser for several links in one message. The pick is handed back after this dialog has
     * gone, so the sheet (or invite page) for the picked link is the next thing shown.
     */
    fun choose(activity: Activity, forMessage: String, links: List<LinkText.Link>, pick: (LinkText.Link) -> Unit): Boolean {
        if (showing() || links.isEmpty()) return false
        val shown = AlertDialog.Builder(activity)
            .setTitle(R.string.link_choose)
            .setItems(Array(links.size) { links[it].url }, null)
            .setNegativeButton(android.R.string.cancel, null)
            .create()
        track(shown, forMessage)
        shown.show()
        startGuard(shown)
        // Our own item listener (set after show, so AlertDialog's does not dismiss for us): a
        // guarded pick leaves the chooser open and picks nothing; a later pick dismisses it here
        // and hands the link back after the dialog has gone, so its sheet is the next thing shown.
        shown.listView.setOnItemClickListener { _, _, which, _ ->
            if (guarded()) return@setOnItemClickListener
            val link = links[which]
            shown.dismiss()
            activity.window.decorView.post { pick(link) }
        }
        return true
    }

    /**
     * What is sent to the browser (design B): a plain VIEW for the address, browsable, in a new
     * task, with no extras, clip data, referrer or any sender, chat or message detail. Looking for
     * a browser first would need a `<queries>` entry, so a missing handler is caught here instead.
     */
    private fun open(activity: Activity, link: LinkText.Link): Boolean {
        val intent = Intent(Intent.ACTION_VIEW, Uri.parse(link.url))
            .addCategory(Intent.CATEGORY_BROWSABLE)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        return try {
            activity.startActivity(intent)
            true
        } catch (_: ActivityNotFoundException) {
            false
        } catch (_: SecurityException) {
            false
        }
    }
}
