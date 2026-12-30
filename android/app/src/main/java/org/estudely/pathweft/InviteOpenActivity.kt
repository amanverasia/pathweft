package org.estudely.pathweft

import android.content.Intent
import android.os.Bundle
import android.os.SystemClock
import android.text.InputFilter
import android.text.SpannableStringBuilder
import android.text.style.TtsSpan
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.view.WindowManager
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.TextView
import org.json.JSONObject

/**
 * The link as hostile input (design 4.7): only a VIEW action with link data counts, extras never do.
 * Pure, so the JVM tests cover the refused forms.
 */
internal fun inviteOpenLink(action: String?, data: String?): InviteLink? {
    if (action != Intent.ACTION_VIEW || data == null) return null
    return InviteLink.parse(data)
}

/** A key counts as a contact only as a saved contact key or with an active binding: a saved name alone never does. Pure, for the JVM tests. */
internal fun inviteIsContact(key: String, savedKeys: Set<String>, activeKeys: Set<String>): Boolean =
    key.isNotEmpty() && (key in savedKeys || key in activeKeys)

/**
 * The saved contact keys on this phone, from the node's settings with live pins included
 * ([NodeController.contactSettings]), so people who are only internet contacts count too.
 */
internal fun savedContactKeysOf(context: android.content.Context): List<String> {
    val contacts = runCatching { JSONObject(NodeController.contactSettings()).optJSONArray("contacts") }.getOrNull()
        ?: return emptyList()
    return (0 until contacts.length()).map { contacts.getString(it) }
}

/** Whether [typed] looks like this phone's own card name (same comparison as for contacts). Pure, for the JVM tests. */
internal fun inviteOwnNameClash(typed: String?, own: String?): Boolean =
    !typed.isNullOrEmpty() && !own.isNullOrEmpty() && Contacts.looksSame(typed, own)

/**
 * The answer of a Connect still in flight, held in memory so a recreated page can take it over:
 * the old page publishes as soon as the answer arrives, the new one picks it up from its status poll.
 */
internal object InviteFlight {
    /** A finished flight's answer: a [result], or an [error] code without the `internet:` prefix. */
    internal data class Answer(val result: JSONObject?, val error: String?)

    private var id = 0L
    private var result: JSONObject? = null
    private var error: String? = null
    private var done = false

    @Synchronized fun begin(): Long {
        id++
        result = null
        error = null
        done = false
        return id
    }

    @Synchronized fun publish(flight: Long, result: JSONObject?, error: String?) {
        if (flight != id) return
        this.result = result
        this.error = error
        done = true
    }

    /** Take this flight's finished answer, and only this flight's; null while it is still running. */
    @Synchronized fun take(flight: Long): Answer? {
        if (flight == 0L || flight != id || !done) return null
        val answer = Answer(result, error)
        done = false
        result = null
        error = null
        return answer
    }
}

/** The existing contact whose name a typed or claimed name too closely matches, as the contact card flow finds it. Pure, for the JVM tests. */
internal fun inviteNameConflict(contacts: List<String>, names: Map<String, String>, key: String, typed: String?): String? {
    val label = typed?.let { Contacts.label(it) } ?: return null
    return Contacts.similar(contacts, names, key, label)
}

/**
 * Open the invite page for a link already checked by [InviteLink]: pasted text and scans come this
 * way, through the same memory hand-over as a tapped link. A null [link] is a refused invite
 * (a tapped `pathweft.com/i` address that [InviteLink.parse] refused): the page then says so.
 */
internal fun android.app.Activity.openInviteLink(link: InviteLink?, fromClipboard: Boolean = false) {
    InviteLinkHandover.hand(link, fromClipboard = fromClipboard)
    startActivity(Intent(this, InviteOpenActivity::class.java)
        .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP))
}

/**
 * Opening an invite (design 4.7, picture 6): reached from the app link (through the exported
 * trampoline), from pasted text and from a scan, always through the same memory hand-over and checks.
 * This page is not exported and its intent carries no invite (Android keeps the first intent of a
 * task, and this page must stay reachable from recents): it reads the link only from
 * [InviteLinkHandover], and after process death it says so instead of showing a stale link. Opening
 * it starts nothing and contacts nobody; nothing connects, turns anything on, or saves a name without
 * a tap on this page. The terms and the first-launch guide still come first. FLAG_SECURE, like every
 * page that shows an invite. Nothing is logged.
 */
internal class InviteOpenActivity : InternetPage() {
    private val pairTexts by lazy { PairResourceTexts(resources) }
    private val terms = TermsDialogs(this)
    private val startFlow = StartFlow(this) {}
    private var link: InviteLink? = null
    private var preview: JSONObject? = null
    private var model = InternetModel()
    private var deciding = false
    private var sent = false
    private var begun = false
    private var awaitingGuide = false
    private var front = false
    private var openedAt = 0L
    private var generation = 0
    private var alreadyContact = false
    private var contactName: String? = null
    private var errorText: String? = null
    /** The error line under Connect, kept so recreation shows it again; cleared by a new link or Connect. */
    private var lineErrorText: String? = null
    /** The name shown on the "Request sent" page, kept so recreation shows the same one. */
    private var sentName: String? = null
    private var fromClipboard = false
    private var sentKey: String? = null
    private var approvedSeen = false
    private var approvedShown = false
    private var sentReading = false
    private var approvedName: String? = null
    private var connected = false
    private var connectedContact: String? = null
    private var connectedName: String? = null
    private var flightId = 0L
    private var pollStarted = false

