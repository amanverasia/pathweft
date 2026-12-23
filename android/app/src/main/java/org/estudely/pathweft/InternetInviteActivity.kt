package org.estudely.pathweft

import android.content.*
import android.graphics.Bitmap
import android.graphics.Color
import android.os.Bundle
import android.text.Editable
import android.text.InputFilter
import android.text.TextWatcher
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
    /** Who this invite is for, typed here or carried from the person's page; kept across rebuilds. */
    private var inviteFor = ""
    private var resumed = false
    private var generation = 0
    private var missing = 0
    private val refresh = Runnable { validate() }
    private val deadline = Runnable { checkExpiry() }

    override fun onCreate(state: Bundle?) {
        window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        super.onCreate(state)
        setHeadTitle(R.string.internet_invite)
        // On recreation the intent still carries the original name: only a fresh page takes it, so
        // the edited, stored name below wins over the original one.
        val restored = lastNonConfigurationInstance as? JSONObject
        inviteFor = if (restored == null) intent.getStringExtra(EXTRA_FOR_NAME).orEmpty() else ""
        if (intent.getBooleanExtra("create", false)) {
            // Keep secrets in memory across configuration changes only.
            created = restored ?: if (BuildConfig.DEBUG) pictureCreated else null
            if (state != null && created == null) unavailable()
            else if (created == null) internetCall("internet_status", failed = ::finish) {
                val model = InternetModel(it)
                if (model.state == "on") internetCall("internet_invite_create", failed = ::finish) { result ->
                    created = result
                    // Store the original name with the invite at once, so a recreation before the
                    // first display cannot lose it.
                    InviteNames.save(this, result.optString("id"), inviteFor)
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

    /**
     * The invite is no longer shown here. The name typed for it is forgotten only when the invite is
     * known to have ended ([removeName]: expired or revoked), never after one failed read.
     */
    private fun unavailable(removeName: Boolean = false) {
        if (removeName) InviteNames.remove(this, created?.optString("id"))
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
            unavailable(removeName = true)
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
                if (++missing < 6) column.postDelayed(refresh, 500)
                else unavailable(removeName = InternetModel(pictured).state == "on")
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
                    // Only a listing read while internet chat is on proves the invite ended.
                    val ended = InternetModel(status).state == "on"
                    if (ended) {
                        InviteClipboard.revoked(this, result.getString("id"))
                    }
                    unavailable(removeName = ended)
                }
            }
        }
    }

    /** The invite link for this invite, carrying this phone's own card name when there is one. */
    private fun inviteLink(result: JSONObject): String? =
        InviteLink.build(ContactNames.own(this), result.getString("text"))

    private fun shareText(result: JSONObject, link: String): String {
        val own = ContactNames.own(this)?.let { Contacts.label(it) }
        // No bidi marks in text that leaves the app: the marks are for sentences shown on this phone.
        return if (own != null) getString(R.string.invite_link_share_named, own, link)
            else getString(R.string.invite_link_share, link)
    }

    /** The recipient-name field: stored with the invite ID on this phone only, removed when it ends. */
    private fun forField(result: JSONObject): EditText {
        val id = result.getString("id")
        // The stored name is what was typed and saved in this field; it wins over the original one
        // carried here when the page was opened, above all after recreation.
        val initial = InviteNames.read(this, id) ?: inviteFor
        return EditText(this).apply {
            this.id = R.id.invite_for_name
            setHint(R.string.invite_name_optional)
            filters = arrayOf(InputFilter.LengthFilter(Contacts.MAX_NAME))
            protectInput()
            minimumHeight = look.px(52f)
            setText(initial)
            inviteFor = initial
            InviteNames.save(this@InternetInviteActivity, id, initial)
            addTextChangedListener(object : TextWatcher {
                override fun beforeTextChanged(s: CharSequence?, start: Int, count: Int, after: Int) {}
                override fun onTextChanged(s: CharSequence?, start: Int, before: Int, count: Int) {}
                override fun afterTextChanged(s: Editable?) {
                    inviteFor = s?.toString().orEmpty()
                    InviteNames.save(this@InternetInviteActivity, id, inviteFor)
                }
            })
        }
    }

    private fun share(result: JSONObject) {
        // The invite itself is unchanged: Share and Copy send its link, the QR still carries the invite text.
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
            addView(look.internetFilledButton(context, getString(R.string.internet_copy_link), plain = true) {
                validate {
                    val link = inviteLink(result)
                    InviteClipboard.copy(this@InternetInviteActivity, result, link)
                    notice(if (link != null) R.string.invite_link_copied else R.string.internet_copied)
                }
            }, LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f).apply { marginEnd = look.px(6f) })
            addView(showQr, LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f).apply { marginStart = look.px(6f) })
        }
        val body = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(look.px(20f), look.px(14f), look.px(20f), 0)
            addView(look.internetRunning(look.ink).apply {
                text = getString(R.string.invite_for_label)
            })
            addView(forField(result), LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT).apply {
                topMargin = look.px(8f)
                bottomMargin = look.px(16f)
            })
            addView(look.internetRunning(look.ink).apply {
                text = getString(R.string.internet_private)
                setPadding(0, 0, 0, look.px(16f))
            })
            addView(look.internetFilledButton(context, getString(R.string.internet_share_link)) {
                validate {
                    val link = inviteLink(result)
                    val text = if (link != null) shareText(result, link)
                        else getString(R.string.add_person_share, result.getString("text"))
                    startActivity(Intent.createChooser(Intent(Intent.ACTION_SEND).setType("text/plain")
                        .putExtra(Intent.EXTRA_TEXT, text),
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
        /** Extra: who this invite is for (the person's page), used only to fill the name field. */
        const val EXTRA_FOR_NAME = "invite_for_name"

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
