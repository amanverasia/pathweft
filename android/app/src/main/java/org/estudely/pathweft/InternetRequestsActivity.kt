package org.estudely.pathweft

import android.app.NotificationManager
import android.os.Build
import android.os.Bundle
import android.os.SystemClock
import android.window.OnBackInvokedDispatcher
import android.text.InputFilter
import android.text.SpannableStringBuilder
import android.text.style.TtsSpan
import android.view.Gravity
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.view.WindowManager
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.TextView
import org.json.JSONObject

/** The request page's opening line: when this phone typed a name for the invite, the request says so. */
internal fun requestIntroText(inviteName: String?, unnamed: String, namedTemplate: String): String =
    if (inviteName.isNullOrEmpty()) unnamed else String.format(namedTemplate, FeedText.bidiWrap(inviteName))

/**
 * Waiting connection requests, and relay changes that need agreeing (design 4.8):
 * with one request waiting it opens directly; with several, a list leads to the same page. The safety code check
 * (spoken digit groups) and the approval itself stay exactly as in the old dialog.
 */
internal class InternetRequestsActivity : InternetPage() {
    private var requests: List<JSONObject> = emptyList()
    private var openRow: JSONObject? = null
    /** A decision is running: both buttons stay off, and no second decision can start, until it answers. */
    private var deciding = false
    /** The last read internet status allows deciding (state "on"), as the old dialog required. */
    private var statusAllowed = false
    private var approveButton: TextView? = null
    private var declineButton: TextView? = null
    private var statusLine: TextView? = null
    /** The page was opened by itself (the only request): its buttons ignore touches for 500 ms. */
    private var directOpen = false
    private var openedAt = 0L
    private var front = false
    private val statusPoll = object : Runnable {
        override fun run() {
            if (openRow == null || isFinishing || isDestroyed) return
            if (front) readStatus()
            column.postDelayed(this, 2000)
        }
    }

    override fun onCreate(state: Bundle?) {
        window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        super.onCreate(state)
        if (Build.VERSION.SDK_INT >= 33) {
            onBackInvokedDispatcher.registerOnBackInvokedCallback(OnBackInvokedDispatcher.PRIORITY_DEFAULT, ::goBack)
        }
        if (intent.getBooleanExtra("changes", false)) {
            setHeadTitle(R.string.internet_change)
            val picturedChanges = if (BuildConfig.DEBUG) pictureChanges else null
            if (picturedChanges != null) showChanges(picturedChanges)
            else internetCall("internet_relay_changes") { showChanges(it.rows("changes")) }
        } else {
            getSystemService(NotificationManager::class.java).cancel(5)
            loadRequests()
        }
    }

    override fun onResume() {
        super.onResume()
        front = true
    }

    override fun onPause() {
        front = false
        super.onPause()
    }

    override fun onDestroy() {
        column.removeCallbacks(statusPoll)
        super.onDestroy()
    }

    @android.annotation.SuppressLint("GestureBackNavigation") // API 33+ uses the platform callback registered in onCreate.
    @Deprecated("Back before Android 13")
    override fun onBackPressed() = goBack()

    // Back from a request opened from a list returns to the list; the only request closes the page.
    private fun goBack() {
        if (openRow != null && requests.size > 1) showList() else finish()
    }

    private fun showChanges(rows: List<JSONObject>) {
        if (rows.isEmpty()) { finish(); return }
        val names = ContactNames.read(this)
        for (row in rows) {
            val name = ChatModel.name(row.getString("contact"), names[row.getString("public_key")])
            column.addView(look.internetFact(this, name, getString(R.string.internet_change_help, name, row.hosts()),
                onClick = { change(row, name) }))
            if (rows.size == 1) change(row, name)
        }
    }

