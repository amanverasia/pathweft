package org.estudely.pathweft

import android.app.Activity
import android.app.AlertDialog
import android.app.Dialog
import android.content.res.ColorStateList
import android.graphics.drawable.GradientDrawable
import android.os.Build
import android.view.Gravity
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.view.Window
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ScrollView
import org.json.JSONObject

/** Read the revision at the time of the tap. Background relay checks can move it. */
internal fun Activity.internetChange(command: String, body: JSONObject, done: () -> Unit) {
    internetCall("internet_status") { now ->
        internetCall(command, body.put("revision", now.getLong("revision"))) {
            if (body.optBoolean("enabled")) {
                getSharedPreferences("internet", Activity.MODE_PRIVATE).edit().putBoolean("explained", true).apply()
            }
            done()
        }
    }
}

/**
 * The Turn on sheet (design 4.3): a bottom sheet in the colours of the app, with the short honest consent first.
 * **Read more** opens the full explanation, and **Show less** closes it. **Turn on** sets `explained`, as the old dialog did, through
 * [internetChange]. With [enabled] already on, the sheet only shows the explanation (How it works).
 */
/** The one Turn on sheet that may be open at a time, so two taps can never stack two sheets. */
private var internetSheet: java.lang.ref.WeakReference<Dialog>? = null

internal fun Activity.explainInternet(enabled: Boolean = false, turnedOn: () -> Unit) {
    if (isFinishing || isDestroyed) return
    if (internetSheet?.get()?.let { it.isShowing && it.ownerActivity?.isDestroyed == false } == true) return
    val look = Look(this)
    val dialog = Dialog(this).apply {
        requestWindowFeature(Window.FEATURE_NO_TITLE)
        // No drawn title bar, but TalkBack names the window after this.
        setTitle(if (enabled) getString(R.string.internet_how_title) else getString(R.string.internet_explain))
    }
    internetSheet = java.lang.ref.WeakReference(dialog)
    dialog.setOwnerActivity(this)
    fun iconRow(icon: Int, text: String): View = LinearLayout(this).apply {
        gravity = Gravity.CENTER_VERTICAL
        setPadding(0, look.px(5f), 0, look.px(5f))
        addView(ImageView(context).apply {
            setImageResource(icon)
            imageTintList = ColorStateList.valueOf(look.live)
            importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
        }, LinearLayout.LayoutParams(look.px(24f), look.px(24f)).apply { marginEnd = look.px(14f) })
        addView(look.internetRunning(look.ink).apply { setText(text) }, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f))
    }
    val handle = View(this).apply {
        background = GradientDrawable().apply { cornerRadius = look.dp(2f); setColor(look.none) }
        importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
    }
    val full = look.internetRunning(look.soft).apply {
        setText(R.string.internet_explanation)
        visibility = if (enabled) View.VISIBLE else View.GONE
        setPadding(0, look.px(8f), 0, look.px(4f))
    }
    val scrollView = CappedSheetScrollView(this)
    fun scrollTo(view: View) {
        scrollView.post {
            var y = 0
            var current: View? = view
            while (current != null && current !== scrollView) { y += current.top; current = current.parent as? View }
            scrollView.smoothScrollTo(0, y)
        }
    }
    val readMore = look.label(16f, look.live, look.semibold).apply {
        letterSpacing = -0.008f
        gravity = Gravity.CENTER_VERTICAL
        minimumHeight = look.px(48f)
        background = look.internetPressed(null)
        isClickable = true
        isFocusable = true
        fun describe(open: Boolean) {
            // The label says what the next tap does; TalkBack also hears whether the text is open.
            val label = getString(if (open) R.string.internet_show_less else R.string.internet_read_more)
            val state = getString(if (open) R.string.internet_expanded else R.string.internet_collapsed)
            text = label
            if (Build.VERSION.SDK_INT >= 30) {
                contentDescription = label
                stateDescription = state
            } else {
                contentDescription = "$label, $state"
            }
        }
        describe(open = false)
        setOnClickListener {
            val opening = full.visibility != View.VISIBLE
            full.visibility = if (opening) View.VISIBLE else View.GONE
            describe(opening)
            if (Build.VERSION.SDK_INT < 30) {
                @Suppress("DEPRECATION")
                announceForAccessibility(getString(if (opening) R.string.internet_expanded else R.string.internet_collapsed))
            }
            if (opening) scrollTo(full)
        }
    }
    val column = LinearLayout(this).apply {
        orientation = LinearLayout.VERTICAL
        gravity = Gravity.CENTER_HORIZONTAL
        setPadding(look.px(20f), look.px(12f), look.px(20f), look.px(20f))
        addView(handle, LinearLayout.LayoutParams(look.px(32f), look.px(4f)).apply { bottomMargin = look.px(14f) })
        val inner = LinearLayout(context).apply {
            orientation = LinearLayout.VERTICAL
            addView(look.label(20f, look.ink, look.semibold).apply {
                letterSpacing = -0.018f
                setText(if (enabled) R.string.internet_how_title else R.string.internet_explain)
                look.heading(this)
            })
            addView(look.internetRunning(look.soft).apply {
                setText(R.string.internet_turn_on_body)
                setPadding(0, look.px(8f), 0, look.px(6f))
            })
            addView(iconRow(R.drawable.ic_internet_lock, getString(R.string.internet_relays_cant_read)))
            addView(iconRow(R.drawable.ic_internet_eye, getString(R.string.internet_relays_see_line)))
            addView(iconRow(R.drawable.ic_internet_cloud, getString(R.string.internet_relays_run)))
            if (!enabled) addView(readMore)
            addView(full, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
            if (enabled) {
                addView(look.internetFilledButton(context, getString(R.string.internet_done)) { dialog.dismiss() },
                    LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = look.px(16f) })
            } else {
                addView(look.internetFilledButton(context, getString(R.string.internet_enable)) {
                    dialog.dismiss()
                    internetChange("internet_configure", JSONObject().put("enabled", true), turnedOn)
                }.apply { filterTouchesWhenObscured = true }, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = look.px(16f) })
                addView(look.internetTextButton(context, getString(R.string.internet_not_now), look.live) { dialog.dismiss() },
                    LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = look.px(4f) })
            }
        }
        addView(inner, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
    }
    val sheetBg = GradientDrawable().apply {
        shape = GradientDrawable.RECTANGLE
        cornerRadii = floatArrayOf(look.dp(20f), look.dp(20f), look.dp(20f), look.dp(20f), 0f, 0f, 0f, 0f)
        setColor(look.ground)
    }
    column.background = sheetBg
    scrollView.addView(column)
    dialog.setContentView(scrollView)
    dialog.window?.apply {
        setLayout(MATCH_PARENT, WRAP_CONTENT)
        setGravity(Gravity.BOTTOM)
        setBackgroundDrawable(android.graphics.drawable.ColorDrawable(0))
        @Suppress("DEPRECATION") addFlags(android.view.WindowManager.LayoutParams.FLAG_DIM_BEHIND)
        attributes = attributes.apply { dimAmount = 0.45f }
    }
    dialog.setOnDismissListener { if (internetSheet?.get() === dialog) internetSheet = null }
    dialog.show()
}