    /**
     * What a theme, language or font-size change keeps: the link and the page's whole state, in
     * memory only — including whether the gate was passed and whether a Connect is in flight.
     */
    private class Held(val link: InviteLink?, val preview: JSONObject?, val sent: Boolean,
        val errorText: String?, val typedName: String?, val begun: Boolean, val deciding: Boolean,
        val contactName: String?, val alreadyContact: Boolean, val sentName: String?, val flightId: Long,
        val lineErrorText: String?, val modelData: JSONObject?, val titleText: String?,
        val fromClipboard: Boolean, val sentKey: String?, val approvedSeen: Boolean,
        val approvedName: String?, val connected: Boolean, val connectedContact: String?, val connectedName: String?)

    private var connectButton: TextView? = null
    private var offCard: LinearLayout? = null
    private var stoppedCard: LinearLayout? = null
    private var enrollmentCard: LinearLayout? = null
    private var waitingLine: TextView? = null
    private var errorLine: TextView? = null
    private var conflictLine: TextView? = null
    private var nameField: EditText? = null

    private val statusPoll = object : Runnable {
        override fun run() {
            // Every early return leaves nothing posted, so pollStarted must go false with it.
            if (preview == null || isFinishing || isDestroyed) {
                pollStarted = false
                return
            }
            if (sent) {
                if (front) readSent()
                column.postDelayed(this, 1_000L)
                return
            }
            // A Connect in flight on the previous instance publishes here: take its answer over.
            var takenOverError = false
            val answer = if (deciding) InviteFlight.take(flightId) else null
            if (answer != null) {
                deciding = false
                flightId = 0L
                if (answer.result != null) {
                    sent = true
                    showSent()
                    return
                }
                showErrorLine(getString(internetError(answer.error.orEmpty())))
                applyModel()
                takenOverError = true
            }
            if (!takenOverError && front) readStatus()
            column.postDelayed(this, if (deciding) 500L else 2000L)
        }
    }

    /** Start the status poll once; calling again while it runs starts nothing more. */
    private fun startPollOnce() {
        if (pollStarted) return
        pollStarted = true
        column.postDelayed(statusPoll, 2000)
    }

    override fun onRetainNonConfigurationInstance(): Any? =
        Held(link, preview, sent, errorText, nameField?.text?.toString(), begun, deciding,
            contactName, alreadyContact, sentName, flightId, lineErrorText, model.data,
            head.title.text?.toString(), fromClipboard, sentKey, approvedSeen, approvedName,
            connected, connectedContact, connectedName)

    override fun onCreate(state: Bundle?) {
        window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        super.onCreate(state)
        setHeadTitle(R.string.invite_open_title)
        // A theme, language or font-size change recreates this page with its link kept in memory, as
        // on the invite page: restore it whole instead of asking for the link again.
        (lastNonConfigurationInstance as? Held)?.takeIf { it.link != null }?.let { held ->
            link = held.link
            preview = held.preview
            sent = held.sent
            begun = held.begun
            deciding = held.deciding
            contactName = held.contactName
            alreadyContact = held.alreadyContact
            sentName = held.sentName
            fromClipboard = held.fromClipboard
            sentKey = held.sentKey
            approvedSeen = held.approvedSeen
            approvedShown = held.approvedSeen
            approvedName = held.approvedName
            connected = held.connected
            connectedContact = held.connectedContact
            connectedName = held.connectedName
            flightId = held.flightId
            lineErrorText = held.lineErrorText
            // The last known status comes back with the page, so Connect and the cards are right at
            // once instead of waiting for the first poll; that poll then refreshes it below.
            held.modelData?.let { model = InternetModel(it) }
            head.title.text = held.titleText ?: titleText(held.link!!.name)
            // Sent first: a page that already sent its request stays sent, preview or not. A page
            // that had not begun has passed no gate: it goes through gate() again, never to inspect.
            when {
                held.sent && held.connected -> showConnected()
                held.sent && held.approvedSeen -> showApproved()
                held.sent -> showSent()
                !held.begun -> gate()
                held.errorText != null -> showError(held.errorText)
                preview != null -> {
                    render()
                    held.typedName?.let { nameField?.setText(it) }
                    readStatus()
                    startPollOnce()
                }
                else -> inspect()
            }
            return
        }
        // The link arrives only through the memory hand-over. Nothing handed in this process (a fresh
        // start, or a restore after process death) means there is no link to show here.
        val handed = InviteLinkHandover.take()
        if (!handed.handed) {
            showError(getString(R.string.invite_open_again))
            return
        }
        val opened = handed.link
        if (opened == null) {
            showError(getString(R.string.invite_link_bad))
            return
        }
        link = opened
        fromClipboard = handed.fromClipboard
        TestingTelemetry.recordInviteLinkApp() // testing telemetry (D-118)
        head.title.text = titleText(opened.name)
        gate()
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        // A second link while this page is open replaces the first, after the same checks. It, too,
        // arrives only through the hand-over; this intent itself carries nothing. Nothing handed over
        // means this is not a new link at all: after process death Android calls onCreate first (which
        // takes the link) and then onNewIntent, and that second call must leave the page as it is.
        val handed = InviteLinkHandover.take()
        if (!handed.handed) return
        generation++
        column.removeCallbacks(statusPoll)
        pollStarted = false
        preview = null
        deciding = false
        sent = false
        begun = false
        awaitingGuide = false
        // Everything of the first link goes: no name or error of theirs may show for the second.
        contactName = null
        alreadyContact = false
        errorText = null
        lineErrorText = null
        sentName = null
        fromClipboard = handed.fromClipboard
        sentKey = null
        approvedSeen = false
        approvedShown = false
        approvedName = null
        connected = false
        connectedContact = null
        connectedName = null
        sentReading = false
        flightId = 0L
        model = InternetModel()
        connectButton = null
        offCard = null
        stoppedCard = null
        enrollmentCard = null
        waitingLine = null
        errorLine = null
        conflictLine = null
        nameField = null
        column.removeAllViews()
        val opened = handed.link
        if (opened == null) {
            // A refused link replaces the page and stops anything still pending for the first one:
            // closing the terms dialog keeps its answer from starting anything afterwards.
            link = null
            terms.close()
            setHeadTitle(R.string.invite_open_title)
            showError(getString(R.string.invite_link_bad))
            return
        }
        link = opened
        TestingTelemetry.recordInviteLinkApp() // testing telemetry (D-118)
        head.title.text = titleText(opened.name)
        gate()
    }

