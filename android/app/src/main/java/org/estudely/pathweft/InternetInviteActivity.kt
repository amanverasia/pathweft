package org.estudely.pathweft

import android.app.Activity
import android.app.AlertDialog
import android.content.*
import android.graphics.Bitmap
import android.graphics.Color
import android.os.Bundle
import android.text.SpannableStringBuilder
import android.text.style.TtsSpan
import android.view.View
import android.view.WindowManager
import android.widget.*
import org.json.JSONObject
import java.net.URI

internal fun JSONObject.hosts(): String {
    val urls = getJSONArray("relays")
    return (0 until urls.length()).joinToString(", ") { URI(urls.getString(it)).host.orEmpty() }
}

internal class InternetInviteActivity : InternetPage() {
    private var created: JSONObject? = null
    private var resumed = false
    private var generation = 0
    private var missing = 0
    private val refresh = Runnable { validate() }
    private val deadline = Runnable { checkExpiry() }

    override fun onCreate(state: Bundle?) {
        window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        super.onCreate(state)
        setHeadTitle(R.string.internet_invite)
        if (intent.getBooleanExtra("create", false)) {
            // Keep secrets in memory across configuration changes only.
            created = lastNonConfigurationInstance as? JSONObject ?: if (BuildConfig.DEBUG) pictureCreated else null
            if (state != null && created == null) unavailable()
            else if (created == null) internetCall("internet_status", failed = ::finish) {
                val model = InternetModel(it)
                if (model.state == "on") internetCall("internet_invite_create", failed = ::finish) { result ->
                    created = result
                    if (resumed) validate()
                } else {
                    Toast.makeText(this, getString(R.string.add_person_retry, internetLabel(model)), Toast.LENGTH_LONG).show()
                    finish()
                }
            }
        } else {
            startActivity(Intent(this, AddPersonActivity::class.java))
            finish()
        }
    }

    override fun onRetainNonConfigurationInstance(): Any? = created

    override fun onResume() {
        super.onResume()
        resumed = true
        validate()
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (hasFocus) InviteClipboard.expire(this)
    }

    override fun onPause() {
        resumed = false
        generation++
        column.removeCallbacks(refresh)
        column.removeCallbacks(deadline)
        if (created != null) hideInvite()
        super.onPause()
    }

    private fun hideInvite() {
        column.removeAllViews()
    }