/**
 * A bottom-sheet scroll container that caps its own height at 85% of the current display height during
 * every measure pass — including after rotation and with cutouts or 200% text — using the real width
 * handed to it by the window.
 */
internal class CappedSheetScrollView(context: android.content.Context) : ScrollView(context) {
    override fun onMeasure(widthMeasureSpec: Int, heightMeasureSpec: Int) {
        val max = (resources.displayMetrics.heightPixels * 0.85).toInt()
        val capped = when (MeasureSpec.getMode(heightMeasureSpec)) {
            MeasureSpec.EXACTLY -> MeasureSpec.makeMeasureSpec(MeasureSpec.getSize(heightMeasureSpec).coerceAtMost(max), MeasureSpec.EXACTLY)
            MeasureSpec.AT_MOST -> MeasureSpec.makeMeasureSpec(MeasureSpec.getSize(heightMeasureSpec).coerceAtMost(max), MeasureSpec.AT_MOST)
            else -> MeasureSpec.makeMeasureSpec(max, MeasureSpec.AT_MOST)
        }
        super.onMeasure(widthMeasureSpec, capped)
    }
}

/** One relay-change dialog at a time, as [showApproval] does, so two taps can never stack two dialogs. */
private var relayChangeDialog: java.lang.ref.WeakReference<AlertDialog>? = null

/** The existing relay-change consent, shared by the requests page and the person page. */
internal fun Activity.showRelayChange(row: JSONObject, name: String, done: () -> Unit = {}) {
    if (isFinishing || isDestroyed) return
    if (relayChangeDialog?.get()?.let { it.isShowing && it.ownerActivity?.isDestroyed == false } == true) return
    fun decide(approve: Boolean) {
        internetCall("internet_relay_change_decide",
            JSONObject().put("public_key", row.getString("public_key")).put("approve", approve)) { done() }
    }
    val message = listOfNotNull(getString(R.string.internet_change_help, name, row.hosts()),
        getString(R.string.internet_new).takeIf { row.getJSONArray("new_relays").length() > 0 })
    val dialog = AlertDialog.Builder(this).setTitle(R.string.internet_change).setMessage(message.joinToString("\n\n"))
        .setPositiveButton(R.string.internet_agree) { _, _ -> decide(true) }
        .setNegativeButton(R.string.internet_refuse) { _, _ -> decide(false) }.create()
    relayChangeDialog = java.lang.ref.WeakReference(dialog)
    dialog.setOwnerActivity(this)
    dialog.setOnDismissListener { if (relayChangeDialog?.get() === dialog) relayChangeDialog = null }
    dialog.show()
}

internal fun Activity.activeInvites(invites: List<JSONObject>, refresh: () -> Unit) {
    val look = Look(this)
    val list = LinearLayout(this).apply {
        orientation = LinearLayout.VERTICAL
        val pad = look.px(20f)
        setPadding(pad, pad, pad, pad)
    }
    val dialog = AlertDialog.Builder(this).setTitle(R.string.internet_invites)
        .setView(ScrollView(this).apply { addView(list) }).create()
    for (row in invites) {
        list.addView(look.internetRunning(look.ink).apply {
            text = getString(R.string.internet_expires, relative(row.getLong("expires")))
        })
        list.addView(look.internetTextButton(this, getString(R.string.internet_cancel_invite), look.wait) {
            val id = row.getString("id")
            internetCall("internet_invite_revoke", JSONObject().put("id", id)) {
                InviteClipboard.revoked(this, id)
                InviteNames.remove(this, id)
                dialog.dismiss()
                refresh()
            }
        }, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
    }
    dialog.show()
}