    /** The terms and the first-launch guide are not bypassed by arriving here from a link. */
    private fun gate() {
        if (link == null) return
        if (!Terms.agreed(this)) {
            terms.askOnce { afterTerms() }
            return
        }
        afterTerms()
    }

    private fun afterTerms() {
        if (link == null) return
        if (Guide.shouldShow(Terms.agreed(this), Guide.seen(this))) {
            if (!awaitingGuide) {
                awaitingGuide = true
                startActivity(Intent(this, GuideActivity::class.java))
            }
            return
        }
        if (!begun) {
            begun = true
            begin()
        }
    }

    override fun onResume() {
        super.onResume()
        front = true
        visibleContact = preview?.optString("contact")?.takeIf { it.isNotEmpty() }
        if (awaitingGuide && Terms.agreed(this) && !Guide.shouldShow(true, Guide.seen(this))) {
            awaitingGuide = false
            if (!begun) {
                begun = true
                begin()
            }
        }
        if (preview != null) startPollOnce()
        if (sent && connected) showConnected()
    }

    override fun onPause() {
        front = false
        if (visibleContact != null) visibleContact = null
        column.removeCallbacks(statusPoll)
        pollStarted = false
        super.onPause()
    }

    override fun onDestroy() {
        column.removeCallbacks(statusPoll)
        pollStarted = false
        terms.close()
        super.onDestroy()
    }

    override fun onRequestPermissionsResult(code: Int, permissions: Array<out String>, results: IntArray) {
        if (startFlow.onPermissionResult(code, permissions, results)) return
        super.onRequestPermissionsResult(code, permissions, results)
    }

    /**
     * Starting Pathweft, only ever from a tap on this page. Opening a link alone starts nothing,
     * contacts no relay and opens no permission dialog; inspecting the invite works with a stopped
     * node. The tests count these calls.
     */
    private fun maybeStartNetwork() {
        if (BuildConfig.DEBUG) pictureStartCount++
        if (!NodeController.running && !PathweftService.active && Terms.agreed(this)) {
            startFlow.startNetwork(bluetooth = false)
        }
    }

    private fun begin() {
        inspect()
    }

    private fun inspect() {
        val current = link ?: return
        val gen = generation
        if (BuildConfig.DEBUG && picturePreview != null) {
            preview = picturePreview
            model = (if (BuildConfig.DEBUG) pictureStatus else null)?.let { InternetModel(it) } ?: InternetModel()
            render()
            startPollOnce()
            return
        }
        if (BuildConfig.DEBUG && pictureInspectError != null) {
            inspectFailed(pictureInspectError!!.removePrefix("internet:"))
            return
        }
        NodeController.internetAsk("internet_invite_inspect", JSONObject().put("text", current.inviteText)) { reply ->
            ifOpen {
                if (gen != generation) return@ifOpen
                if (!reply.optBoolean("ok")) {
                    inspectFailed(reply.optString("error").removePrefix("internet:"))
                    return@ifOpen
                }
                preview = reply.getJSONObject("result")
                readStatus()
            }
        }
    }

    /**
     * An inspect answer that is not a preview or an error to show. "Already connected" here means a
     * request of ours for this invite is already pending (the core refuses a second exchange), so the
     * page says the request was sent, with no name claimed, instead of refusing the person.
     */
    private fun inspectFailed(code: String) {
        if (code == "already_connected") {
            sent = true
            showSent()
        } else showError(getString(internetError(code)))
    }