    /**
     * Read the waiting requests. Only this first opening may go straight to a single request; after a decision
     * [forceList] always shows the list, so a second tap can never land on the next person's Approve.
     */
    private fun loadRequests(forceList: Boolean = false) {
        (if (BuildConfig.DEBUG) pictureRequests else null)?.let { pictured ->
            requests = pictured
            openRow = null
            headBack = { finish() }
            if (requests.size == 1 && !forceList) openRequest(requests.single(), direct = true) else showList()
            return
        }
        internetCall("internet_requests") {
            requests = it.rows("requests")
            openRow = null
            headBack = { finish() }
            if (requests.size == 1 && !forceList) openRequest(requests.single(), direct = true)
            else showList()
        }
    }

    private fun showList() {
        column.removeCallbacks(statusPoll)
        deciding = false
        approveButton = null
        declineButton = null
        statusLine = null
        openRow = null
        headBack = { finish() }
        column.removeAllViews()
        scroll.post { scroll.scrollTo(0, 0) }
        setHeadTitle(R.string.internet_incoming)
        if (requests.isEmpty()) {
            column.addView(look.internetRunning(look.ink).apply {
                text = getString(R.string.internet_empty)
                setPadding(look.px(20f), look.px(14f), look.px(20f), look.px(12f))
                accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
            })
            return
        }
        for (row in requests) {
            val title = getString(R.string.internet_someone)
            val line = getString(R.string.internet_short, safetyCodeGroups(row.getString("code")).take(2).joinToString(" "), relative(row.getLong("expires")))
            // One fact row per request: the title, and the short code line under it.
            val view = InternetButtonRow(this).apply {
                orientation = LinearLayout.VERTICAL
                setPadding(look.px(20f), look.px(13f), look.px(20f), look.px(13f))
                background = look.internetPressed(null)
                isClickable = true
                isFocusable = true
                addView(look.internetTitle().apply { text = title; importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO })
                addView(look.internetRunning(look.soft).apply { text = line; importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO })
                contentDescription = listOf(title, line).joinToString(", ")
                setOnClickListener { openRequest(row, direct = false) }
            }
            column.addView(look.internetRule(this), LinearLayout.LayoutParams(MATCH_PARENT, 1.coerceAtLeast(look.px(1f))))
            column.addView(view)
        }
    }

    /** Both buttons follow the last status read and the deciding flag; nothing is decided while either forbids it. */
    private fun applyButtons() {
        val enabled = statusAllowed && !deciding
        approveButton?.isEnabled = enabled
        declineButton?.isEnabled = enabled
    }

    /** As the old approval dialog: buttons only in state "on"; otherwise the live line says why, politely. */
    private fun updateStatus(model: InternetModel) {
        statusAllowed = model.state == "on"
        applyButtons()
        val line = statusLine ?: return
        if (statusAllowed) {
            line.visibility = View.GONE
        } else {
            line.visibility = View.VISIBLE
            val label = when {
                model.state != "stopped" -> internetLabel(model)
                !NodeController.running && PathweftService.active -> getString(R.string.internet_starting)
                else -> getString(R.string.internet_start)
            }
            if (line.text.toString() != label) line.text = label
        }
    }

    /** Read the status once; one failed read keeps the last state it knew, as the old dialog did. */
    private fun readStatus() {
        (if (BuildConfig.DEBUG) pictureStatus else null)?.let { updateStatus(InternetModel(it)); return }
        NodeController.internetAsk("internet_status") { reply ->
            ifOpen {
                if (openRow == null) return@ifOpen
                if (reply.optBoolean("ok")) updateStatus(InternetModel(reply.getJSONObject("result")))
            }
        }
    }