    private fun unavailable() {
        created = null
        column.removeCallbacks(refresh)
        column.removeCallbacks(deadline)
        hideInvite()
        column.addView(look.internetRunning(look.ink).apply {
            text = getString(R.string.internet_invite_unavailable)
            setPadding(look.px(20f), look.px(14f), look.px(20f), look.px(12f))
            accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
        })
        column.addView(look.internetFilledButton(this, getString(R.string.internet_done)) { finish() },
            LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT).apply {
                setMargins(look.px(20f), 0, look.px(20f), 0)
            })
    }

    private fun checkExpiry(): Boolean {
        val result = created ?: return false
        val remaining = result.getLong("expires") * 1000 - System.currentTimeMillis()
        column.removeCallbacks(deadline)
        if (remaining <= 0) {
            InviteClipboard.expire(this)
            unavailable()
            return false
        }
        column.postDelayed(deadline, remaining)
        return true
    }

    private fun validate(action: (() -> Unit)? = null) {
        if (!resumed || !checkExpiry()) return
        val result = created ?: return
        column.removeCallbacks(refresh)
        val request = ++generation
        (if (BuildConfig.DEBUG) pictureStatus else null)?.let { pictured ->
            if (result.inviteActiveCheck(pictured)) {
                missing = 0
                if (column.childCount == 0) share(result)
                column.postDelayed(refresh, 3000)
                action?.invoke()
            } else {
                hideInvite()
                if (++missing < 6) column.postDelayed(refresh, 500) else unavailable()
            }
            return
        }
        internetCall("internet_status", failed = {
            if (request == generation && created != null) unavailable()
        }) { status ->
            if (request != generation || !checkExpiry()) return@internetCall
            if (result.inviteActive(status, System.currentTimeMillis() / 1000)) {
                missing = 0
                if (column.childCount == 0) share(result)
                column.postDelayed(refresh, 3000)
                action?.invoke()
            } else {
                // Creation can return before the worker refreshes its summary.
                hideInvite()
                if (++missing < 6) column.postDelayed(refresh, 500)
                else {
                    if (InternetModel(status).state == "on") {
                        InviteClipboard.revoked(this, result.getString("id"))
                    }
                    unavailable()
                }
            }
        }
    }

    private fun share(result: JSONObject) {
        // The invite itself is unchanged: Share, Copy and the QR send what they sent before (no link, no name yet).
        val rows = result.getJSONArray("qr")
        val size = rows.length()
        val bitmap = Bitmap.createBitmap(size, size, Bitmap.Config.ARGB_8888)
        for (y in 0 until size) {
            val line = rows.getString(y)
            for (x in 0 until size) bitmap.setPixel(x, y, if (line[x] == '1') Color.BLACK else Color.WHITE)
        }
        val qr = ImageView(this).apply {
            setImageBitmap(bitmap)
            (drawable as android.graphics.drawable.BitmapDrawable).isFilterBitmap = false
            contentDescription = getString(R.string.internet_qr)
            scaleType = ImageView.ScaleType.FIT_CENTER
            visibility = View.GONE
        }
        val showQr = look.internetFilledButton(this, getString(R.string.internet_show_qr), plain = true) {}
        showQr.setOnClickListener {
            val shown = qr.visibility != View.VISIBLE
            qr.visibility = if (shown) View.VISIBLE else View.GONE
            showQr.text = getString(if (shown) R.string.internet_hide_qr else R.string.internet_show_qr)
        }
        val sendRow = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            addView(look.internetFilledButton(context, getString(R.string.internet_copy), plain = true) {
                validate {
                    InviteClipboard.copy(this@InternetInviteActivity, result)
                    notice(R.string.internet_copied)
                }
            }, LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f).apply { marginEnd = look.px(6f) })
            addView(showQr, LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f).apply { marginStart = look.px(6f) })
        }
        val body = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(look.px(20f), look.px(14f), look.px(20f), 0)
            addView(look.internetRunning(look.ink).apply {
                text = getString(R.string.internet_private)
                setPadding(0, 0, 0, look.px(16f))
            })
            addView(look.internetFilledButton(context, getString(R.string.internet_share)) {
                validate {
                    startActivity(Intent.createChooser(Intent(Intent.ACTION_SEND).setType("text/plain")
                        .putExtra(Intent.EXTRA_TEXT, getString(R.string.add_person_share, result.getString("text"))),
                        getString(R.string.internet_invite)))
                }
            }, LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT))
            addView(sendRow, LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT).apply {
                topMargin = look.px(12f)
            })
            addView(qr, LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, look.px(280f)).apply { topMargin = look.px(16f) })
            addView(look.internetRunning(look.soft, 14.5f).apply {
                text = getString(R.string.internet_yours, result.hosts())
                setPadding(0, look.px(16f), 0, 0)
            })
        }
        column.addView(body)
    }

    override fun onDestroy() {
        created = null
        column.removeAllViews()
        super.onDestroy()
    }

    companion object {
        /**
         * Only for the instrumented tests of this page (`InternetPagesUiTest`), and only in debug builds (every
         * read above checks `BuildConfig.DEBUG`): made-up invite and status data, so the page can be shown
         * without a node. Null in the app.
         */
        @Volatile internal var pictureCreated: JSONObject? = null
        @Volatile internal var pictureStatus: JSONObject? = null
    }
}

/** Does this made-up status still list the invite as active? (Test hook only.) */
private fun JSONObject.inviteActiveCheck(status: JSONObject): Boolean =
    inviteActive(status, System.currentTimeMillis() / 1000)

/** One approval dialog at a time, so a double tap cannot decide twice. */
private var approval: java.lang.ref.WeakReference<AlertDialog>? = null