    /** One status read: keeps the last known state on a failed read, as the old approval dialog did. */
    private fun readStatus() {
        val gen = generation
        if (BuildConfig.DEBUG && pictureStatus != null) {
            model = InternetModel(pictureStatus!!)
            applyModel()
            return
        }
        NodeController.internetAsk("internet_status") { reply ->
            ifOpen {
                if (gen != generation || preview == null) return@ifOpen
                if (reply.optBoolean("ok")) {
                    model = InternetModel(reply.getJSONObject("result"))
                    if (column.childCount == 0) {
                        render()
                        startPollOnce()
                    } else applyModel()
                } else if (column.childCount == 0) {
                    render()
                    startPollOnce()
                }
            }
        }
    }

    private fun savedContactKeys(): Set<String> {
        if (BuildConfig.DEBUG && pictureContactKeys != null) return pictureContactKeys!!.toSet()
        return savedContactKeysOf(this).toSet()
    }

    private fun render() {
        val current = link ?: return
        val row = preview ?: return
        errorText = null
        column.removeAllViews()
        connectButton = null
        offCard = null
        stoppedCard = null
        enrollmentCard = null
        waitingLine = null
        errorLine = null
        conflictLine = null
        nameField = null
        val key = row.optString("public_key")
        val names = if (BuildConfig.DEBUG && pictureContactNames != null) pictureContactNames!!
            else ContactNames.read(this)
        val savedKeys = savedContactKeys()
        val activeKeys = model.activeKeys()
        // A saved name alone never makes this a contact: only a saved key or an active binding does,
        // so the safety code stays visible for a name-only match, a stopped or setting-up binding,
        // and anybody whose contact was deleted or blocked since.
        val isContact = inviteIsContact(key, savedKeys, activeKeys)
        alreadyContact = isContact
        // For a contact, every name shown is the name saved on this phone, never the link's claim.
        contactName = names[key]
        head.title.text = titleText(if (isContact) contactName else current.name)
        openedAt = SystemClock.uptimeMillis()

        val body = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(look.px(20f), look.px(14f), look.px(20f), 0)
        }
        addFromClipboardLine(body)
        val shownContact = row.optString("contact").takeIf { it.isNotEmpty() }
        if (shownContact != null) visibleContact = shownContact
        if (isContact) {
            val who = contactName
            body.addView(look.internetRunning(look.ink).apply {
                text = if (who != null) getString(R.string.invite_open_contact_named, FeedText.bidiWrap(who))
                    else getString(R.string.invite_open_contact)
                setPadding(0, 0, 0, look.px(14f))
            })
            body.addView(LinearLayout(this).apply {
                orientation = LinearLayout.VERTICAL
                background = look.internetRounded(look.bar)
                setPadding(look.px(16f), look.px(14f), look.px(16f), look.px(14f))
                addView(look.internetTitle().apply {
                    text = if (who != null) getString(R.string.invite_open_contact_card_named, FeedText.bidiWrap(who))
                        else getString(R.string.invite_open_contact_card)
                })
                addView(look.internetRunning(look.soft).apply {
                    text = if (who != null) getString(R.string.invite_open_contact_help_named, FeedText.bidiWrap(who))
                        else getString(R.string.invite_open_contact_help)
                    setPadding(0, look.px(4f), 0, 0)
                })
            }, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { bottomMargin = look.px(14f) })
        } else {
            // A claimed name with no readable form after the invisible marks are dropped is no name.
            val claimed = current.name?.takeIf { Contacts.hasLook(it) }
            body.addView(look.internetRunning(look.ink).apply {
                text = if (claimed != null) pairTexts.text(PairMsg.INVITE_INTRO_NAMED, FeedText.bidiWrap(claimed))
                    else pairTexts.text(PairMsg.INVITE_INTRO)
                setPadding(0, 0, 0, look.px(14f))
            })
            val groups = safetyCodeGroups(row.getString("code"))
            val spoken = safetyCodeSpoken(this, groups)
            body.addView(look.label(15.5f, look.soft).apply {
                text = pairTexts.text(PairMsg.INVITE_SAFETY_LABEL)
                look.heading(this)
            })
            body.addView(PersonCodeGrid(this, look).apply {
                id = R.id.invite_open_code
                show(groups)
                setPadding(0, look.px(4f), 0, look.px(8f))
                contentDescription = spoken
                isFocusable = true
                accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
            }, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
            body.addView(look.internetRunning(look.soft).apply {
                text = if (claimed != null) pairTexts.text(PairMsg.INVITE_COMPARE_NAMED, FeedText.bidiWrap(claimed))
                    else pairTexts.text(PairMsg.INVITE_COMPARE)
                setPadding(0, 0, 0, look.px(14f))
            })
            // Like the contact card flow: a claimed name too close to another contact's stays out of
            // the field, with the different-key warning, and Connect refuses to save that name. A
            // claimed name too close to this phone's own name gets its own warning instead.
            val conflictKey = inviteNameConflict(savedKeys.toList(), names, key, claimed)
            val ownClash = conflictKey == null && inviteOwnNameClash(claimed, ContactNames.own(this))
            body.addView(look.internetRunning(look.ink).apply {
                text = pairTexts.text(PairMsg.INVITE_NAME)
                look.heading(this)
                setPadding(0, 0, 0, look.px(4f))
            })
            val field = EditText(this).apply {
                id = R.id.invite_open_name
                setHint(R.string.contact_name_hint)
                filters = arrayOf(InputFilter.LengthFilter(Contacts.MAX_NAME))
                protectInput()
                minimumHeight = look.px(52f)
                // The claimed name is only a suggestion here: it is saved only on Connect, below.
                setText(if (conflictKey == null && !ownClash) claimed.orEmpty() else "")
            }
            nameField = field
            body.addView(field, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
            val conflict = look.internetRunning(look.wait).apply {
                visibility = View.GONE
                setPadding(0, look.px(10f), 0, 0)
                accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
                if (conflictKey != null) {
                    text = getString(R.string.invite_name_conflict,
                        FeedText.bidiWrap(names[conflictKey].orEmpty()), SavedMessages.shortId(conflictKey))
                    visibility = View.VISIBLE
                } else if (ownClash) {
                    text = getString(R.string.invite_own_name_warning)
                    visibility = View.VISIBLE
                }
            }
            conflictLine = conflict
            body.addView(conflict)
        }

        // Internet chat off, so turned off by the person: it stays off without a tap here.
        val off = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            background = look.internetRounded(look.waitTint)
            setPadding(look.px(16f), look.px(14f), look.px(16f), look.px(14f))
            addView(look.internetRunning(look.ink).apply { text = getString(R.string.invite_open_off) })
            val actions = LinearLayout(context).apply {
                orientation = LinearLayout.HORIZONTAL
                setPadding(0, look.px(10f), 0, 0)
                addView(look.internetFilledButton(context, getString(R.string.internet_enable), attention = true) {
                    turnOnInternet {
                        maybeStartNetwork()
                        readStatus()
                    }
                }.apply { filterTouchesWhenObscured = true })
                addView(look.internetTextButton(context, getString(R.string.internet_read_more), look.wait) {
                    showInternetExplanation()
                }.apply { filterTouchesWhenObscured = true })
            }
            addView(actions)
        }
        offCard = off
        body.addView(off, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply {
            topMargin = look.px(14f)
        })

        // Pathweft stopped: opening the link started nothing, so turning it on is its own tap here.
        val stopped = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            background = look.internetRounded(look.waitTint)
            setPadding(look.px(16f), look.px(14f), look.px(16f), look.px(14f))
            addView(look.internetRunning(look.ink).apply { text = getString(R.string.invite_open_pathweft_off) })
            addView(look.internetFilledButton(context, getString(R.string.invite_open_turn_on_pathweft), attention = true) {
                maybeStartNetwork()
                readStatus()
            }.apply { filterTouchesWhenObscured = true }, LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { topMargin = look.px(10f) })
        }
        stoppedCard = stopped
        body.addView(stopped, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply {
            topMargin = look.px(14f)
        })