    private fun openRequest(row: JSONObject, direct: Boolean) {
        column.removeCallbacks(statusPoll)
        deciding = false
        statusAllowed = false
        directOpen = direct
        openedAt = SystemClock.uptimeMillis()
        openRow = row
        headBack = { if (requests.size > 1) showList() else finish() }
        column.removeAllViews()
        setHeadTitle(R.string.internet_request_title)
        val groups = safetyCodeGroups(row.getString("code"))
        val spoken = SpannableStringBuilder(getString(R.string.internet_code)).append(": ")
        groups.forEachIndexed { index, digits ->
            if (index > 0) spoken.append(", ")
            spoken.append(digits, TtsSpan.DigitsBuilder(digits).build(), android.text.Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
        }
        // The name typed for this invite on the invite page, kept with the invite ID on this phone.
        // A contact who already has a name saved here sees that name filled in; editing it is honoured
        // (cleaned to a label at Approve), never quietly ignored.
        val inviteName = InviteNames.read(this, row.optString("invite"))
        val requestKey = row.optString("public_key")
        val savedName = ContactNames.read(this)[requestKey]
        val initialName = savedName ?: inviteName.orEmpty()
        // Like the contact card flow: an invite name too close to another contact's stays out of the
        // field, with the different-key warning, and Approve refuses to save that name.
        val allNames = ContactNames.read(this)
        val initialConflict = if (savedName == null)
            inviteNameConflict(savedContactKeysOf(this), allNames, requestKey, inviteName) else null
        val initialOwnClash = savedName == null && initialConflict == null &&
            inviteOwnNameClash(inviteName, ContactNames.own(this))
        val field = EditText(this).apply {
            id = R.id.internet_request_name
            setHint(R.string.internet_name)
            filters = arrayOf(InputFilter.LengthFilter(Contacts.MAX_NAME))
            minimumHeight = look.px(52f)
            setText(if (initialConflict == null && !initialOwnClash) initialName else "")
        }
        val conflictLine = look.internetRunning(look.wait).apply {
            visibility = View.GONE
            setPadding(0, look.px(10f), 0, 0)
            accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
            if (initialConflict != null) {
                text = getString(R.string.invite_name_conflict,
                    FeedText.bidiWrap(allNames[initialConflict].orEmpty()), SavedMessages.shortId(initialConflict))
                visibility = View.VISIBLE
            } else if (initialOwnClash) {
                text = getString(R.string.invite_own_name_warning)
                visibility = View.VISIBLE
            }
        }
        val body = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(look.px(20f), look.px(14f), look.px(20f), 0)
            addView(look.internetRunning(look.ink).apply {
                text = requestIntroText(inviteName, getString(R.string.internet_someone),
                    getString(R.string.internet_request_for_named))
                setPadding(0, 0, 0, look.px(14f))
            })
            addView(look.label(15.5f, look.soft).apply {
                text = getString(R.string.internet_safety_code)
                look.heading(this)
            })
            addView(PersonCodeGrid(context, look).apply {
                id = R.id.internet_request_code
                show(groups)
                setPadding(0, look.px(4f), 0, look.px(8f))
                contentDescription = spoken
                isFocusable = true
                accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
            }, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
            addView(look.internetRunning(look.soft).apply {
                text = requestIntroText(inviteName, getString(R.string.internet_match),
                    getString(R.string.internet_request_match_named))
                setPadding(0, 0, 0, look.px(14f))
            })
            addView(field, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
            addView(conflictLine)
            addView(look.internetRunning(look.soft).apply {
                text = listOfNotNull(getString(R.string.internet_theirs, row.hosts()),
                    getString(R.string.internet_new).takeIf { row.getJSONArray("new_relays").length() > 0 }).joinToString(" ")
                setPadding(0, look.px(14f), 0, 0)
            })
            addView(look.internetRunning(look.wait, font = look.semibold).apply {
                statusLine = this
                visibility = View.GONE
                setPadding(0, look.px(14f), 0, 0)
                accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
            })
        }
        fun decide(approve: Boolean) {
            if (deciding) return
            if (SystemClock.uptimeMillis() - openedAt < 500) return
            deciding = true
            applyButtons()
            val name = field.text.toString().trim()
            // A saved name cleared in the field is never silently dropped: it is refilled and said.
            if (approve && name.isEmpty()) {
                val savedNow = ContactNames.read(applicationContext)[requestKey]
                if (savedNow != null) {
                    deciding = false
                    applyButtons()
                    field.setText(savedNow)
                    field.error = getString(R.string.internet_saved_name_stays)
                    return
                }
            }
            if (approve && name.isNotEmpty()) {
                val currentNames = ContactNames.read(applicationContext)
                val conflictKey = inviteNameConflict(savedContactKeysOf(applicationContext), currentNames,
                    requestKey, name)
                if (conflictKey != null) {
                    deciding = false
                    applyButtons()
                    field.error = getString(R.string.contact_name_taken,
                        FeedText.bidiWrap(currentNames[conflictKey].orEmpty()))
                    conflictLine.text = getString(R.string.invite_name_conflict,
                        FeedText.bidiWrap(currentNames[conflictKey].orEmpty()), SavedMessages.shortId(conflictKey))
                    conflictLine.visibility = View.VISIBLE
                    return
                }
                // A contact already saved under this phone's own name can still be approved as-is.
                if (name != currentNames[requestKey] &&
                    inviteOwnNameClash(name, ContactNames.own(applicationContext))) {
                    deciding = false
                    applyButtons()
                    field.error = getString(R.string.invite_own_name_warning)
                    conflictLine.text = getString(R.string.invite_own_name_warning)
                    conflictLine.visibility = View.VISIBLE
                    return
                }
            }
            fun succeeded(result: JSONObject) {
                if (!approve) {
                    notice(R.string.internet_declined)
                } else {
                    val key = result.getString("public_key")
                    // What is in the field at Approve is honoured, cleaned to a label first; left
                    // untouched, that is the already-saved or invite name just as it was filled in.
                    Contacts.label(name)?.let { ContactNames.save(applicationContext, key, it) }
                    notice(R.string.internet_approved)
                }
                // Never straight to the next request: the list, even when one is left.
                loadRequests(forceList = true)
            }
            fun failed() {
                deciding = false
                applyButtons()
            }
            // A failed call (the tests' made-up error, or the node's) only shows its message: the page and the
            // typed name stay exactly as they are, and both buttons are usable again.
            if (BuildConfig.DEBUG && pictureDecideError != null) {
                pictureDecideCount++
                notice(internetError(pictureDecideError!!))
                failed()
                return
            }
            if (BuildConfig.DEBUG && pictureDecideResult != null) {
                pictureDecideCount++
                val result = pictureDecideResult!!
                if (pictureDecideDelayMs > 0) column.postDelayed({ succeeded(result) }, pictureDecideDelayMs)
                else succeeded(result)
                return
            }
            if (BuildConfig.DEBUG) pictureDecideCount++
            internetCall("internet_request_decide", JSONObject().put("id", row.getString("id")).put("approve", approve),
                failed = ::failed) { succeeded(it) }
        }
        val buttons = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(look.px(20f), look.px(18f), look.px(20f), 0)
            val decline = look.internetTextButton(context, getString(R.string.internet_decline), look.wait) { decide(false) }
            val approve = look.internetFilledButton(context, getString(R.string.internet_approve)) { decide(true) }
                .apply { filterTouchesWhenObscured = true }
            declineButton = decline
            approveButton = approve
            decline.isEnabled = false
            approve.isEnabled = false
            addView(decline, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f))
            addView(approve, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f).apply { marginStart = look.px(12f) })
        }
        column.addView(body)
        column.addView(buttons)
        scroll.post { scroll.scrollTo(0, 0) }
        readStatus()
        column.postDelayed(statusPoll, 2000)
    }

    private fun change(row: JSONObject, name: String) = showRelayChange(row, name) { finish() }

    companion object {
        /**
         * Only for the instrumented tests of this page (`InternetPagesUiTest`), and only in debug builds (every
         * read above checks `BuildConfig.DEBUG`): made-up requests, status, relay changes and decide outcomes,
         * so the page can be shown and decisions tried without a node. Null in the app.
         */
        @Volatile internal var pictureRequests: List<JSONObject>? = null
        @Volatile internal var pictureStatus: JSONObject? = null
        @Volatile internal var pictureChanges: List<JSONObject>? = null
        @Volatile internal var pictureDecideError: String? = null
        @Volatile internal var pictureDecideResult: JSONObject? = null
        @Volatile internal var pictureDecideCount = 0
        @Volatile internal var pictureDecideDelayMs = 0L
    }
}