internal fun Activity.showApproval(row: JSONObject, model: InternetModel, invite: String?, done: () -> Unit) {
    // A dialog of a destroyed screen (theme or language change) no longer counts.
    if (approval?.get()?.let { it.isShowing && it.ownerActivity?.isDestroyed == false } == true) return
    val incoming = invite == null
    val groups = row.getString("code").chunked(5)
    val code = getString(R.string.internet_code)
    val spoken = SpannableStringBuilder(code).append(": ")
    groups.forEachIndexed { index, digits ->
        if (index > 0) spoken.append(", ")
        spoken.append(digits, TtsSpan.DigitsBuilder(digits).build(), android.text.Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
    }
    val field = EditText(this).apply {
        setHint(R.string.internet_name)
        if (!incoming) protectInput()
    }
    val status = GroupsScreen.note(this, "").apply {
        accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
    }
    val body = LinearLayout(this).apply {
        orientation = LinearLayout.VERTICAL
        val pad = (20 * resources.displayMetrics.density).toInt()
        setPadding(pad, pad, pad, pad)
        addView(GroupsScreen.note(this@showApproval, listOf(code, groups.joinToString(" ")).joinToString("\n")).apply {
            contentDescription = spoken
        })
        addView(GroupsScreen.note(this@showApproval, listOfNotNull(
            getString(if (incoming) R.string.internet_match else R.string.internet_compare),
            getString(R.string.internet_theirs, row.hosts()),
            getString(R.string.internet_new).takeIf { row.getJSONArray("new_relays").length() > 0 },
            if (incoming) null else getString(R.string.internet_expires, relative(row.getLong("expires")))
        ).joinToString("\n\n")))
        addView(field)
        addView(status)
    }
    fun decide(approve: Boolean) {
        if (!incoming && row.getLong("expires") <= System.currentTimeMillis() / 1000) {
            notice(R.string.internet_bad_invite)
            return
        }
        val name = field.text.toString().trim()
        val payload = if (incoming) JSONObject().put("id", row.getString("id")).put("approve", approve)
            else JSONObject().put("text", invite).put("public_key", row.getString("public_key"))
        internetCall(if (incoming) "internet_request_decide" else "internet_invite_accept", payload) { result ->
            if (!approve) {
                notice(R.string.internet_declined)
                done()
            } else {
                val key = result.getString("public_key")
                if (name.isNotEmpty()) ContactNames.save(applicationContext, key, name)
                notice(if (incoming) R.string.internet_approved else R.string.internet_sent)
                done()
            }
        }
    }
    val builder = AlertDialog.Builder(this).setTitle(if (incoming) R.string.internet_approve_title else R.string.internet_preview)
        .setView(ScrollView(this).apply { addView(body) }).setNegativeButton(android.R.string.cancel, null)
        .setPositiveButton(if (incoming) R.string.internet_approve else R.string.internet_connect) { _, _ -> decide(true) }
    if (incoming) builder.setNeutralButton(R.string.internet_decline) { _, _ -> decide(false) }
    val dialog = builder.create()
    approval = java.lang.ref.WeakReference(dialog)
    dialog.window?.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
    dialog.setOwnerActivity(this)
    dialog.show()
    val connect = dialog.getButton(AlertDialog.BUTTON_POSITIVE)
    fun update(current: InternetModel) {
        connect.isEnabled = current.state == "on"
        status.visibility = if (connect.isEnabled) View.GONE else View.VISIBLE
        val label = when {
            current.state != "stopped" -> internetLabel(current)
            !NodeController.running && PathweftService.active -> getString(R.string.internet_starting)
            else -> getString(R.string.internet_start)
        }
        if (status.text != label) status.text = label
    }
    update(model)
    if (incoming) {
        dialog.getButton(AlertDialog.BUTTON_NEUTRAL).isEnabled = connect.isEnabled
        return
    }
    val poll = object : Runnable {
        override fun run() {
            if (!dialog.isShowing || isDestroyed || isFinishing) return
            // In the background nothing reads the dialog, so it waits without asking.
            if (!field.hasWindowFocus()) {
                field.postDelayed(this, 2000)
                return
            }
            NodeController.internetAsk("internet_status") { reply ->
                ifOpen {
                    if (!dialog.isShowing) return@ifOpen
                    // One failed read (for example a busy worker) keeps the last state it knew.
                    if (reply.optBoolean("ok")) update(InternetModel(reply.getJSONObject("result")))
                    field.postDelayed(this, 2000)
                }
            }
        }
    }
    dialog.setOnDismissListener { field.removeCallbacks(poll) }
    field.postDelayed(poll, 2000)
}