        // Missing internet setup cannot be repaired by turning internet chat on: the internet page
        // owns the Set up again action that fixes it, so this button only leads there.
        val enrollment = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            background = look.internetRounded(look.waitTint)
            setPadding(look.px(16f), look.px(14f), look.px(16f), look.px(14f))
            addView(look.internetRunning(look.ink).apply { text = getString(R.string.internet_missing) })
            addView(look.internetFilledButton(context, getString(R.string.internet_reset), attention = true) {
                startActivity(Intent(this@InviteOpenActivity, InternetSettingsActivity::class.java))
            }.apply { filterTouchesWhenObscured = true }, LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply {
                topMargin = look.px(10f)
            })
        }
        enrollmentCard = enrollment
        body.addView(enrollment, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply {
            topMargin = look.px(14f)
        })

        val waiting = look.internetRunning(look.wait, font = look.semibold).apply {
            setPadding(0, look.px(14f), 0, 0)
            accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
        }
        waitingLine = waiting
        body.addView(waiting)

        val error = look.internetRunning(look.wait).apply {
            visibility = View.GONE
            setPadding(0, look.px(14f), 0, 0)
            accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
        }
        errorLine = error
        body.addView(error)

        // The same sentence as on the approval page, before Connect: new relays are checked and added.
        if (row.optJSONArray("new_relays")?.length()?.let { it > 0 } == true) {
            body.addView(look.internetRunning(look.soft).apply {
                text = getString(R.string.internet_new)
                setPadding(0, look.px(14f), 0, 0)
            })
        }

        val connect = look.internetFilledButton(this, pairTexts.text(PairMsg.INVITE_SEND)) { connect() }.apply {
            id = R.id.pair_invite_send
            filterTouchesWhenObscured = true
            isEnabled = false
        }
        connectButton = connect
        body.addView(connect, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply {
            topMargin = look.px(16f)
        })
        val pendingNote = look.pairCard(this, look.bar)
        pendingNote.addView(look.internetRunning(look.soft).apply {
            text = pairTexts.text(PairMsg.INVITE_PENDING_NOTE)
        })
        body.addView(pendingNote, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply {
            topMargin = look.px(12f)
        })
        val left = timeLeftSeconds(row.getLong("expires"), System.currentTimeMillis() / 1000)
        val whenText = pairTexts.time(left ?: TimeLeft.Unknown)
        val relays = runCatching { row.hosts() }.getOrDefault("")
        val expiryText = when {
            left == TimeLeft.Ended -> getString(R.string.pair_invite_ended)
            left == null -> if (relays.isNotEmpty()) getString(R.string.pair_invite_ends_unknown, relays)
                else getString(R.string.pair_invite_ends_unknown_no_relays)
            relays.isNotEmpty() -> pairTexts.text(PairMsg.INVITE_ENDS, whenText, relays)
            else -> pairTexts.text(PairMsg.INVITE_ENDS_NO_RELAYS, whenText)
        }
        body.addView(look.internetRunning(look.soft).apply {
            text = expiryText
            setPadding(0, look.px(14f), 0, 0)
        })
        column.addView(body)
        scroll.post { scroll.scrollTo(0, 0) }
        // An error line kept over recreation shows again on the rebuilt page.
        lineErrorText?.let { showErrorLine(it) }
        applyModel()
    }

    /** Buttons and the off/stopped/waiting lines follow the last status read; nothing connects while off. */
    private fun applyModel() {
        val row = preview ?: return
        val off = model.state == "off"
        val enrollment = model.state == "needs_enrollment"
        val stopped = model.state == "stopped"
        offCard?.visibility = if (off) View.VISIBLE else View.GONE
        enrollmentCard?.visibility = if (enrollment) View.VISIBLE else View.GONE
        stoppedCard?.visibility = if (stopped) View.VISIBLE else View.GONE
        val waiting = waitingLine
        if (waiting != null) {
            if (!off && !enrollment && !stopped && model.state != "on") {
                waiting.visibility = View.VISIBLE
                val text = internetLabel(model) + " " + getString(R.string.invite_open_waiting)
                if (waiting.text.toString() != text) waiting.text = text
            } else waiting.visibility = View.GONE
        }
        // An active contact stays connectable: the core may allow pairing again, and its answer is
        // shown as it comes back, instead of guessing here.
        val enabled = model.state == "on" && !deciding && !sent
        connectButton?.isEnabled = enabled
    }

    /**
     * The one title form for every place it is set: a name with no readable form counts as no name.
     * Callers pass the saved name for a contact (never the link's claim) or the claim for a stranger.
     */
    // State comes from the native node; never save names, codes or links in saved instance state.
    override fun onSaveInstanceState(outState: Bundle) {}

    private fun titleText(name: String?): String {
        val readable = name?.takeIf { Contacts.hasLook(it) }
        return readable?.let { pairTexts.text(PairMsg.INVITE_TITLE_NAMED, FeedText.bidiWrap(it)) }
            ?: pairTexts.text(PairMsg.INVITE_TITLE)
    }

    private fun showErrorLine(text: String) {
        lineErrorText = text
        val line = errorLine ?: return
        line.visibility = View.VISIBLE
        if (line.text.toString() != text) line.text = text
    }

    private fun connect() {
        if (deciding || sent || preview == null) return
        if (SystemClock.uptimeMillis() - openedAt < 500) return
        // A new attempt clears the error of the last one.
        lineErrorText = null
        errorLine?.visibility = View.GONE
        val current = link ?: return
        val row = preview!!
        val key = row.getString("public_key")
        if (row.getLong("expires") > 0 && row.getLong("expires") <= System.currentTimeMillis() / 1000) {
            showErrorLine(getString(R.string.pair_error_expired))
            return
        }
        // The name is saved only now, on this tap and after the request is sent: never the claim alone.
        // A name too close to another contact's is refused, as the contact card flow refuses it.
        val typed = if (alreadyContact) null else nameField?.text?.toString()?.let { Contacts.label(it) }
        if (!alreadyContact && typed != null) {
            val names = if (BuildConfig.DEBUG && pictureContactNames != null) pictureContactNames!!
                else ContactNames.read(this)
            val conflictKey = inviteNameConflict(savedContactKeys().toList(), names, key, typed)
            if (conflictKey != null) {
                nameField?.error = getString(R.string.contact_name_taken,
                    FeedText.bidiWrap(names[conflictKey].orEmpty()))
                val line = conflictLine
                if (line != null) {
                    line.text = getString(R.string.invite_name_conflict,
                        FeedText.bidiWrap(names[conflictKey].orEmpty()), SavedMessages.shortId(conflictKey))
                    line.visibility = View.VISIBLE
                }
                return
            }
            if (inviteOwnNameClash(typed, ContactNames.own(this))) {
                nameField?.error = getString(R.string.invite_own_name_warning)
                val line = conflictLine
                if (line != null) {
                    line.text = getString(R.string.invite_own_name_warning)
                    line.visibility = View.VISIBLE
                }
                return
            }
        }
        deciding = true
        flightId = InviteFlight.begin()
        applyModel()
        connectButton?.isEnabled = false
        val gen = generation
        val flight = flightId
        fun saveName(result: JSONObject) {
            // The name belongs to this request: it is saved on the application context as soon as the
            // answer arrives, even if the page was closed or the link replaced in the meantime. Only
            // the page itself is guarded below.
            val savedKey = result.optString("public_key", key)
            if (!typed.isNullOrEmpty()) ContactNames.save(applicationContext, savedKey, typed, now = true)
        }
        fun succeeded(result: JSONObject) {
            if (gen != generation) return
            deciding = false
            sent = true
            sentKey = result.optString("public_key", key).ifEmpty { key }
            showSent()
        }
        fun failed(code: String) {
            if (gen != generation) return
            deciding = false
            showErrorLine(getString(internetError(code)))
            applyModel()
        }
        if (BuildConfig.DEBUG && pictureAcceptError != null) {
            pictureAcceptCount++
            val code = pictureAcceptError!!.removePrefix("internet:")
            if (pictureAcceptDelayMs > 0) {
                column.postDelayed({
                    InviteFlight.publish(flight, null, code)
                    failed(code)
                }, pictureAcceptDelayMs)
            } else {
                InviteFlight.publish(flight, null, code)
                failed(code)
            }
            return
        }
        if (BuildConfig.DEBUG && pictureAcceptResult != null) {
            pictureAcceptCount++
            val pictured = pictureAcceptResult!!
            if (pictureAcceptDelayMs > 0) {
                column.postDelayed({
                    InviteFlight.publish(flight, pictured, null)
                    saveName(pictured)
                    succeeded(pictured)
                }, pictureAcceptDelayMs)
            } else {
                InviteFlight.publish(flight, pictured, null)
                saveName(pictured)
                succeeded(pictured)
            }
            return
        }
        if (BuildConfig.DEBUG) pictureAcceptCount++
        NodeController.internetAsk("internet_invite_accept",
            JSONObject().put("text", current.inviteText).put("public_key", key)) { reply ->
            // Save and publish before ifOpen: a closed or recreated page must not lose either.
            val result = if (reply.optBoolean("ok")) reply.getJSONObject("result").also(::saveName) else null
            InviteFlight.publish(flight, result, reply.optString("error").removePrefix("internet:"))
            ifOpen {
                if (result != null) succeeded(result)
                else failed(reply.optString("error").removePrefix("internet:"))
            }
        }
    }

    private fun addFromClipboardLine(parent: LinearLayout) {
        if (!fromClipboard) return
        parent.addView(look.internetRunning(look.soft).apply {
            id = R.id.invite_open_from_clipboard
            text = getString(R.string.invite_open_from_clipboard)
            setPadding(0, 0, 0, look.px(12f))
        })
    }

    private fun showSent() {
        column.removeAllViews()
        column.removeCallbacks(statusPoll)
        pollStarted = false
        approvedShown = false
        // The name the person typed here, or the name already saved for them; never the link's claim.
        // A recreated page reuses the name this page already showed.
        if (sentName == null) {
            val typed = if (alreadyContact) null else nameField?.text?.toString()?.let { Contacts.label(it) }
            sentName = typed ?: contactName
        }
        val name = sentName
        val body = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(look.px(20f), look.px(20f), look.px(20f), 0)
            addFromClipboardLine(this)
            addView(look.internetTitle().apply {
                text = pairTexts.text(PairMsg.INVITE_SENT_TITLE)
                look.heading(this)
                setPadding(0, 0, 0, look.px(8f))
            })
            addView(look.internetRunning(look.soft).apply {
                text = if (name != null) pairTexts.text(PairMsg.INVITE_SENT_NAMED, FeedText.bidiWrap(name))
                    else pairTexts.text(PairMsg.INVITE_SENT)
                setPadding(0, 0, 0, look.px(16f))
            })
            addView(look.pairButton(context, pairTexts.text(PairMsg.INVITE_SENT_DONE), primary = false) { finish() }.apply {
                id = R.id.pair_invite_done
            }, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        }
        column.addView(body)
        scroll.post { scroll.scrollTo(0, 0) }
        if (preview != null) startPollOnce()
    }

    private fun readSent() {
        if (sentReading || connected) return
        val gen = generation
        if (BuildConfig.DEBUG && picturePendingOutgoing != null) {
            applySent(PendingOutgoing.parse(picturePendingOutgoing!!))
            return
        }
        sentReading = true
        NodeController.internetAsk("internet_pending_outgoing") { reply ->
            ifOpen {
                sentReading = false
                if (gen != generation || !sent) return@ifOpen
                if (reply.optBoolean("ok")) applySent(PendingOutgoing.parse(reply.getJSONObject("result")))
            }
        }
    }

    private fun applySent(pending: PendingOutgoing) {
        val key = sentKey ?: preview?.optString("public_key")?.takeIf { it.isNotEmpty() }
        val ready = when {
            key != null -> pending.ready.firstOrNull { it.publicKey == key }
            // Older already_connected state may lack a preview: show the first waiting ready row.
            else -> pending.ready.firstOrNull()
        }
        if (ready != null) {
            approvedSeen = true
            approvedName = ready.name?.takeIf { it.isNotEmpty() } ?: sentName
            if (!approvedShown && !connected) {
                approvedShown = true
                showApproved()
            }
            return
        }
        if (keysOfThisPersonSaved(key) && (approvedSeen || !alreadyContact)) {
            connected = true
            connectedContact = preview?.optString("contact")?.takeIf { it.isNotEmpty() } ?: key
            connectedName = sentName ?: approvedName ?: contactName ?: preview?.optString("name")
            visibleContact = connectedContact
            showConnected()
        }
    }

    private fun keysOfThisPersonSaved(key: String?): Boolean =
        key != null && key in savedContactKeys()

    private fun showApproved() {
        column.removeAllViews()
        column.removeCallbacks(statusPoll)
        pollStarted = false
        ChatNotifications.cancelPendingReady(this)
        val name = approvedName ?: sentName ?: contactName
        val body = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(look.px(20f), look.px(20f), look.px(20f), 0)
            addFromClipboardLine(this)
            addView(look.internetTitle().apply {
                id = R.id.invite_open_approved
                text = if (name != null) pairTexts.text(PairMsg.FINISH_HEADING_NAMED, FeedText.bidiWrap(name))
                    else pairTexts.text(PairMsg.FINISH_HEADING)
                look.heading(this)
                setPadding(0, 0, 0, look.px(12f))
            })
            addView(look.internetRunning(look.soft).apply {
                text = pairTexts.text(PairMsg.INVITE_APPROVED_DETAIL)
                setPadding(0, 0, 0, look.px(16f))
            })
            addView(look.pairButton(context, pairTexts.text(PairMsg.INVITE_CONFIRM_CODE)) {
                startActivity(Intent(this@InviteOpenActivity, FinishConnectingActivity::class.java))
            }.apply {
                id = R.id.pair_invite_confirm_code
                filterTouchesWhenObscured = true
            }, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        }
        column.addView(body)
        scroll.post { scroll.scrollTo(0, 0) }
        // Keep following the shared state: if finishing completes, the page shows Connected by itself.
        startPollOnce()
    }

    private fun showConnected() {
        column.removeAllViews()
        column.removeCallbacks(statusPoll)
        pollStarted = false
        ChatNotifications.cancelPendingReady(this)
        ChatNotifications.cancelPendingConnected(this)
        val name = connectedName ?: sentName ?: approvedName ?: contactName
        val contact = connectedContact ?: preview?.optString("contact") ?: ""
        if (contact.isNotEmpty()) visibleContact = contact
        val body = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(look.px(20f), look.px(20f), look.px(20f), 0)
            addFromClipboardLine(this)
            addView(look.internetTitle().apply {
                id = R.id.invite_open_connected
                text = if (name != null) pairTexts.text(PairMsg.COMPLETED_TITLE, FeedText.bidiWrap(name))
                    else pairTexts.text(PairMsg.COMPLETED_TITLE_UNNAMED)
                look.heading(this)
                setPadding(0, 0, 0, look.px(8f))
            })
            addView(look.internetRunning(look.soft).apply {
                text = getString(R.string.pair_finish_done_text)
                setPadding(0, 0, 0, look.px(16f))
            })
            addView(look.pairButton(context, if (name != null) pairTexts.text(PairMsg.MESSAGE, FeedText.bidiWrap(name))
                else pairTexts.text(PairMsg.MESSAGE_UNNAMED)) {
                if (contact.isNotEmpty()) startActivity(Intent(this@InviteOpenActivity, GroupChatActivity::class.java)
                    .putExtra(GroupChatActivity.EXTRA_CONTACT, contact)
                    .putExtra("name", name))
            }.apply {
                id = R.id.pair_invite_message
                filterTouchesWhenObscured = true
            }, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
            addView(look.pairButton(context, pairTexts.text(PairMsg.DONE), primary = false) { finish() }.apply {
                id = R.id.pair_invite_done
            }, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = look.px(8f) })
        }
        column.addView(body)
        scroll.post { scroll.scrollTo(0, 0) }
    }

    private fun showError(text: String) {
        errorText = text
        generation++
        column.removeCallbacks(statusPoll)
        pollStarted = false
        preview = null
        connectButton = null
        column.removeAllViews()
        column.addView(look.internetRunning(look.wait).apply {
            this.text = text
            setPadding(look.px(20f), look.px(14f), look.px(20f), look.px(12f))
            accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
        })
        column.addView(look.internetFilledButton(this, getString(R.string.internet_done), plain = true) { finish() },
            LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply {
                setMargins(look.px(20f), 0, look.px(20f), 0)
            })
    }

    companion object {
        /**
         * Only for the instrumented tests of this page, and only in debug builds (every read above checks
         * `BuildConfig.DEBUG`): made-up preview, status and contacts, so the page can be shown without a
         * node. Null in the app.
         */
        @Volatile internal var picturePreview: JSONObject? = null
        @Volatile internal var pictureStatus: JSONObject? = null
        @Volatile internal var pictureContactKeys: List<String>? = null
        @Volatile internal var pictureContactNames: Map<String, String>? = null
        @Volatile internal var pictureAcceptResult: JSONObject? = null
        @Volatile internal var pictureAcceptError: String? = null
        @Volatile internal var pictureAcceptCount = 0
        @Volatile internal var pictureAcceptDelayMs = 0L
        @Volatile internal var pictureInspectError: String? = null
        @Volatile internal var picturePendingOutgoing: JSONObject? = null
        /** Contact whose invite page is in front, so the connected notice is skipped while the page changes itself. */
        @Volatile internal var visibleContact: String? = null
        /** How often opening or using this page asked to start Pathweft (debug tests only). */
        @Volatile internal var pictureStartCount = 0
    }
}
