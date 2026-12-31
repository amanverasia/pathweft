package org.estudely.pathweft

import android.app.NotificationManager
import android.os.Build
import android.os.Bundle
import android.os.SystemClock
import android.window.OnBackInvokedDispatcher
import android.text.InputFilter
import android.view.Gravity
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.view.WindowManager
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.TextView
import org.json.JSONObject

/**
 * Connection requests (E-121, picture 3): Maya compares the 30-digit code, approves, then sees
 * Finishing · Waiting for Ravi's phone (never success until Ravi's phone confirms).
 */
internal class InternetRequestsActivity : InternetPage() {
    private val pairTexts by lazy { PairResourceTexts(resources) }
    private var requests: List<JSONObject> = emptyList()
    private var openRow: JSONObject? = null
    private var deciding = false
    private var statusAllowed = false
    private var approveButton: TextView? = null
    private var declineButton: TextView? = null
    private var statusLine: TextView? = null
    private var directOpen = false
    private var openedAt = 0L
    private var front = false
    private var showingFinishingKey: String? = null
    private var finishingName: String? = null
    private var finishingContact: String? = null
    private var finishingSeen = false
    private var showingConnected = false
    private var checkingConnectedKey: String? = null
    private var connectedTries = 0

    private val statusPoll = object : Runnable {
        override fun run() {
            if (isFinishing || isDestroyed) return
            if (openRow != null) {
                if (front) readStatus()
                column.postDelayed(this, 2000)
            } else if (showingFinishingKey != null) {
                if (front) readFinishing()
                column.postDelayed(this, 1000)
            }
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
        if (showingFinishingKey != null) visibleContact = finishingContact
    }

    override fun onPause() {
        front = false
        visibleContact = null
        super.onPause()
    }

    override fun onDestroy() {
        column.removeCallbacks(statusPoll)
        super.onDestroy()
    }

    @android.annotation.SuppressLint("GestureBackNavigation")
    @Deprecated("Back before Android 13")
    override fun onBackPressed() = goBack()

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

    private fun loadRequests(forceList: Boolean = false) {
        if (BuildConfig.DEBUG && pictureRequests != null) {
            requests = pictureRequests!!
            openRow = null
            headBack = { finish() }
            val finishing = if (BuildConfig.DEBUG) picturePendingOutgoing?.let { PendingOutgoing.parse(it).finishing }.orEmpty()
                else emptyList()
            continueLoad(finishing, forceList)
            return
        }
        internetCall("internet_requests") {
            requests = it.rows("requests")
            openRow = null
            headBack = { finish() }
            NodeController.internetAsk("internet_pending_outgoing") { pending ->
                ifOpen {
                    val finishing = if (pending.optBoolean("ok")) PendingOutgoing.parse(pending.getJSONObject("result")).finishing
                        else emptyList()
                    continueLoad(finishing, forceList)
                }
            }
        }
    }

    private fun continueLoad(finishing: List<PendingFinishingRow>, forceList: Boolean) {
        if (requests.size == 1 && !forceList) openRequest(requests.single(), direct = true)
        else if (requests.isEmpty() && finishing.isNotEmpty()) {
            val row = finishing.first()
            finishingSeen = true
            showFinishing(row.publicKey, row.name, row.contact)
        } else showList()
    }

    // State comes from the native node; never save names, codes or links in saved instance state.
    override fun onSaveInstanceState(outState: Bundle) {}

    private fun showList() {
        column.removeCallbacks(statusPoll)
        visibleContact = null
        deciding = false
        approveButton = null
        declineButton = null
        statusLine = null
        openRow = null
        showingFinishingKey = null
        showingConnected = false
        headBack = { finish() }
        column.removeAllViews()
        scroll.post { scroll.scrollTo(0, 0) }
        setHeadTitle(R.string.pair_request_list_title)
        if (requests.isEmpty()) {
            column.addView(look.internetRunning(look.ink).apply {
                text = pairTexts.text(PairMsg.REQUEST_EMPTY)
                setPadding(look.px(20f), look.px(14f), look.px(20f), look.px(12f))
                accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
            })
            return
        }
        for (row in requests) {
            val title = getString(R.string.internet_someone)
            val line = getString(R.string.internet_short, safetyCodeGroups(row.getString("code")).take(2).joinToString(" "),
                relative(row.getLong("expires")))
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

    private fun applyButtons() {
        val enabled = statusAllowed && !deciding
        approveButton?.isEnabled = enabled
        declineButton?.isEnabled = enabled
    }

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
        showingFinishingKey = null
        headBack = { if (requests.size > 1) showList() else finish() }
        column.removeAllViews()
        setHeadTitle(R.string.pair_request_title)
        val groups = safetyCodeGroups(row.getString("code"))
        val spoken = safetyCodeSpoken(this, groups)
        val inviteName = InviteNames.read(this, row.optString("invite"))
        val requestKey = row.optString("public_key")
        val savedName = ContactNames.read(this)[requestKey]
        val initialName = savedName ?: inviteName.orEmpty()
        val allNames = ContactNames.read(this)
        val initialConflict = if (savedName == null)
            inviteNameConflict(savedContactKeysOf(this), allNames, requestKey, inviteName) else null
        val initialOwnClash = savedName == null && initialConflict == null &&
            inviteOwnNameClash(inviteName, ContactNames.own(this))
        val who = savedName ?: inviteName
        val field = EditText(this).apply {
            id = R.id.internet_request_name
            setHint(R.string.contact_name_hint)
            filters = arrayOf(InputFilter.LengthFilter(Contacts.MAX_NAME))
            protectInput()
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
        val left = timeLeftSeconds(row.getLong("expires"), System.currentTimeMillis() / 1000)
        val whenText = pairTexts.time(left ?: TimeLeft.Unknown)
        val relays = runCatching { row.hosts() }.getOrDefault("")
        val expiryLine = when {
            left == TimeLeft.Ended -> getString(R.string.pair_request_ended)
            left == null -> if (relays.isNotEmpty()) getString(R.string.pair_request_ends_unknown, relays)
                else getString(R.string.pair_request_ends_unknown_no_relays)
            relays.isNotEmpty() -> pairTexts.text(PairMsg.INVITE_ENDS, whenText, relays)
            else -> pairTexts.text(PairMsg.INVITE_ENDS_NO_RELAYS, whenText)
        }
        val inviteId = row.optString("invite")
        val sharedLink = inviteId.isNotEmpty() && requests.count { it.optString("invite") == inviteId } > 1
        val body = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(look.px(20f), look.px(14f), look.px(20f), 0)
            addView(look.internetRunning(look.ink).apply {
                text = if (who != null) pairTexts.text(PairMsg.REQUEST_INTRO_NAMED, FeedText.bidiWrap(who))
                    else pairTexts.text(PairMsg.REQUEST_INTRO)
                setPadding(0, 0, 0, look.px(14f))
            })
            if (sharedLink) addView(look.internetRunning(look.wait).apply {
                text = getString(R.string.pair_request_more_than_one)
                setPadding(0, 0, 0, look.px(14f))
            })
            addView(look.label(15.5f, look.soft).apply {
                text = pairTexts.text(PairMsg.INVITE_SAFETY_LABEL)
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
                text = if (who != null) pairTexts.text(PairMsg.REQUEST_COMPARE_NAMED, FeedText.bidiWrap(who))
                    else pairTexts.text(PairMsg.REQUEST_COMPARE)
                setPadding(0, 0, 0, look.px(14f))
            })
            addView(look.internetRunning(look.ink).apply {
                text = pairTexts.text(PairMsg.INVITE_NAME)
                look.heading(this)
                setPadding(0, 0, 0, look.px(4f))
            })
            addView(field, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
            addView(conflictLine)
            addView(look.internetRunning(look.soft).apply {
                text = listOfNotNull(getString(R.string.internet_theirs, relays),
                    getString(R.string.internet_new).takeIf { row.optJSONArray("new_relays")?.length() ?: 0 > 0 }).joinToString(" ")
                setPadding(0, look.px(14f), 0, 0)
            })
            addView(look.internetRunning(look.soft).apply {
                id = R.id.pair_request_expiry
                text = expiryLine
                setPadding(0, look.px(8f), 0, 0)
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
                val conflictKey = inviteNameConflict(savedContactKeysOf(applicationContext), currentNames, requestKey, name)
                if (conflictKey != null) {
                    deciding = false
                    applyButtons()
                    field.error = getString(R.string.contact_name_taken, FeedText.bidiWrap(currentNames[conflictKey].orEmpty()))
                    conflictLine.text = getString(R.string.invite_name_conflict,
                        FeedText.bidiWrap(currentNames[conflictKey].orEmpty()), SavedMessages.shortId(conflictKey))
                    conflictLine.visibility = View.VISIBLE
                    return
                }
                if (name != currentNames[requestKey] && inviteOwnNameClash(name, ContactNames.own(applicationContext))) {
                    deciding = false
                    applyButtons()
                    field.error = getString(R.string.invite_own_name_warning)
                    conflictLine.text = getString(R.string.invite_own_name_warning)
                    conflictLine.visibility = View.VISIBLE
                    return
                }
            }
            fun saveApproved(result: JSONObject): Pair<String, String?> {
                val key = result.optString("public_key").ifEmpty { requestKey }
                val label = PairNames.requestApprovedName(name, ContactNames.read(applicationContext)[key])
                NodeController.savePairedContact(key, label, explicitName = label != null) {}
                return key to label
            }
            fun succeeded(result: JSONObject, saved: Pair<String, String?>? = null) {
                if (!approve) {
                    notice(R.string.pair_request_declined)
                    loadRequests(forceList = true)
                } else {
                    val (key, label) = saved ?: saveApproved(result)
                    notice(if (label != null) pairTexts.text(PairMsg.REQUEST_APPROVED, FeedText.bidiWrap(label))
                        else pairTexts.text(PairMsg.REQUEST_APPROVED_UNNAMED))
                    finishingSeen = true
                    val contact = result.optString("contact").ifEmpty { row.optString("contact") }
                    SafetyCodeMarks.markUncheckedIfAbsent(applicationContext, contact)
                    visibleContact = contact
                    showFinishing(key, label, contact)
                }
            }
            fun failed() {
                deciding = false
                applyButtons()
            }
            if (BuildConfig.DEBUG && pictureDecideError != null) {
                pictureDecideCount++
                notice(plainPairError(resources, pictureDecideError!!))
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
            val payload = JSONObject().put("id", row.getString("id")).put("approve", approve)
            NodeController.internetAsk("internet_request_decide", payload) { reply ->
                val ok = reply.optBoolean("ok")
                var saved: Pair<String, String?>? = null
                if (ok && approve) {
                    val contact = SafetyCodeMarks.approvedContact(reply, row.optString("contact"))
                    SafetyCodeMarks.markUncheckedIfAbsent(applicationContext, contact)
                    saved = saveApproved(reply.getJSONObject("result"))
                }
                ifOpen {
                    if (ok) succeeded(reply.getJSONObject("result"), saved)
                    else {
                        failed()
                        notice(internetError(reply.optString("error")))
                    }
                }
            }
        }
        val buttons = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(look.px(20f), look.px(18f), look.px(20f), look.px(4f))
            val decline = look.internetTextButton(context, pairTexts.text(PairMsg.REQUEST_DECLINE), look.wait) { decide(false) }
            val approve = look.internetFilledButton(context, pairTexts.text(PairMsg.REQUEST_APPROVE)) { decide(true) }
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
        column.removeCallbacks(statusPoll)
        column.postDelayed(statusPoll, 2000)
    }

    private fun readFinishing() {
        val key = showingFinishingKey ?: return
        if (BuildConfig.DEBUG && picturePendingOutgoing != null) {
            val pending = PendingOutgoing.parse(picturePendingOutgoing!!)
            applyFinishing(pending, key)
            return
        }
        NodeController.internetAsk("internet_pending_outgoing") { reply ->
            ifOpen {
                if (showingFinishingKey != key) return@ifOpen
                if (reply.optBoolean("ok")) applyFinishing(PendingOutgoing.parse(reply.getJSONObject("result")), key)
            }
        }
    }

    private fun applyFinishing(pending: PendingOutgoing, key: String) {
        val row = pending.finishing.firstOrNull { it.publicKey == key }
        if (row != null) {
            finishingSeen = true
            if (finishingContact.isNullOrEmpty() && row.contact.isNotEmpty()) finishingContact = row.contact
        } else if (finishingSeen) {
            checkConnected(key, finishingName, finishingContact)
        }
    }

    private fun checkConnected(key: String, name: String?, contact: String?) {
        if (BuildConfig.DEBUG && pictureSavedAndUnblocked != null) {
            if (pictureSavedAndUnblocked == true) showConnected(name) else showContactGone()
            return
        }
        if (checkingConnectedKey == key) return
        checkingConnectedKey = key
        PersonListRead.load(this) { result ->
            ifOpen {
                if (checkingConnectedKey == key) checkingConnectedKey = null
                if (showingFinishingKey != key) return@ifOpen
                when (result) {
                    is PersonListRead.Result.Read -> {
                        if (FinishingGate.canShowConnected(result.sections, key, contact)) {
                            showConnected(name)
                        } else {
                            // The approval's app-side save may still be landing when the row clears.
                            // Wait a few polls unless the person is actually blocked or gone.
                            connectedTries++
                            val blocked = result.sections.blocked.any { it.key == key || (contact != null && it.id == contact) }
                            if (blocked || connectedTries > 8) showContactGone()
                        }
                    }
                    // A failed read is tried again on the next poll; never show Connected without proof.
                    is PersonListRead.Result.Failed -> Unit
                }
            }
        }
    }

    private fun showContactGone() {
        column.removeCallbacks(statusPoll)
        checkingConnectedKey = null
        showingFinishingKey = null
        showingConnected = false
        column.removeAllViews()
        setHeadTitle(R.string.pair_request_title)
        val card = look.pairCard(this, look.bar)
        card.addView(look.internetRunning(look.soft).apply {
            text = getString(R.string.pair_request_contact_gone)
        })
        card.addView(look.pairButton(this, pairTexts.text(PairMsg.DONE), primary = false) { finish() },
            LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { topMargin = look.px(10f) })
        card.pairCardLayout(look, column)
    }

    private fun showFinishing(publicKey: String, name: String?, contact: String?) {
        column.removeCallbacks(statusPoll)
        deciding = false
        approveButton = null
        declineButton = null
        statusLine = null
        openRow = null
        showingFinishingKey = publicKey
        finishingName = name
        finishingContact = contact
        visibleContact = contact?.takeIf { it.isNotEmpty() }
        checkingConnectedKey = null
        connectedTries = 0
        showingConnected = false
        headBack = { finish() }
        column.removeAllViews()
        scroll.post { scroll.scrollTo(0, 0) }
        setHeadTitle(R.string.pair_request_title)
        val card = look.pairCard(this, look.waitTint, R.id.pair_request_finish_card)
        val badge = if (name != null) pairTexts.text(PairMsg.REQUEST_FINISHING_TITLE, FeedText.bidiWrap(name))
            else pairTexts.text(PairMsg.REQUEST_FINISHING_TITLE_UNNAMED)
        card.addView(look.pairPill(this, badge, look.ground, look.wait))
        card.addView(look.internetRunning(look.soft).apply {
            text = if (name != null) pairTexts.text(PairMsg.REQUEST_FINISHING_DETAIL, FeedText.bidiWrap(name))
                else pairTexts.text(PairMsg.REQUEST_FINISHING_DETAIL_UNNAMED)
            setPadding(0, look.px(8f), 0, look.px(10f))
        })
        val steps = listOf(
            pairTexts.text(PairMsg.REQUEST_STEP_RECEIVED) to look.soft,
            (if (name != null) pairTexts.text(PairMsg.REQUEST_STEP_WAITING, FeedText.bidiWrap(name))
                else pairTexts.text(PairMsg.REQUEST_STEP_WAITING_UNNAMED)) to look.wait,
            pairTexts.text(PairMsg.REQUEST_STEP_READY) to look.soft,
        )
        for ((text, color) in steps) {
            card.addView(look.internetRunning(color).apply {
                this.text = "•  $text"
                setPadding(0, look.px(3f), 0, look.px(3f))
            })
        }
        card.addView(look.internetRunning(look.soft).apply {
            text = if (name != null) pairTexts.text(PairMsg.REQUEST_SAVED_WAITING, FeedText.bidiWrap(name))
                else pairTexts.text(PairMsg.REQUEST_SAVED_WAITING_UNNAMED)
            setPadding(0, look.px(12f), 0, 0)
        })
        card.pairCardLayout(look, column)
        val done = look.pairButton(this, pairTexts.text(PairMsg.INVITE_SENT_DONE), primary = false) { finish() }.apply {
            id = R.id.pair_request_done
        }
        column.addView(done, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply {
            setMargins(look.px(20f), look.px(12f), look.px(20f), 0)
        })
        column.removeCallbacks(statusPoll)
        column.postDelayed(statusPoll, 1000)
    }

    private fun showConnected(name: String?) {
        column.removeCallbacks(statusPoll)
        ChatNotifications.cancelPendingConnected(this)
        showingFinishingKey = null
        showingConnected = true
        column.removeAllViews()
        scroll.post { scroll.scrollTo(0, 0) }
        setHeadTitle(R.string.pair_request_title)
        val card = look.pairCard(this, look.tint)
        card.addView(look.label(21f, look.ink, look.semibold).apply {
            text = if (name != null) pairTexts.text(PairMsg.COMPLETED_TITLE, FeedText.bidiWrap(name))
                else pairTexts.text(PairMsg.COMPLETED_TITLE_UNNAMED)
            letterSpacing = -0.018f
            look.heading(this)
        })
        card.addView(look.internetRunning(look.soft).apply {
            text = getString(R.string.pair_finish_done_text)
            setPadding(0, look.px(4f), 0, look.px(10f))
        })
        card.addView(look.pairButton(this, pairTexts.text(PairMsg.DONE), primary = false) { finish() }.apply {
            id = R.id.pair_request_done
        }, LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT))
        card.pairCardLayout(look, column)
    }

    private fun change(row: JSONObject, name: String) = showRelayChange(row, name) { finish() }

    companion object {
        /** Only for instrumented tests, in debug builds. Null in the app. */
        @Volatile internal var pictureRequests: List<JSONObject>? = null
        @Volatile internal var pictureStatus: JSONObject? = null
        @Volatile internal var pictureChanges: List<JSONObject>? = null
        @Volatile internal var pictureDecideError: String? = null
        @Volatile internal var pictureDecideResult: JSONObject? = null
        @Volatile internal var pictureDecideCount = 0
        @Volatile internal var pictureDecideDelayMs = 0L
        @Volatile internal var picturePendingOutgoing: JSONObject? = null
        @Volatile internal var pictureSavedAndUnblocked: Boolean? = null
        /** Contact whose approval page is in front. */
        @Volatile internal var visibleContact: String? = null
    }
}
