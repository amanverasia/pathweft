package org.estudely.pathweft

import android.app.Activity
import android.content.ClipboardManager
import android.content.Intent
import android.content.res.ColorStateList
import android.os.Bundle
import android.os.SystemClock
import android.text.InputFilter
import android.view.Gravity
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.widget.EditText
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.TextView
import android.widget.Toast
import org.json.JSONObject
import java.util.concurrent.RejectedExecutionException

/**
 * One "Add a person" screen (E-121, picture 1): own one-time code, scan, share link, paste,
 * active invite links, legacy card, and the cards for waiting requests, pairing, finishing and
 * finish connecting. State comes from the native node; nothing sensitive is logged or saved.
 */
internal class AddPersonActivity : InternetPage() {
    private val texts by lazy { PairResourceTexts(resources) }
    private val dialogs by lazy { ContactDialogs(this) }
    private val cards = CardScan(this)
    private val start = StartFlow(this) { if (active) refresh() }

    private var active = false
    private var reading = false
    private var generation = 0
    private var lastPollAt = 0L
    private var seenPairRevision = -1L
    private var seenCollisionSeq = 0L
    private var seenRotatedSeq = 0L
    private var collisionUntil = 0L
    private var rotatedUntil = 0L
    private var internet: InternetModel? = null
    private var pairStatus: PairStatus? = null
    private var pendingOutgoing: PendingOutgoing? = null
    private var requests: List<IncomingRequestSummary> = emptyList()
    private var activeInviteRows: List<JSONObject> = emptyList()
    private var activeInviteSummaries: List<ActiveInviteSummary> = emptyList()
    private var qrFromCreate: PairQr? = null
    private var qrCreating = false
    private var qrError: String? = null
    private var qrSlotPx = 0
    private var namePromptHandled = false
    private var namePromptShowing = false
    private var qrRequestedForForeground = false
    private var lastQrAttemptAt = 0L
    private var loadingQr = false
    private var actionNotice: String? = null
    private var scannedText: String? = null
    private var scannedPublicKey: String? = null
    private var scannedCanFallback = false
    private var scanStartedAt: Long? = null
    private var fallbacking = false
    private var scanning = false
    private var shareCreating = false
    private var outgoingActing = false
    private var pendingActing = false
    private var completingActing = false
    private var addingLegacy = false
    private var shown: PairScreen? = null
    private var incomingDialog: android.app.Dialog? = null
    private var sheetModel: IncomingSheetModel? = null
    private var sheetSessionId: String? = null
    private var sheetHiddenForSession: String? = null
    private var declinedIncoming = false
    private val hiddenCompleted = mutableSetOf<String>()
    private val cardHolders = LinkedHashMap<String, CardHolder>()
    private var importingIncoming = false
    private var sheetDigits: PairDigitsInput? = null
    private var sheetConfirm: TextView? = null
    private var sheetError: TextView? = null
    private var sheetMatch: TextView? = null
    private var sheetNameField: EditText? = null
    private var sheetNameBlocked = false
    private var sheetClaimedName: String? = null
    private var sheetSavedName: String? = null
    private var sheetConflictLine: TextView? = null
    private var startAskedAt = 0L
    private var mayStart = false
    private var resumeInvite = false
    private var launchedStart = false

    private lateinit var introView: TextView
    private lateinit var cardsBox: LinearLayout
    private lateinit var noticeView: TextView
    private lateinit var offCard: LinearLayout
    private lateinit var offTitle: TextView
    private lateinit var offText: TextView
    private lateinit var turnOnButton: TextView
    private lateinit var contentBox: LinearLayout
    private lateinit var qrCard: LinearLayout
    private lateinit var qrSlot: android.widget.FrameLayout
    private lateinit var loadingView: TextView
    private lateinit var qrImage: ImageView
    private lateinit var nameView: TextView
    private lateinit var changeButton: TextView
    private lateinit var badgeView: TextView
    private lateinit var scanButton: TextView
    private lateinit var shareButton: TextView
    private lateinit var shareHint: TextView
    private lateinit var pasteButton: TextView
    private lateinit var activeLinksRow: LinearLayout
    private lateinit var activeLinksTitle: TextView
    private lateinit var activeLinksDetail: TextView
    private lateinit var legacyLink: TextView
    private var qrVisible = false
    private var refreshHandled = false

    private val tick = object : Runnable {
        override fun run() {
            if (!active) return
            NodeController.poll()
            if (fakeMode()) return
            val now = SystemClock.elapsedRealtime()
            val revision = NodeController.pairRevision
            val changed = revision != seenPairRevision
            if (changed) seenPairRevision = revision
            if (NodeController.pairCollisionSeq != seenCollisionSeq) {
                seenCollisionSeq = NodeController.pairCollisionSeq
                // Only say "code refreshed" when the node actually minted a new code.
                collisionUntil = if (NodeController.pairCollisionNewCode) now + 6_000L else 0L
            }
            if (NodeController.pairRotatedSeq != seenRotatedSeq) {
                seenRotatedSeq = NodeController.pairRotatedSeq
                rotatedUntil = if (NodeController.pairRotatedNewCode) now + 3_000L else 0L
            }
            if (collisionUntil != 0L && now >= collisionUntil) { collisionUntil = 0L; renderCurrent() }
            if (rotatedUntil != 0L && now >= rotatedUntil) { rotatedUntil = 0L; renderCurrent() }
            val pairing = pairStatus?.incoming != null || pairStatus?.outgoing?.state in listOf("checking", "challenged")
            val interval = if (pairing) 1_000L else 2_000L
            if (!reading && (changed || now - lastPollAt >= interval)) {
                lastPollAt = now
                refresh()
            }
            column.postDelayed(this, 500L)
        }
    }

    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        window.addFlags(android.view.WindowManager.LayoutParams.FLAG_SECURE)
        NodeController.initialize(this)
        setHeadTitle(R.string.network_add_person)
        column.setPadding(0, 0, 0, look.px(24f))
        buildViews()
        renderCurrent()
        if (state == null && intent.getBooleanExtra(START, false)) {
            launchedStart = true
            startIfStopped()
        }
    }

    override fun onResume() {
        super.onResume()
        AppUpdateWork.addingPerson = true
        active = true
        generation++
        reading = false
        qrRequestedForForeground = false
        lastPollAt = 0L
        seenPairRevision = NodeController.pairRevision
        seenCollisionSeq = NodeController.pairCollisionSeq
        seenRotatedSeq = NodeController.pairRotatedSeq
        outgoingActing = false
        pendingActing = false
        completingActing = false
        fallbacking = false
        if (fakeMode()) {
            applyFake()
            renderCurrent()
            return
        }
        column.removeCallbacks(tick)
        column.post(tick)
        if (!NodeController.running && launchedStart) startIfStopped()
        if (NodeController.running) requestQrIfNeeded(force = true)
        refresh()
    }

    override fun onPause() {
        AppUpdateWork.addingPerson = false
        active = false
        generation++
        reading = false
        // A create reply from this screen visit is dropped; never leave the loading flag stuck.
        qrCreating = false
        column.removeCallbacks(tick)
        super.onPause()
    }

    override fun onStop() {
        // Leaving the screen closes this phone's on-screen code; it never cancels an outgoing scan or an incoming session.
        if (!fakeMode() && NodeController.running) NodeController.pairAsk("pair_cancel", JSONObject().put("qr", true)) {}
        qrFromCreate = null
        qrError = null
        qrCreating = false
        namePromptHandled = false
        namePromptShowing = false
        pairStatus = pairStatus?.copy(qr = null)
        qrVisible = false
        loadingQr = false
        qrRequestedForForeground = false
        hiddenCompleted.clear()
        if (!fakeMode()) NodeController.clearRecentCompleted()
        super.onStop()
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (hasFocus) InviteClipboard.expire(this)
    }

    override fun onDestroy() {
        column.removeCallbacks(tick)
        incomingDialog?.dismiss()
        incomingDialog = null
        super.onDestroy()
    }

    // State comes from the native node; never save names, codes or links in saved instance state.
    override fun onSaveInstanceState(outState: Bundle) {}


    override fun onRequestPermissionsResult(code: Int, permissions: Array<out String>, results: IntArray) {
        if (start.onPermissionResult(code, permissions, results)) { if (active) refresh(); return }
        if (cards.onPermissionResult(code, results)) return
        super.onRequestPermissionsResult(code, permissions, results)
    }

    @Deprecated("Plain Activity result API")
    override fun onActivityResult(code: Int, resultCode: Int, data: Intent?) {
        @Suppress("DEPRECATION") super.onActivityResult(code, resultCode, data)
        cards.onActivityResult(code, resultCode, data) { _, card -> handleInput(card, PairScanSource.CAMERA) }
    }

    // ---- Views -------------------------------------------------------------

    private fun buildViews() {
        introView = look.internetRunning(look.soft).apply {
            id = R.id.pair_intro
            text = getString(R.string.pair_intro)
            setPadding(look.px(20f), look.px(4f), look.px(20f), look.px(8f))
        }
        column.addView(introView, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        cardsBox = LinearLayout(this).apply {
            id = R.id.pair_cards
            orientation = LinearLayout.VERTICAL
            accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
        }
        column.addView(cardsBox, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply {
            topMargin = look.px(4f)
        })
        noticeView = look.internetRunning(look.wait, font = look.semibold).apply {
            id = R.id.pair_notice
            visibility = View.GONE
            accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
            setPadding(look.px(20f), look.px(10f), look.px(20f), look.px(4f))
        }
        column.addView(noticeView, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))

        offCard = look.pairCard(this, look.bar, R.id.pair_network_off).apply {
            visibility = View.GONE
            offTitle = look.internetTitle().apply { look.heading(this) }
            offText = look.internetRunning(look.soft).apply { setPadding(0, look.px(4f), 0, look.px(12f)) }
            turnOnButton = look.pairButton(this@AddPersonActivity, getString(R.string.pair_turn_on)) {
                actionNotice = null
                startIfStopped()
            }.apply { id = R.id.pair_turn_on }
            addView(offTitle)
            addView(offText)
            addView(turnOnButton, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        }
        offCard.pairCardLayout(look, column)

        contentBox = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        qrCard = look.pairCard(this, look.bar).apply {
            setPadding(look.px(16f), look.px(16f), look.px(16f), look.px(14f))
            qrSlotPx = ownQrSlotPx()
            qrSlot = android.widget.FrameLayout(this@AddPersonActivity).apply { visibility = View.GONE }
            loadingView = look.internetRunning(look.soft).apply {
                id = R.id.pair_loading
                text = getString(R.string.pair_loading_qr)
                gravity = Gravity.CENTER
                setPadding(0, look.px(24f), 0, look.px(24f))
                visibility = View.GONE
            }
            qrSlot.addView(loadingView, android.widget.FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT))
            qrImage = qrView(this@AddPersonActivity).apply { id = R.id.pair_qr }
            qrSlot.addView(qrImage, android.widget.FrameLayout.LayoutParams(qrSlotPx, qrSlotPx, Gravity.CENTER))
            addView(qrSlot, LinearLayout.LayoutParams(MATCH_PARENT, qrSlotPx))
            val nameRow = LinearLayout(this@AddPersonActivity).apply {
                orientation = LinearLayout.HORIZONTAL
                gravity = Gravity.CENTER
                setPadding(0, look.px(10f), 0, 0)
            }
            nameView = look.label(20f, look.ink, look.semibold).apply {
                id = R.id.pair_name
                letterSpacing = -0.018f
            }
            changeButton = look.internetTextButton(this@AddPersonActivity, getString(R.string.pair_change_name), look.live) {
                actionNotice = null
                dialogs.askOwnName(done = {
                    qrRequestedForForeground = false
                    requestQrIfNeeded(force = true)
                })
            }.apply {
                id = R.id.pair_change
                setPadding(look.px(10f), 0, look.px(10f), 0)
            }
            nameRow.addView(nameView, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f))
            nameRow.addView(changeButton, LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { marginStart = look.px(4f) })
            addView(nameRow)
            badgeView = look.pairPill(this@AddPersonActivity, "", look.tint, look.live, R.id.pair_badge).apply {
                setPadding(look.px(14f), look.px(6f), look.px(14f), look.px(6f))
                layoutParams = LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply {
                    gravity = Gravity.CENTER_HORIZONTAL
                    topMargin = look.px(8f)
                }
            }
            addView(badgeView)
        }
        contentBox.addView(qrCard, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply {
            setMargins(look.px(20f), look.px(8f), look.px(20f), look.px(6f))
        })

        scanButton = look.pairButton(this, getString(R.string.pair_scan)) { actionNotice = null; scan() }.apply {
            id = R.id.pair_scan
        }
        contentBox.addView(scanButton, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply {
            setMargins(look.px(20f), look.px(6f), look.px(20f), look.px(4f))
        })

        val actions = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.TOP
        }
        val shareColumn = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        shareButton = look.pairButton(this, getString(R.string.pair_share), primary = false) { shareLink() }.apply {
            id = R.id.pair_share
        }
        shareColumn.addView(shareButton, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        shareHint = look.label(12.5f, look.soft).apply {
            id = R.id.pair_share_hint
            gravity = Gravity.CENTER
            setPadding(look.px(4f), look.px(4f), look.px(4f), 0)
        }
        shareColumn.addView(shareHint, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        val pasteColumn = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        pasteButton = look.pairButton(this, getString(R.string.pair_paste), primary = false) { pasteCode() }.apply {
            id = R.id.pair_paste
        }
        pasteColumn.addView(pasteButton, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        actions.addView(shareColumn, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f).apply { marginEnd = look.px(6f) })
        actions.addView(pasteColumn, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f).apply { marginStart = look.px(6f) })
        contentBox.addView(actions, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply {
            setMargins(look.px(20f), look.px(4f), look.px(20f), look.px(4f))
        })

        activeLinksRow = LinearLayout(this).apply {
            id = R.id.pair_active_links
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(look.px(16f), look.px(14f), look.px(16f), look.px(14f))
            background = look.internetPressed(look.internetRounded(look.bar))
            isClickable = true
            isFocusable = true
            visibility = View.GONE
            setOnClickListener { if (activeInviteRows.isNotEmpty()) activeInvites(activeInviteRows, ::refresh) }
        }
        val activeWords = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        activeLinksTitle = look.internetTitle().apply { id = R.id.pair_active_links_title; look.heading(this) }
        activeLinksDetail = look.internetRunning(look.soft).apply { id = R.id.pair_active_links_detail }
        activeWords.addView(activeLinksTitle)
        activeWords.addView(activeLinksDetail)
        activeLinksRow.addView(activeWords, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f).apply { marginEnd = look.px(10f) })
        activeLinksRow.addView(ImageView(this).apply {
            setImageResource(R.drawable.ic_settings_chevron)
            imageTintList = ColorStateList.valueOf(look.soft)
            importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
        }, LinearLayout.LayoutParams(look.px(20f), look.px(20f)))
        contentBox.addView(activeLinksRow, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply {
            setMargins(look.px(20f), look.px(8f), look.px(20f), look.px(4f))
        })

        legacyLink = look.internetTextButton(this, getString(R.string.pair_legacy_link), look.live) {
            actionNotice = null
            showLegacyCard()
        }.apply { id = R.id.pair_legacy_link }
        contentBox.addView(legacyLink, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply {
            setMargins(look.px(20f), look.px(8f), look.px(20f), 0)
        })
        column.addView(contentBox, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
    }

    private fun ownQrSlotPx(): Int {
        val cardWidth = (resources.displayMetrics.widthPixels - look.px(20f + 20f + 16f + 16f)).coerceAtLeast(1)
        val target = look.px(ownQrTargetDp(
            resources.configuration.screenHeightDp.toFloat(),
            resources.configuration.fontScale,
        ))
        return minOf(target, cardWidth)
    }

    private fun legacyQrSlotPx(): Int {
        val available = (resources.displayMetrics.widthPixels - look.px(40f)).coerceAtLeast(1)
        return minOf(look.px(LEGACY_QR_TARGET_DP), available)
    }

    // ---- State -------------------------------------------------------------

    private fun refresh() {
        if (fakeMode() || !active || reading) return
        reading = true
        val gen = generation
        val qrVisibleNow = active && qrVisible && qrFromCreate != null
        var internetResult: JSONObject? = null
        var pendingResult: JSONObject? = null
        var requestsResult: JSONObject? = null
        var pairResult: JSONObject? = null
        var pairNotRunning = false
        var pairError: String? = null
        NodeController.internetAsk("internet_status") { reply ->
            if (reply.optBoolean("ok")) internetResult = reply.optJSONObject("result")
            NodeController.internetAsk("internet_pending_outgoing") { pending ->
                if (pending.optBoolean("ok")) pendingResult = pending.optJSONObject("result")
                NodeController.internetAsk("internet_requests") { req ->
                    if (req.optBoolean("ok")) requestsResult = req.optJSONObject("result")
                    NodeController.pairAsk("pair_status", JSONObject().put("qr_visible", qrVisibleNow)) { pair ->
                        if (pair.optBoolean("ok")) pairResult = pair.optJSONObject("result")
                        else {
                            pairError = pair.optString("error")
                            if (pairError == "not_running") pairNotRunning = true
                        }
                        ifOpen {
                            if (gen != generation) return@ifOpen
                            reading = false
                            applyResults(internetResult, pendingResult, requestsResult, pairResult, pairNotRunning, pairError)
                        }
                    }
                }
            }
        }
    }

    private fun applyResults(
        internetResult: JSONObject?,
        pendingResult: JSONObject?,
        requestsResult: JSONObject?,
        pairResult: JSONObject?,
        pairNotRunning: Boolean,
        pairError: String?,
    ) {
        internetResult?.let { internet = InternetModel(it) }
        pendingResult?.let { pendingOutgoing = PendingOutgoing.parse(it) }
        requestsResult?.let { json ->
            requests = json.rows("requests").map { row ->
                val inviteId = row.optString("invite")
                IncomingRequestSummary(InviteNames.read(this, inviteId), row.optLong("expires"))
            }
        }
        if (pairResult != null) {
            val status = PairStatus.parse(pairResult)
            pairStatus = status
            if (status.refresh) {
                if (!refreshHandled) {
                    // Never keep showing the old code when the node asks for a fresh one.
                    refreshHandled = true
                    qrRequestedForForeground = false
                    qrFromCreate = null
                    if (!qrCreating) requestQrIfNeeded(force = true)
                } else if (!qrCreating) requestQrIfNeeded(force = false)
            } else refreshHandled = false
        } else if (pairNotRunning) {
            pairStatus = null
            qrFromCreate = null
            qrError = null
            qrCreating = false
            loadingQr = false
            qrVisible = false
            qrRequestedForForeground = false
        }
        if (NodeController.running && !qrRequestedForForeground) requestQrIfNeeded(force = false)
        renderCurrent()
    }

    private fun renderCurrent() {
        val now = SystemClock.elapsedRealtime()
        val internetModel = internet
        val invites = internetModel?.data?.rows("invites").orEmpty()
        val sharedInvites = invites.filter {
            val row = InternetInviteSummary.parse(it)
            row.id.isNotEmpty() && !row.onScreen
        }
        activeInviteRows = sharedInvites
        activeInviteSummaries = InternetInviteSummary.sharedInvites(internetModel?.data)
            .map { ActiveInviteSummary(it.id, it.expires) }
        val fake = fakeMode()
        val baseStatus = pairStatus
        val legacyMarks = if (fake) emptyMap() else NodeController.legacyOneSidedMarks
        val mergedOneSided = OneSidedMarks.merge(legacyMarks, baseStatus?.oneSided.orEmpty(), ContactNames.read(this))
        val recentCompleted = if (fake) emptyList() else NodeController.recentCompleted
        val mergedCompleted = CompletedPairs.merge(baseStatus, recentCompleted, hiddenCompleted)
        val statusForScreen = when {
            baseStatus == null -> if (mergedOneSided.isEmpty() && mergedCompleted.isEmpty()) null
                else PairStatus.EMPTY.copy(oneSided = mergedOneSided, completed = mergedCompleted)
            mergedOneSided == baseStatus.oneSided && mergedCompleted == baseStatus.completed -> baseStatus
            else -> baseStatus.copy(oneSided = mergedOneSided, completed = mergedCompleted)
        }
        val input = AddPersonInput(
            networkRunning = fake || NodeController.running,
            networkStarting = !NodeController.running && pathweftStarting(),
            internet = internetModel,
            internetLabel = internetModel?.let { internetLabel(it) }.orEmpty(),
            ownName = ContactNames.own(this),
            qr = qrFromCreate,
            status = statusForScreen,
            pendingOutgoing = pendingOutgoing,
            requests = requests,
            activeInvites = activeInviteSummaries,
            nowSec = System.currentTimeMillis() / 1000,
            elapsedSinceScanMs = scanStartedAt?.let { SystemClock.elapsedRealtime() - it },
            scannedCanFallback = scannedCanFallback,
            collisionWarning = now < collisionUntil,
            rotatedNotice = now < rotatedUntil && now >= collisionUntil,
            notice = actionNotice,
            loadingQr = loadingQr || (!fake && NodeController.running && qrFromCreate == null && qrCreating),
            qrError = qrError,
        )
        val screen = PairScreenModel.build(input, texts)
        if (screen != shown) {
            shown = screen
            render(screen)
        }
        syncIncomingSheet()
    }

    // ---- Incoming 6-digit sheet (Phone B) ----------------------------------

    private fun syncIncomingSheet() {
        val incoming = pairStatus?.incoming
        if (incoming == null) {
            if (incomingDialog != null) dismissIncomingSheet()
            sheetHiddenForSession = null
            sheetModel = null
            sheetSessionId = null
            return
        }
        if (incoming.sessionId == sheetHiddenForSession) {
            if (incomingDialog != null) dismissIncomingSheet()
            return
        }
        if (incomingDialog != null && sheetSessionId == incoming.sessionId) {
            val model = sheetModel
            if (model != null && !model.submitting && model.wrongAttempts != incoming.wrongAttempts) {
                model.syncWrongAttempts(incoming.wrongAttempts)
                updateSheetUi()
            }
            return
        }
        if (incomingDialog != null) dismissIncomingSheet()
        showIncomingSheet(incoming)
    }

    /** Back only hid the sheet; the card's Open shows it again while the session lives. */
    private fun openIncomingSheet(sessionId: String) {
        val incoming = pairStatus?.incoming ?: return
        if (incoming.sessionId != sessionId) return
        sheetHiddenForSession = null
        if (incomingDialog == null) showIncomingSheet(incoming)
    }

    private fun showIncomingSheet(incoming: PairIncoming) {
        val savedKeys = savedContactKeysOf(this)
        // A saved contact's repair/re-scan has no internet switch: leave internet settings unchanged.
        val alreadySaved = incoming.publicKey.isNotEmpty() && savedKeys.contains(incoming.publicKey)
        val model = IncomingSheetModel(incoming.sessionId, incoming.inviteId, incoming.name, incoming.code,
            incoming.wrongAttempts, incoming.expiresInMs, alsoInternetShown = !alreadySaved)
        val names = ContactNames.read(this)
        val claimed = incoming.name
        val savedName = names[incoming.publicKey]
        val conflictKey = if (savedName == null) inviteNameConflict(savedKeys, names, incoming.publicKey, claimed) else null
        val ownClash = savedName == null && conflictKey == null && inviteOwnNameClash(claimed, ContactNames.own(this))
        val initialName = savedName ?: if (conflictKey == null && !ownClash) claimed.orEmpty() else ""
        model.typedName = initialName
        sheetModel = model
        sheetSessionId = incoming.sessionId
        sheetClaimedName = claimed
        sheetSavedName = savedName
        sheetNameBlocked = conflictKey != null || ownClash
        declinedIncoming = false

        val column = LinearLayout(this).apply {
            id = R.id.pair_sheet
            orientation = LinearLayout.VERTICAL
        }
        val title = if (claimed != null) getString(R.string.pair_sheet_title, FeedText.bidiWrap(claimed))
            else getString(R.string.pair_sheet_title_unnamed)
        column.addView(look.label(20f, look.ink, look.semibold).apply {
            id = R.id.pair_sheet_title
            text = title
            look.heading(this)
        })
        column.addView(look.internetRunning(look.soft).apply {
            text = getString(R.string.pair_sheet_text)
            setPadding(0, look.px(6f), 0, look.px(10f))
        })
        val digits = PairDigitsInput(this, look, getString(R.string.pair_sheet_digits_label))
        sheetDigits = digits
        digits.onChanged = { value ->
            sheetModel?.digits?.set(value)
            updateSheetUi()
        }
        digits.onDone = { if (sheetModel?.canConfirm == true) confirmIncoming() }
        column.addView(digits, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        val match = look.label(14f, look.live, look.semibold).apply {
            id = R.id.pair_sheet_digits_match
            text = getString(R.string.pair_sheet_digits_match)
            gravity = Gravity.CENTER_HORIZONTAL
            setPadding(0, look.px(8f), 0, 0)
            visibility = View.GONE
            accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
        }
        sheetMatch = match
        column.addView(match, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        val error = look.internetRunning(look.wait, font = look.semibold).apply {
            id = R.id.pair_sheet_error
            visibility = View.GONE
            setPadding(0, look.px(8f), 0, 0)
            accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
        }
        sheetError = error
        column.addView(error, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))

        val codeToggle = look.internetTextButton(this, getString(R.string.pair_sheet_code_show), look.live) {}.apply {
            id = R.id.pair_sheet_code_toggle
        }
        val codeBox = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            visibility = View.GONE
            setPadding(0, look.px(4f), 0, 0)
        }
        codeBox.addView(safetyCodeView(this, look, safetyCodeGroups(incoming.code), R.id.pair_sheet_code),
            LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        codeToggle.setOnClickListener {
            val open = codeBox.visibility != View.VISIBLE
            codeBox.visibility = if (open) View.VISIBLE else View.GONE
            codeToggle.text = getString(if (open) R.string.pair_sheet_code_hide else R.string.pair_sheet_code_show)
        }
        column.addView(codeToggle, LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT))
        column.addView(codeBox)

        val key = incoming.publicKey
        column.addView(look.internetRunning(look.ink).apply {
            text = getString(R.string.pair_sheet_name)
            look.heading(this)
            setPadding(0, look.px(10f), 0, look.px(4f))
        })
        val field = EditText(this).apply {
            id = R.id.pair_sheet_name
            setHint(R.string.contact_name_hint)
            filters = arrayOf(InputFilter.LengthFilter(Contacts.MAX_NAME))
            protectInput()
            minimumHeight = look.px(52f)
            setText(initialName)
        }
        sheetNameField = field
        column.addView(field, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        val conflictLine = look.internetRunning(look.wait).apply {
            visibility = View.GONE
            setPadding(0, look.px(8f), 0, 0)
            accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
            if (conflictKey != null) {
                text = getString(R.string.invite_name_conflict, FeedText.bidiWrap(names[conflictKey].orEmpty()),
                    SavedMessages.shortId(conflictKey))
                visibility = View.VISIBLE
            } else if (ownClash) {
                text = getString(R.string.invite_own_name_warning)
                visibility = View.VISIBLE
            }
        }
        sheetConflictLine = conflictLine
        column.addView(conflictLine)

        if (model.alsoInternetShown) {
            val alsoTitle = getString(R.string.pair_sheet_also_title)
            val alsoOn = getString(R.string.pair_sheet_also_text_on)
            val alsoOff = getString(R.string.pair_sheet_also_text_off)
            val alsoRow = look.internetDynamicSwitchRow(this).apply {
                id = R.id.pair_sheet_also
                bind(alsoTitle, alsoOn, model.alsoInternet)
                onToggle = { checked ->
                    sheetModel?.alsoInternet = checked
                    bind(alsoTitle, if (checked) alsoOn else alsoOff, checked)
                }
            }
            column.addView(alsoRow, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = look.px(8f) })
        }

        val decline = look.pairButton(this, getString(R.string.pair_sheet_decline), primary = false, plain = false) {
            declineIncoming()
        }.apply { id = R.id.pair_sheet_decline }
        val confirm = look.pairButton(this, getString(R.string.pair_sheet_confirm)) { confirmIncoming() }.apply {
            id = R.id.pair_sheet_confirm
            isEnabled = false
            filterTouchesWhenObscured = true
        }
        sheetConfirm = confirm
        column.addView(buttonRow(decline to 1f, confirm to 1.2f), LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))

        val dialog = pairSheetDialog(this, look, title, column)
        dialog.window?.setSoftInputMode(android.view.WindowManager.LayoutParams.SOFT_INPUT_STATE_VISIBLE or
            android.view.WindowManager.LayoutParams.SOFT_INPUT_ADJUST_RESIZE)
        dialog.setCanceledOnTouchOutside(false)
        dialog.setOnCancelListener {
            sheetHiddenForSession = incoming.sessionId
            clearSheetRefs()
            renderCurrent()
        }
        dialog.setOnDismissListener {
            if (incomingDialog === dialog) clearSheetRefs()
        }
        incomingDialog = dialog
        updateSheetUi()
        dialog.show()
        digits.focusInput()
    }

    private fun clearSheetRefs() {
        incomingDialog = null
        sheetModel = null
        sheetSessionId = null
        sheetDigits = null
        sheetConfirm = null
        sheetError = null
        sheetMatch = null
        sheetNameField = null
        sheetConflictLine = null
    }

    private fun dismissIncomingSheet() {
        val dialog = incomingDialog
        incomingDialog = null
        if (dialog != null) {
            dialog.setOnDismissListener(null)
            dialog.setOnCancelListener(null)
            dialog.dismiss()
        }
        clearSheetRefs()
    }

    private fun updateSheetUi() {
        val model = sheetModel ?: return
        sheetConfirm?.isEnabled = model.canConfirm
        sheetMatch?.visibility = if (model.digitsMatchByNative) View.VISIBLE else View.GONE
        val err = model.lastError
        if (model.digits.length == 0 && (sheetDigits?.digits()?.isNotEmpty() == true)) sheetDigits?.clear()
        val errorView = sheetError
        if (errorView != null) {
            if (err != null) {
                val text = pairErrorText(resources, err, model.wrongAttempts)
                if (errorView.text.toString() != text) errorView.text = text
                errorView.visibility = View.VISIBLE
            } else errorView.visibility = View.GONE
        }
    }

    private fun declineIncoming() {
        if (declinedIncoming) return
        val model = sheetModel ?: return
        declinedIncoming = true
        val session = model.sessionId
        if (fakeMode()) {
            pictureCancelCount++
            declinedIncoming = false
            if (pictureCancelError != null) {
                model.onError(pictureCancelError!!)
                updateSheetUi()
            } else {
                if (pairStatus?.incoming?.sessionId == session) pairStatus = pairStatus?.copy(incoming = null)
                sheetHiddenForSession = null
                dismissIncomingSheet()
                actionNotice = null
                renderCurrent()
            }
            return
        }
        NodeController.pairAsk("pair_cancel", JSONObject().put("session_id", session)) { reply ->
            ifOpen {
                declinedIncoming = false
                if (reply.optBoolean("ok")) {
                    if (pairStatus?.incoming?.sessionId == session) pairStatus = pairStatus?.copy(incoming = null)
                    sheetHiddenForSession = null
                    dismissIncomingSheet()
                    actionNotice = null
                    renderCurrent()
                    refresh()
                } else {
                    sheetModel?.onError(reply.optString("error"))
                    updateSheetUi()
                }
            }
        }
    }

    private fun confirmIncoming() {
        val model = sheetModel ?: return
        if (!model.canConfirm) return
        val incoming = pairStatus?.incoming
        val key = incoming?.publicKey.orEmpty()
        val field = sheetNameField
        val typed = Contacts.label(field?.text?.toString().orEmpty())
        val currentNames = ContactNames.read(applicationContext)
        if (typed != null) {
            val conflict = inviteNameConflict(savedContactKeysOf(applicationContext), currentNames, key, typed)
            if (conflict != null) {
                field?.error = getString(R.string.contact_name_taken, FeedText.bidiWrap(currentNames[conflict].orEmpty()))
                sheetConflictLine?.let {
                    it.text = getString(R.string.invite_name_conflict,
                        FeedText.bidiWrap(currentNames[conflict].orEmpty()), SavedMessages.shortId(conflict))
                    it.visibility = View.VISIBLE
                }
                return
            }
            if (inviteOwnNameClash(typed, ContactNames.own(applicationContext)) && typed != currentNames[key]) {
                field?.error = getString(R.string.invite_own_name_warning)
                sheetConflictLine?.let {
                    it.text = getString(R.string.invite_own_name_warning)
                    it.visibility = View.VISIBLE
                }
                return
            }
        }
        val session = model.sessionId
        model.submit()
        updateSheetUi()
        val payload = pairDecidePayload(
            session, model.digits.text, model.alsoInternetShown, model.alsoInternet, typed)
        val savingName = typed
        val fallbackKey = key
        fun markDecided(reply: JSONObject) {
            val contact = SafetyCodeMarks.approvedContact(reply)
            if (contact.isNotEmpty()) SafetyCodeMarks.markChecked(applicationContext, contact)
        }
        if (BuildConfig.DEBUG && (pictureDecideResult != null || pictureDecideError != null)) {
            pictureDecideCount++
            val reply = if (pictureDecideError != null) JSONObject().put("ok", false).put("error", pictureDecideError)
                else JSONObject().put("ok", true).put("result", pictureDecideResult)
            val run = { markDecided(reply); ifOpen { handleDecideReply(reply, session, savingName, fallbackKey) } }
            if (pictureDecideDelayMs > 0) column.postDelayed(run, pictureDecideDelayMs) else column.post(run)
            return
        }
        NodeController.pairAsk("pair_decide", payload) { reply ->
            markDecided(reply)
            ifOpen { handleDecideReply(reply, session, savingName, fallbackKey) }
        }
    }

    private fun handleDecideReply(reply: JSONObject, session: String, savingName: String?, fallbackKey: String) {
        val current = sheetModel
        if (current == null || current.sessionId != session) return
        if (reply.optBoolean("ok")) {
            val result = reply.optJSONObject("result") ?: JSONObject()
            val savedKey = result.optString("public_key").ifEmpty { fallbackKey }
            current.onApproved()
            updateSheetUi()
            if (pairStatus?.incoming?.sessionId == session) pairStatus = pairStatus?.copy(incoming = null)
            sheetHiddenForSession = null
            dismissIncomingSheet()
            if (fakeMode()) {
                renderCurrent()
                return
            }
            NodeController.savePairedContact(savedKey, savingName, explicitName = savingName != null) { ok ->
                ifOpen {
                    if (!ok) actionNotice = getString(R.string.pair_error_store_failed)
                    renderCurrent()
                    refresh()
                }
            }
        } else handleIncomingError(current, reply.optString("error"))
    }

    private fun handleIncomingError(model: IncomingSheetModel, code: String) {
        val base = code.removePrefix("internet:")
        when (base) {
            "wrong_digits" -> {
                model.onWrongDigits(model.wrongAttempts + 1)
                updateSheetUi()
                val session = model.sessionId
                if (fakeMode()) return
                NodeController.pairAsk("pair_status",
                    JSONObject().put("qr_visible", active && qrVisible && qrFromCreate != null)) { reply ->
                    ifOpen {
                        val live = sheetModel
                        if (live != null && live.sessionId == session && reply.optBoolean("ok")) {
                            val inc = PairStatus.parse(reply.getJSONObject("result")).incoming
                            if (inc != null && inc.sessionId == session) {
                                live.syncWrongAttempts(inc.wrongAttempts)
                                updateSheetUi()
                            }
                        }
                    }
                }
                refresh()
            }
            "session_closed" -> {
                model.onSessionClosed()
                if (pairStatus?.incoming?.sessionId == model.sessionId) pairStatus = pairStatus?.copy(incoming = null)
                sheetHiddenForSession = null
                actionNotice = pairErrorText(resources, "session_closed")
                dismissIncomingSheet()
                renderCurrent()
                refresh()
            }
            "expired", "no_session", "wrong_session" -> {
                model.onError(code)
                if (pairStatus?.incoming?.sessionId == model.sessionId) pairStatus = pairStatus?.copy(incoming = null)
                sheetHiddenForSession = null
                actionNotice = pairErrorText(resources, code)
                dismissIncomingSheet()
                renderCurrent()
                refresh()
            }
            else -> {
                model.onError(code)
                updateSheetUi()
            }
        }
    }

    private fun render(screen: PairScreen) {
        offCard.visibility = if (screen.networkOff || screen.networkStarting) View.VISIBLE else View.GONE
        offTitle.text = screen.networkOffTitle
        offText.text = if (screen.networkStarting) screen.startingLabel else screen.networkOffText
        turnOnButton.visibility = if (screen.networkOff && !screen.networkStarting) View.VISIBLE else View.GONE
        contentBox.visibility = if (screen.networkOff || screen.networkStarting) View.GONE else View.VISIBLE

        noticeView.visibility = if (screen.notice != null) View.VISIBLE else View.GONE
        if (screen.notice != null && noticeView.text.toString() != screen.notice) noticeView.text = screen.notice

        renderCards(screen.cards)

        loadingView.visibility = if (screen.qrRows.isEmpty() && screen.loadingQr) View.VISIBLE else View.GONE
        if (loadingView.visibility == View.VISIBLE) loadingView.text = screen.loadingLabel
        val rows = screen.qrRows
        val radius = qrCornerRadiusPx(rows.size, qrSlotPx, look.px(12f))
        val bitmap = if (rows.isNotEmpty()) pairQrBitmap(rows, qrSlotPx, radius) else null
        if (bitmap != null) {
            qrImage.setImageBitmap(bitmap)
            qrImage.visibility = View.VISIBLE
            qrImage.contentDescription = screen.qrDescription
            qrVisible = true
        } else {
            qrImage.setImageDrawable(null)
            qrImage.visibility = View.GONE
            qrVisible = false
        }
        qrSlot.visibility = if (screen.qrRows.isEmpty() && !screen.loadingQr) View.GONE else View.VISIBLE
        nameView.text = screen.ownName.orEmpty()
        nameView.visibility = if (screen.ownName.isNullOrEmpty()) View.GONE else View.VISIBLE
        changeButton.text = screen.changeNameLabel
        badgeView.text = screen.badge
        val nearby = screen.qrKind == "offline_only" || (screen.qrKind == null && !screen.shareEnabled)
        badgeView.setTextColor(if (nearby) look.wait else look.live)
        badgeView.background = look.internetRounded(if (nearby) look.waitTint else look.tint, 14f)
        badgeView.visibility = if (screen.qrRows.isEmpty() && screen.loadingQr) View.GONE else View.VISIBLE

        scanButton.text = screen.scanLabel
        shareButton.text = screen.shareLabel
        shareButton.isEnabled = screen.shareEnabled
        shareButton.contentDescription = if (screen.shareEnabled) screen.shareLabel else screen.shareLabel + ". " + screen.shareHint
        shareHint.text = screen.shareHint
        shareHint.setTextColor(if (screen.shareEnabled) look.soft else look.wait)
        pasteButton.text = screen.pasteLabel
        legacyLink.text = screen.legacyLinkLabel
        screen.activeInvites?.let { row ->
            activeLinksRow.visibility = View.VISIBLE
            activeLinksTitle.text = row.title
            activeLinksDetail.text = row.detail
            activeLinksRow.contentDescription = row.title + ", " + row.detail
        } ?: run { activeLinksRow.visibility = View.GONE }
    }

    // ---- Cards -------------------------------------------------------------

    private fun cardTitle(value: String): TextView = look.internetTitle().apply {
        text = value
        look.heading(this)
    }

    private fun cardText(value: String): TextView = look.internetRunning(look.soft).apply {
        text = value
        setPadding(0, look.px(4f), 0, 0)
    }

    private fun buttonRow(vararg buttons: Pair<TextView, Float>): LinearLayout =
        LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(0, look.px(10f), 0, 0)
            buttons.forEachIndexed { index, (button, weight) ->
                addView(button, LinearLayout.LayoutParams(0, WRAP_CONTENT, weight).apply {
                    if (index > 0) marginStart = look.px(10f)
                })
            }
        }

    private inner class CardHolder(val kind: String, val view: View, val bind: (PairCard) -> Unit)

    private fun renderCards(cards: List<PairCard>) {
        val wanted = cards.map { it.key }.toSet()
        for (key in cardHolders.keys.toList()) if (key !in wanted) cardHolders.remove(key)
        val desired = ArrayList<View>()
        for (card in cards) {
            var holder = cardHolders[card.key]
            if (holder == null || holder.kind != card.javaClass.name) {
                holder = createCardHolder(card)
                holder.view.layoutParams = LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply {
                    setMargins(look.px(20f), look.px(6f), look.px(20f), look.px(6f))
                }
                cardHolders[card.key] = holder
            }
            holder.bind(card)
            desired += holder.view
        }
        for (index in cardsBox.childCount - 1 downTo 0) {
            val child = cardsBox.getChildAt(index)
            if (child !in desired) cardsBox.removeViewAt(index)
        }
        desired.forEachIndexed { index, view ->
            if (view.parent === cardsBox) {
                val at = cardsBox.indexOfChild(view)
                if (at != index) { cardsBox.removeView(view); cardsBox.addView(view, index) }
            } else {
                cardsBox.addView(view, index, view.layoutParams ?: LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
            }
        }
        cardsBox.visibility = if (cards.isEmpty()) View.GONE else View.VISIBLE
    }

    private fun createCardHolder(first: PairCard): CardHolder = when (first) {
        is PairCard.NoCode -> {
            val view = look.pairCard(this, look.waitTint, R.id.pair_card_no_code)
            val title = cardTitle(first.title)
            val detail = cardText(first.detail)
            val make = look.pairButton(this, first.actionLabel) {
                actionNotice = null
                requestQrIfNeeded(force = true)
            }.apply { id = R.id.pair_make_new_code }
            view.addView(title)
            view.addView(detail)
            view.addView(make, LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { topMargin = look.px(10f) })
            bindRemember(view, first) { card ->
                if (card !is PairCard.NoCode) return@bindRemember
                title.text = card.title
                detail.text = card.detail
                make.text = card.actionLabel
            }
        }
        is PairCard.IncomingRequests -> {
            val view = look.pairCard(this, look.waitTint, R.id.pair_card_requests)
            val title = cardTitle(first.title)
            val detail = cardText(first.detail)
            val review = look.pairButton(this, first.actionLabel, attention = true) {
                actionNotice = null
                startActivity(Intent(this, InternetRequestsActivity::class.java))
            }.apply { id = R.id.pair_requests_review }
            view.addView(title)
            view.addView(detail)
            view.addView(review, LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { topMargin = look.px(10f) })
            CardHolder(first.javaClass.name, view, bind@{ card ->
                if (card !is PairCard.IncomingRequests) return@bind
                title.text = card.title
                detail.text = card.detail
                review.text = card.actionLabel
            })
        }
        is PairCard.IncomingSession -> {
            val view = look.pairCard(this, look.waitTint, R.id.pair_card_incoming)
            val title = cardTitle(first.title)
            val detail = cardText(first.detail)
            val open = look.pairButton(this, first.actionLabel) {
                val card = currentCard(view) as? PairCard.IncomingSession ?: return@pairButton
                openIncomingSheet(card.sessionId)
            }.apply { id = R.id.pair_incoming_open }
            view.addView(title)
            view.addView(detail)
            view.addView(open, LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { topMargin = look.px(10f) })
            bindRemember(view, first) { card ->
                if (card !is PairCard.IncomingSession) return@bindRemember
                title.text = card.title
                detail.text = card.detail
                open.text = card.actionLabel
            }
        }
        is PairCard.Checking -> {
            val view = look.pairCard(this, look.bar, R.id.pair_card_checking)
            val title = cardTitle(first.title)
            val detail = cardText(first.detail)
            val fallback = look.pairButton(this, first.fallbackLabel ?: "", primary = false) {
                val card = currentCard(view) as? PairCard.Checking ?: return@pairButton
                reachOverInternet(card)
            }.apply { id = R.id.pair_fallback; visibility = View.GONE }
            val scanAgain = look.pairButton(this, first.scanAgainLabel ?: "", primary = false) {
                actionNotice = null
                scan()
            }.apply { id = R.id.pair_scan_again; visibility = View.GONE }
            val cancel = look.internetTextButton(this, first.cancelLabel, look.wait) {
                val card = currentCard(view) as? PairCard.Checking ?: return@internetTextButton
                cancelOutgoing(card.inviteId, null)
            }.apply { id = R.id.pair_cancel_outgoing }
            val buttons = LinearLayout(this).apply {
                orientation = LinearLayout.HORIZONTAL
                gravity = Gravity.CENTER_VERTICAL
                setPadding(0, look.px(10f), 0, 0)
                addView(scanAgain, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f).apply { marginEnd = look.px(8f) })
                addView(cancel, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f))
            }
            view.addView(title)
            view.addView(detail)
            view.addView(fallback, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = look.px(10f) })
            view.addView(buttons, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
            bindRemember(view, first) { card ->
                if (card !is PairCard.Checking) return@bindRemember
                title.text = card.title
                detail.text = card.detail
                if (card.fallbackLabel != null) {
                    fallback.text = card.fallbackLabel
                    fallback.visibility = View.VISIBLE
                } else fallback.visibility = View.GONE
                if (card.expired && card.scanAgainLabel != null) {
                    scanAgain.text = card.scanAgainLabel
                    scanAgain.visibility = View.VISIBLE
                } else scanAgain.visibility = View.GONE
                cancel.text = card.cancelLabel
            }
        }
        is PairCard.Challenged -> {
            val view = look.pairCard(this, look.bar, R.id.pair_card_challenged)
            val title = cardTitle(first.title)
            val detail = cardText(first.detail)
            val match = look.label(28f, look.live, look.bold).apply {
                id = R.id.pair_match_code
                letterSpacing = 0.08f
                gravity = Gravity.CENTER
                setPadding(look.px(16f), look.px(10f), look.px(16f), look.px(10f))
                background = look.internetRounded(look.tint, 14f)
                setTextIsSelectable(false)
                isLongClickable = false
                setOnLongClickListener { true }
                importantForAutofill = View.IMPORTANT_FOR_AUTOFILL_NO
                visibility = View.GONE
            }
            val codeBox = LinearLayout(this).apply {
                orientation = LinearLayout.VERTICAL
                visibility = View.GONE
                setPadding(0, look.px(8f), 0, 0)
            }
            val grid = safetyCodeView(this, look, first.codeGroups, R.id.pair_code)
            codeBox.addView(grid, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
            val toggle = look.internetTextButton(this, first.showCodeLabel, look.live) {}.apply { id = R.id.pair_code_toggle }
            var codeOpen = false
            val applyOpen = {
                codeBox.visibility = if (codeOpen) View.VISIBLE else View.GONE
                toggle.text = getString(if (codeOpen) R.string.pair_hide_code else R.string.pair_show_code)
            }
            toggle.setOnClickListener { codeOpen = !codeOpen; applyOpen() }
            val cancel = look.internetTextButton(this, first.cancelLabel, look.wait) {
                val card = currentCard(view) as? PairCard.Challenged ?: return@internetTextButton
                cancelOutgoing(card.inviteId, card.sessionId)
            }.apply { id = R.id.pair_cancel_outgoing }
            view.addView(title)
            view.addView(detail)
            view.addView(match, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = look.px(10f) })
            view.addView(codeBox)
            view.addView(toggle, LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { topMargin = look.px(4f) })
            view.addView(buttonRow(cancel to 1f))
            bindRemember(view, first) { card ->
                if (card !is PairCard.Challenged) return@bindRemember
                title.text = card.title
                detail.text = card.detail
                if (card.matchCode != null) {
                    match.text = card.matchCode
                    match.visibility = View.VISIBLE
                } else match.visibility = View.GONE
                grid.show(card.codeGroups)
                grid.contentDescription = safetyCodeSpoken(this, card.codeGroups)
                toggle.text = getString(if (codeOpen) R.string.pair_hide_code else R.string.pair_show_code)
                cancel.text = card.cancelLabel
            }
        }
        is PairCard.Completed -> {
            val view = look.pairCard(this, look.tint, R.id.pair_card_completed)
            val title = cardTitle(first.title)
            val detail = cardText(first.text)
            val chipRow = LinearLayout(this).apply {
                orientation = LinearLayout.HORIZONTAL
                setPadding(0, look.px(10f), 0, 0)
            }
            val message = look.pairButton(this, first.messageLabel) {
                val card = currentCard(view) as? PairCard.Completed ?: return@pairButton
                actionNotice = null
                startActivity(Intent(this, GroupChatActivity::class.java)
                    .putExtra(GroupChatActivity.EXTRA_CONTACT, card.contact)
                    .putExtra("name", card.name))
            }.apply { id = R.id.pair_message }
            val done = look.pairButton(this, first.doneLabel, primary = false) {
                val card = currentCard(view) as? PairCard.Completed ?: return@pairButton
                doneCompleted(card)
            }.apply { id = R.id.pair_done }
            view.addView(title)
            view.addView(detail)
            view.addView(chipRow, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
            view.addView(buttonRow(message to 1.4f, done to 1f))
            var lastChips: List<String>? = null
            bindRemember(view, first) { card ->
                if (card !is PairCard.Completed) return@bindRemember
                title.text = card.title
                detail.text = card.text
                if (card.chips != lastChips) {
                    lastChips = card.chips
                    chipRow.removeAllViews()
                    card.chips.forEachIndexed { index, chip ->
                        chipRow.addView(look.pairPill(this, chip, look.ground, look.live).apply {
                            gravity = Gravity.CENTER
                            setPadding(look.px(10f), look.px(6f), look.px(10f), look.px(6f))
                        }, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f).apply {
                            if (index > 0) marginStart = look.px(8f)
                        })
                    }
                }
                message.text = card.messageLabel
                done.text = card.doneLabel
            }
        }
        is PairCard.Finishing -> {
            val view = look.pairCard(this, look.waitTint, R.id.pair_card_finishing)
            val badge = look.pairPill(this, first.badge, look.ground, look.wait)
            val title = cardTitle(first.title).apply { setPadding(0, look.px(8f), 0, 0) }
            val detail = cardText(first.detail)
            view.addView(badge)
            view.addView(title)
            view.addView(detail)
            bindRemember(view, first) { card ->
                if (card !is PairCard.Finishing) return@bindRemember
                badge.text = card.badge
                title.text = card.title
                detail.text = card.detail
            }
        }
        is PairCard.OneSided -> {
            val view = look.pairCard(this, look.waitTint, R.id.pair_card_one_sided)
            val badge = look.pairPill(this, first.badge, look.ground, look.wait)
            val detail = cardText(first.detail).apply { setPadding(0, look.px(8f), 0, 0) }
            val show = look.pairButton(this, first.actionLabel, primary = false) {
                actionNotice = null
                showLegacyCard()
            }.apply { id = R.id.pair_show_my_card }
            view.addView(badge)
            view.addView(detail)
            view.addView(show, LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { topMargin = look.px(10f) })
            bindRemember(view, first) { card ->
                if (card !is PairCard.OneSided) return@bindRemember
                badge.text = card.badge
                detail.text = card.detail
                show.text = card.actionLabel
            }
        }
        is PairCard.Pending -> {
            val view = look.pairCard(this, look.bar, R.id.pair_card_pending)
            val title = cardTitle(first.title)
            val detail = cardText(first.detail)
            val codeBox = LinearLayout(this).apply {
                orientation = LinearLayout.VERTICAL
                visibility = View.GONE
                setPadding(0, look.px(8f), 0, 0)
            }
            val grid = safetyCodeView(this, look, first.codeGroups, R.id.pair_code)
            codeBox.addView(grid, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
            val codeButton = look.pairButton(this, first.codeLabel, primary = false) {}.apply { id = R.id.pair_pending_code }
            var pendingOpen = false
            val applyOpen = {
                codeBox.visibility = if (pendingOpen) View.VISIBLE else View.GONE
                codeButton.text = getString(if (pendingOpen) R.string.pair_hide_code else R.string.pair_pending_action_code)
            }
            codeButton.setOnClickListener { pendingOpen = !pendingOpen; applyOpen() }
            val cancel = look.internetTextButton(this, first.cancelLabel, look.wait) {
                val card = currentCard(view) as? PairCard.Pending ?: return@internetTextButton
                cancelPending(card.publicKey)
            }.apply { id = R.id.pair_pending_cancel }
            view.addView(title)
            view.addView(detail)
            view.addView(codeBox)
            view.addView(buttonRow(codeButton to 1.2f, cancel to 1f))
            bindRemember(view, first) { card ->
                if (card !is PairCard.Pending) return@bindRemember
                title.text = card.title
                detail.text = card.detail
                grid.show(card.codeGroups)
                grid.contentDescription = safetyCodeSpoken(this, card.codeGroups)
                codeButton.text = getString(if (pendingOpen) R.string.pair_hide_code else R.string.pair_pending_action_code)
                cancel.text = card.cancelLabel
            }
        }
        is PairCard.Ready -> {
            val view = look.pairCard(this, look.waitTint, R.id.pair_card_ready)
            val title = cardTitle(first.title)
            val detail = cardText(first.detail)
            val finish = look.pairButton(this, first.finishLabel) {
                actionNotice = null
                startActivity(Intent(this, FinishConnectingActivity::class.java))
            }.apply { id = R.id.pair_ready_open }
            view.addView(title)
            view.addView(detail)
            view.addView(finish, LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { topMargin = look.px(10f) })
            bindRemember(view, first) { card ->
                if (card !is PairCard.Ready) return@bindRemember
                title.text = card.title
                detail.text = card.detail
                finish.text = card.finishLabel
            }
        }
        is PairCard.FinishingInternet -> {
            val view = look.pairCard(this, look.waitTint, R.id.pair_card_finishing_internet)
            val badge = look.pairPill(this, first.badge, look.ground, look.wait)
            val title = cardTitle(first.title).apply { setPadding(0, look.px(8f), 0, 0) }
            val detail = cardText(first.detail)
            view.addView(badge)
            view.addView(title)
            view.addView(detail)
            bindRemember(view, first) { card ->
                if (card !is PairCard.FinishingInternet) return@bindRemember
                badge.text = card.badge
                title.text = card.title
                detail.text = card.detail
            }
        }
    }

    /** Keeps the last bound card on a view so its buttons act on the current state without rebuilding. */
    private fun bindRemember(view: View, first: PairCard, block: (PairCard) -> Unit): CardHolder {
        val bind: (PairCard) -> Unit = { card ->
            view.tag = card
            block(card)
        }
        return CardHolder(first.javaClass.name, view, bind)
    }

    private fun currentCard(view: View): PairCard? = view.tag as? PairCard

    // ---- Own code ----------------------------------------------------------

    private fun fakeMode(): Boolean = BuildConfig.DEBUG && (
        pictureStatus != null || pictureQr != null || pictureInternet != null ||
            picturePendingOutgoing != null || pictureRequests != null ||
            pictureScanResult != null || pictureScanError != null ||
            pictureLegacyInfo != null || pictureLegacyCard != null || pictureShareResult != null)

    private fun applyFake() {
        if (!fakeMode()) return
        pictureInternet?.let { internet = InternetModel(it) }
        pictureStatus?.let { pairStatus = PairStatus.parse(it) }
        picturePendingOutgoing?.let { pendingOutgoing = PendingOutgoing.parse(it) }
        pictureRequests?.let { json ->
            requests = json.rows("requests").map { row ->
                val inviteId = row.optString("invite")
                IncomingRequestSummary(InviteNames.read(this, inviteId), row.optLong("expires"))
            }
        }
        pictureQr?.let { qrFromCreate = parseQr(it) }
    }

    private fun requestQrIfNeeded(force: Boolean) {
        if (fakeMode()) return
        if (!active || !NodeController.running || qrCreating || qrRequestedForForeground) return
        if (namePromptShowing) return
        // No card name yet: ask once before the first code, as the older card flow did.
        if (ContactNames.own(this) == null && !namePromptHandled) {
            namePromptHandled = true
            namePromptShowing = true
            dialogs.askOwnName(
                done = {
                    namePromptShowing = false
                    if (active) requestQrIfNeeded(force = true)
                },
                cancelled = {
                    namePromptShowing = false
                    NodeController.pairSetOwnName("") { if (active) requestQrIfNeeded(force = true) }
                },
            )
            return
        }
        // After a failure show the plain sentence until the person asks again; never spin forever.
        if (!force && qrError != null) return
        val now = SystemClock.elapsedRealtime()
        if (!force && lastQrAttemptAt != 0L && now - lastQrAttemptAt < 5_000L) return
        if (force) qrError = null
        qrCreating = true
        lastQrAttemptAt = now
        loadingQr = qrFromCreate == null
        renderCurrent()
        val gen = generation
        NodeController.pairAsk("pair_qr_create", JSONObject()) { reply ->
            ifOpen {
                if (gen != generation) return@ifOpen
                qrCreating = false
                loadingQr = false
                if (reply.optBoolean("ok")) {
                    qrFromCreate = parseQr(reply.getJSONObject("result"))
                    qrError = null
                    qrRequestedForForeground = true
                    actionNotice = null
                } else {
                    val code = reply.optString("error")
                    if (code != "not_running") {
                        qrError = pairErrorText(resources, code)
                        actionNotice = null
                    }
                }
                renderCurrent()
                refresh()
            }
        }
    }

    private fun startIfStopped(): Boolean {
        if (NodeController.running || !Terms.agreed(this)) return false
        if (pathweftStarting()) return true
        startAskedAt = SystemClock.elapsedRealtime()
        start.startNetwork(bluetooth = true)
        return true
    }

    private fun startPending() =
        start.notice == null && startAskedAt != 0L && SystemClock.elapsedRealtime() - startAskedAt < 60_000

    private fun pathweftStarting() = !NodeController.running &&
        (PathweftService.active || start.starting() || startPending())

    // ---- Actions -----------------------------------------------------------

    private fun scan() {
        if (!active) return
        cards.scan(ScannerActivity.KIND_PERSON)
    }

    private fun pasteCode() {
        val clip = getSystemService(ClipboardManager::class.java).primaryClip
        val text = clip?.takeIf { it.itemCount > 0 }?.getItemAt(0)?.coerceToText(this)?.toString()?.trim().orEmpty()
        if (usableClipboard(text)) handleInput(text, PairScanSource.PASTE) else showPasteSheet()
    }

    private fun usableClipboard(text: String): Boolean {
        if (text.isEmpty()) return false
        if (InviteLink.inMessage(text) != null || inviteToken(text) != null || InviteLink.looksLike(text)) return true
        return text.split(' ', '\n', '\r', '\t').any {
            val token = it.trim('"', '\'', '<', '>', '(', ')', '[', ']', '.', ',', ';', '!', '?', '“', '”')
            token.startsWith(QrFrameDecoder.CARD_PREFIX) || token.startsWith(QrFrameDecoder.CONTACT_INVITE_PREFIX)
        }
    }

    private fun handleInput(text: String, source: PairScanSource) {
        actionNotice = null
        val savedKeys = savedContactKeysOf(this).toSet()
        when (val route = routeEntry(text, source, alsoInternet = scanAlsoInternet(text, savedKeys))) {
            is EntryRoute.OpenInvite -> openInvite(route.link, fromClipboard = source == PairScanSource.PASTE)
            is EntryRoute.Refuse -> {
                actionNotice = getString(when (route.reason) {
                    RouteRefusal.EMPTY, RouteRefusal.BAD_LINK -> R.string.invite_link_bad
                    RouteRefusal.TOO_LARGE -> R.string.pair_error_too_large
                })
                renderCurrent()
            }
            is EntryRoute.Scan -> startPairScan(route.text, route.source, route.alsoInternet)
        }
    }

    private fun openInvite(link: InviteLink, fromClipboard: Boolean = false) {
        openInviteLink(link, fromClipboard = fromClipboard)
    }

    private fun openInvite(text: String, fromClipboard: Boolean = false) {
        val link = inviteLinkFromText(text)
        if (link == null) {
            actionNotice = getString(R.string.invite_link_bad)
            renderCurrent()
        } else openInviteLink(link, fromClipboard = fromClipboard)
    }

    private fun startPairScan(text: String, source: PairScanSource, alsoInternet: Boolean?) {
        if (scanning) return
        scanning = true
        actionNotice = null
        val payload = pairScanPayload(text, source, alsoInternet)
        if (BuildConfig.DEBUG && (pictureScanResult != null || pictureScanError != null)) {
            pictureScanCount++
            val reply = if (pictureScanError != null) JSONObject().put("ok", false).put("error", pictureScanError)
                else JSONObject().put("ok", true).put("result", pictureScanResult)
            column.post { ifOpen { handlePairScanReply(reply, text) } }
            return
        }
        NodeController.pairAsk("pair_scan", payload) { reply ->
            ifOpen { handlePairScanReply(reply, text) }
        }
    }

    private fun handlePairScanReply(reply: JSONObject, text: String) {
        scanning = false
        if (!reply.optBoolean("ok")) {
            val code = reply.optString("error")
            actionNotice = plainError(code)
            renderCurrent()
            return
        }
        when (val result = PairScanResult.parse(reply.getJSONObject("result"))) {
            is PairScanResult.Pairing -> {
                scannedText = text
                scannedPublicKey = result.publicKey
                scannedCanFallback = result.format == "internet_invite"
                scanStartedAt = SystemClock.elapsedRealtime()
                pairStatus = (pairStatus ?: PairStatus.EMPTY).copy(outgoing = result.outgoing)
                renderCurrent()
                refresh()
            }
            is PairScanResult.LegacyCard -> openLegacyCard(result)
            is PairScanResult.Invite -> openInvite(text)
            PairScanResult.Unknown -> {
                actionNotice = pairErrorText(resources, "failed")
                renderCurrent()
            }
        }
    }

    private fun cancelOutgoing(inviteId: String, sessionId: String?) {
        if (outgoingActing) return
        outgoingActing = true
        actionNotice = null
        val payload = if (!sessionId.isNullOrEmpty()) JSONObject().put("session_id", sessionId)
            else JSONObject().put("invite_id", inviteId)
        NodeController.pairAsk("pair_cancel", payload) { reply ->
            ifOpen {
                outgoingActing = false
                if (!reply.optBoolean("ok")) actionNotice = plainError(reply.optString("error"))
                else { scannedText = null; scannedPublicKey = null; scannedCanFallback = false; scanStartedAt = null }
                renderCurrent()
                refresh()
            }
        }
    }

    private fun reachOverInternet(card: PairCard.Checking) {
        if (fallbacking) return
        val text = scannedText
        if (text.isNullOrEmpty()) {
            actionNotice = getString(R.string.pair_fallback_need_scan)
            renderCurrent()
            return
        }
        // Parse before cancelling the local try; the invite screen keeps any claimed name.
        val link = inviteLinkFromText(text)
        if (link == null) {
            actionNotice = getString(R.string.invite_link_bad)
            renderCurrent()
            return
        }
        fallbacking = true
        actionNotice = null
        NodeController.pairAsk("pair_cancel", JSONObject().put("invite_id", card.inviteId)) { cancel ->
            ifOpen {
                fallbacking = false
                if (!cancel.optBoolean("ok")) {
                    actionNotice = plainError(cancel.optString("error"))
                    renderCurrent()
                    return@ifOpen
                }
                scannedText = null
                scannedPublicKey = null
                scannedCanFallback = false
                scanStartedAt = null
                renderCurrent()
                openInviteLink(link)
            }
        }
    }

    private fun cancelPending(publicKey: String) {
        if (pendingActing) return
        pendingActing = true
        actionNotice = null
        NodeController.internetAsk("internet_pending_cancel", JSONObject().put("public_key", publicKey)) { reply ->
            ifOpen {
                pendingActing = false
                if (!reply.optBoolean("ok")) actionNotice = plainError(reply.optString("error"))
                renderCurrent()
                refresh()
            }
        }
    }

    private fun doneCompleted(card: PairCard.Completed) {
        if (completingActing) return
        completingActing = true
        actionNotice = null
        hiddenCompleted.add(card.publicKey)
        if (!fakeMode()) NodeController.dismissRecentCompleted(card.publicKey)
        completingActing = false
        renderCurrent()
    }

    private fun shareLink() {
        if (shareCreating) return
        if (!fakeMode() && !NodeController.running) { actionNotice = getString(R.string.pair_network_off_text); renderCurrent(); return }
        shareCreating = true
        actionNotice = null
        if (BuildConfig.DEBUG && (pictureShareResult != null || pictureShareError != null)) {
            pictureShareCount++
            shareCreating = false
            if (pictureShareError != null) {
                actionNotice = plainError(pictureShareError!!)
                renderCurrent()
            } else showShareSheet(pictureShareResult!!)
            return
        }
        NodeController.pairAsk("pair_share_link_create", JSONObject()) { reply ->
            ifOpen {
                shareCreating = false
                if (!reply.optBoolean("ok")) {
                    actionNotice = plainError(reply.optString("error"))
                    renderCurrent()
                } else showShareSheet(reply.getJSONObject("result"))
            }
        }
    }

    private fun plainError(code: String): String {
        val base = code.removePrefix("internet:")
        return if (base.matches(Regex("[a-z0-9_]+"))) pairErrorText(resources, code) else code
    }

    // ---- Share sheet -------------------------------------------------------

    private fun showShareSheet(result: JSONObject) {
        if (!active) return
        val inviteId = result.optString("invite_id")
        val expires = result.optLong("expires")
        val raw = result.optString("text")
        val link = if (raw.startsWith(InviteLink.PREFIX)) raw
            else InviteLink.build(ContactNames.own(this), raw) ?: raw
        val column = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        column.addView(look.label(20f, look.ink, look.semibold).apply {
            text = getString(R.string.pair_share_title)
            look.heading(this)
        })
        column.addView(look.internetRunning(look.soft).apply {
            text = getString(R.string.pair_share_link_created)
            setPadding(0, look.px(6f), 0, look.px(10f))
        })
        column.addView(look.internetRunning(look.ink).apply { text = getString(R.string.pair_share_who) })
        val note = EditText(this).apply {
            id = R.id.pair_share_note
            setHint(R.string.pair_share_note_hint)
            filters = arrayOf(InputFilter.LengthFilter(Contacts.MAX_NAME))
            protectInput()
            minimumHeight = look.px(52f)
            setText(InviteNames.read(this@AddPersonActivity, inviteId).orEmpty())
            addTextChangedListener(object : android.text.TextWatcher {
                override fun beforeTextChanged(s: CharSequence?, start: Int, count: Int, after: Int) {}
                override fun onTextChanged(s: CharSequence?, start: Int, before: Int, count: Int) {}
                override fun afterTextChanged(s: android.text.Editable?) {
                    InviteNames.save(this@AddPersonActivity, inviteId, s?.toString())
                }
            })
        }
        column.addView(note, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply {
            topMargin = look.px(6f)
            bottomMargin = look.px(12f)
        })
        val dialog = pairSheetDialog(this, look, getString(R.string.pair_share_title), column)
        fun share() {
            val own = ContactNames.own(this)?.let { Contacts.label(it) }
            val message = if (own != null) getString(R.string.pair_share_message_named, own, link)
                else getString(R.string.pair_share_message, link)
            startActivity(Intent.createChooser(Intent(Intent.ACTION_SEND).setType("text/plain")
                .putExtra(Intent.EXTRA_TEXT, message), getString(R.string.pair_share_chooser)))
        }
        val shareButton = look.pairButton(this, getString(R.string.pair_share)) { share() }.apply { id = R.id.pair_share_send }
        val copyButton = look.pairButton(this, getString(R.string.pair_copy_link), primary = false) {
            val invite = JSONObject().put("id", inviteId).put("expires", expires).put("text", link)
            if (inviteId.isNotEmpty()) InviteClipboard.copy(this@AddPersonActivity, invite, link)
            else copySensitive(this@AddPersonActivity, getString(R.string.pair_copy_link), link)
            Toast.makeText(this@AddPersonActivity, R.string.pair_share_copied, Toast.LENGTH_SHORT).show()
        }.apply { id = R.id.pair_share_copy }
        column.addView(buttonRow(shareButton to 1f, copyButton to 1f))
        column.addView(look.internetTextButton(this, getString(R.string.pair_share_close), look.live) { dialog.dismiss() },
            LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        dialog.show()
    }

    // ---- Legacy card -------------------------------------------------------

    private fun showLegacyCard() {
        if (!active) return
        if (BuildConfig.DEBUG && pictureLegacyCard != null) {
            showLegacyCardSheet(pictureLegacyCard!!)
            return
        }
        dialogs.requestMyCard(done = { if (active) showLegacyCard() }) { card -> ifOpen { showLegacyCardSheet(card) } }
    }

    private fun showLegacyCardSheet(card: JSONObject) {
        val rows = card.optJSONArray("qr") ?: return
        val rowStrings = List(rows.length()) { rows.optString(it) }
        val cardText = card.optString("card")
        val column = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        column.addView(look.label(20f, look.ink, look.semibold).apply {
            text = getString(R.string.pair_legacy_title)
            look.heading(this)
        })
        column.addView(look.internetRunning(look.soft).apply {
            text = getString(R.string.pair_legacy_intro)
            setPadding(0, look.px(6f), 0, look.px(10f))
        })
        val target = legacyQrSlotPx()
        val radius = qrCornerRadiusPx(rowStrings.size, target, look.px(12f))
        val bitmap = pairQrBitmap(rowStrings, target, radius)
        val qr = qrView(this).apply {
            id = R.id.pair_legacy_card_qr
            contentDescription = getString(R.string.pair_legacy_title)
            if (bitmap != null) setImageBitmap(bitmap)
        }
        column.addView(qr, LinearLayout.LayoutParams(target, target).apply {
            gravity = Gravity.CENTER_HORIZONTAL
        })
        val dialog = pairSheetDialog(this, look, getString(R.string.pair_legacy_title), column)
        val copy = look.pairButton(this, getString(R.string.pair_legacy_copy)) {
            copySensitive(this@AddPersonActivity, getString(R.string.pair_legacy_copy), cardText)
            Toast.makeText(this@AddPersonActivity, R.string.pair_legacy_copied, Toast.LENGTH_SHORT).show()
        }.apply { id = R.id.pair_legacy_card_copy }
        val close = look.pairButton(this, getString(R.string.pair_legacy_close), primary = false) { dialog.dismiss() }.apply {
            id = R.id.pair_legacy_card_close
        }
        column.addView(buttonRow(copy to 1f, close to 1f))
        dialog.show()
    }

    private fun openLegacyCard(card: PairScanResult.LegacyCard) {
        if (BuildConfig.DEBUG && pictureLegacyInfo != null) {
            val info = LegacyCardInfo.parse(pictureLegacyInfo!!, card.name)
            val already = savedContactKeysOf(this).contains(card.publicKey)
            showLegacyAddSheet(info, already, internet?.enabled == true)
            return
        }
        NodeController.submit("verification_code", JSONObject().put("peer", card.publicKey)) { reply ->
            ifOpen {
                if (!reply.optBoolean("ok")) {
                    actionNotice = plainError(reply.optString("error"))
                    renderCurrent()
                    return@ifOpen
                }
                val info = LegacyCardInfo.parse(reply.getJSONObject("result"), card.name)
                val already = savedContactKeysOf(this).contains(card.publicKey)
                NodeController.internetAsk("internet_status") { status ->
                    ifOpen {
                        val enabled = if (status.optBoolean("ok")) InternetModel(status.getJSONObject("result")).enabled
                            else internet?.enabled == true
                        showLegacyAddSheet(info, already, enabled)
                    }
                }
            }
        }
    }

    private fun showLegacyAddSheet(info: LegacyCardInfo, already: Boolean, internetEnabled: Boolean) {
        val screenModel = LegacyCardModel.build(info, already, texts)
        val column = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        column.addView(look.label(20f, look.ink, look.semibold).apply {
            text = screenModel.title
            look.heading(this)
        })
        column.addView(look.pairPill(this, screenModel.badge, look.waitTint, look.wait).apply {
            layoutParams = LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { topMargin = look.px(8f) }
        })
        column.addView(look.internetRunning(look.ink).apply {
            text = screenModel.message
            setPadding(0, look.px(10f), 0, look.px(8f))
        })
        column.addView(look.label(15.5f, look.soft).apply {
            text = screenModel.safetyLabel
            look.heading(this)
        })
        column.addView(safetyCodeView(this, look, screenModel.codeGroups, R.id.pair_legacy_code),
            LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        column.addView(look.internetRunning(look.soft).apply {
            text = screenModel.safetyNote
            setPadding(0, 0, 0, look.px(10f))
        })
        val dialog = pairSheetDialog(this, look, screenModel.title, column)
        var field: EditText? = null
        var conflictLine: TextView? = null
        if (!already) {
            val key = info.publicKey
            val settingsKeys = savedContactKeysOf(this).toList()
            val names = ContactNames.read(this)
            val claimed = info.name
            val conflictKey = inviteNameConflict(settingsKeys, names, key, claimed)
            val ownClash = conflictKey == null && inviteOwnNameClash(claimed, ContactNames.own(this))
            val input = EditText(this).apply {
                id = R.id.pair_legacy_name
                setHint(R.string.contact_name_hint)
                filters = arrayOf(InputFilter.LengthFilter(Contacts.MAX_NAME))
                protectInput()
                minimumHeight = look.px(52f)
                setText(if (conflictKey == null && !ownClash) claimed.orEmpty() else "")
            }
            field = input
            column.addView(look.internetRunning(look.soft).apply { text = getString(R.string.contact_name_note) })
            column.addView(input, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
            val conflict = look.internetRunning(look.wait).apply {
                visibility = View.GONE
                setPadding(0, look.px(8f), 0, 0)
                accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
                if (conflictKey != null) {
                    text = getString(R.string.invite_name_conflict, FeedText.bidiWrap(names[conflictKey].orEmpty()),
                        SavedMessages.shortId(conflictKey))
                    visibility = View.VISIBLE
                } else if (ownClash) {
                    text = getString(R.string.invite_own_name_warning)
                    visibility = View.VISIBLE
                }
            }
            conflictLine = conflict
            column.addView(conflict)

            // The internet switch from 0.3.26, kept on the older-version card sheet.
            val state = AddInternetSwitch(internetEnabled)
            val switchRow = look.internetDynamicSwitchRow(this).apply { id = R.id.pair_legacy_also }
            fun bindSwitch() {
                switchRow.bind(getString(R.string.pair_sheet_also_title),
                    getString(if (state.textKind == AddInternetSwitch.TextKind.ON) R.string.pair_sheet_also_text_on
                        else R.string.pair_sheet_also_text_off), state.on)
            }
            switchRow.onToggle = { requested ->
                when (state.toggle(requested)) {
                    AddInternetSwitch.Toggle.APPLIED -> bindSwitch()
                    AddInternetSwitch.Toggle.NEEDS_TURN_ON -> turnOnInternet { state.turnedOn(); bindSwitch() }
                }
            }
            bindSwitch()
            column.addView(switchRow, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = look.px(8f) })

            val add = look.pairButton(this, screenModel.addLabel) {}.apply {
                id = R.id.pair_legacy_add
                filterTouchesWhenObscured = true
            }
            add.setOnClickListener {
                if (addingLegacy) return@setOnClickListener
                val label = Contacts.label(input.text.toString())
                val currentNames = ContactNames.read(applicationContext)
                val savedNow = savedContactKeysOf(applicationContext)
                val taken = label?.let { Contacts.similar(savedNow, currentNames, key, it) }
                if (taken != null) {
                    input.error = getString(R.string.contact_name_taken, FeedText.bidiWrap(currentNames[taken].orEmpty()))
                    return@setOnClickListener
                }
                if (inviteOwnNameClash(label, ContactNames.own(applicationContext))) {
                    input.error = getString(R.string.invite_own_name_warning)
                    return@setOnClickListener
                }
                val safeLabel = PairNames.safeNameToSave(label, key, savedNow, currentNames, ContactNames.own(applicationContext))
                addingLegacy = true
                add.isEnabled = false
                if (BuildConfig.DEBUG && (pictureAddContactOk != null || pictureAddContactError != null)) {
                    pictureAddContactCount++
                    val response = if (pictureAddContactError != null) JSONObject().put("ok", false).put("error", pictureAddContactError)
                        else JSONObject().put("ok", pictureAddContactOk == true)
                    column.post {
                        addingLegacy = false
                        add.isEnabled = true
                        if (response.optBoolean("ok")) {
                            if (safeLabel != null) ContactNames.save(applicationContext, key, safeLabel)
                            actionNotice = getString(R.string.pair_legacy_added)
                            dialog.dismiss()
                            renderCurrent()
                        } else {
                            val message = plainError(response.optString("error", "failed"))
                            input.error = message
                            actionNotice = message
                            renderCurrent()
                        }
                    }
                    return@setOnClickListener
                }
                val revoke = state.afterAdd() == AddInternetSwitch.AfterAdd.REVOKE_AFTER_ADD
                val setup = !revoke && state.on
                fun submitAdd() {
                    try {
                        NodeController.submit("add_contact", JSONObject().put("public_key", key)
                            .put("legacy_one_sided", true).put("contact", info.contact)) { response ->
                            runOnUiThread {
                                addingLegacy = false
                                add.isEnabled = true
                                if (response.optBoolean("ok")) {
                                    if (safeLabel != null) ContactNames.save(applicationContext, key, safeLabel)
                                    if (setup) {
                                        clearPendingInternetRevoke(this@AddPersonActivity, key)
                                        NodeController.internetAsk("internet_contact_setup", JSONObject().put("public_key", key)) {}
                                    }
                                    Toast.makeText(this@AddPersonActivity, R.string.pair_legacy_added, Toast.LENGTH_LONG).show()
                                    actionNotice = getString(R.string.pair_legacy_added)
                                    dialog.dismiss()
                                    renderCurrent()
                                } else {
                                    if (revoke) clearPendingInternetRevoke(this@AddPersonActivity, key)
                                    val message = plainError(response.optString("error", "failed"))
                                    input.error = message
                                    actionNotice = message
                                    renderCurrent()
                                }
                            }
                        }
                    } catch (_: RejectedExecutionException) {
                        if (revoke) clearPendingInternetRevoke(this@AddPersonActivity, key)
                        addingLegacy = false
                        add.isEnabled = true
                        input.error = getString(R.string.pair_error_failed)
                    }
                }
                if (revoke) {
                    queuePendingInternetRevoke(this@AddPersonActivity, key)
                    NodeController.internetAsk("internet_contact_revoke",
                        JSONObject().put("public_key", key).put("block", false)) { reply ->
                        ifOpen {
                            if (reply.optBoolean("ok")) {
                                clearPendingInternetRevoke(this@AddPersonActivity, key)
                                submitAdd()
                            } else {
                                clearPendingInternetRevoke(this@AddPersonActivity, key)
                                addingLegacy = false
                                add.isEnabled = true
                                val message = plainError(reply.optString("error", "failed"))
                                input.error = message
                                actionNotice = message
                                renderCurrent()
                            }
                        }
                    }
                } else submitAdd()
            }
            column.addView(add, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = look.px(12f) })
        }
        val showCard = look.pairButton(this, screenModel.showMyCardLabel, primary = false) {
            showLegacyCard()
        }.apply { id = R.id.pair_legacy_show_card }
        val close = look.internetTextButton(this, screenModel.closeLabel, look.wait) { dialog.dismiss() }
        column.addView(showCard, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = look.px(8f) })
        column.addView(close, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        dialog.show()
    }

    // ---- Paste sheet -------------------------------------------------------

    private fun showPasteSheet() {
        val column = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        column.addView(look.label(20f, look.ink, look.semibold).apply {
            text = getString(R.string.pair_paste_title)
            look.heading(this)
        })
        column.addView(look.internetRunning(look.soft).apply {
            text = getString(R.string.pair_paste_message)
            setPadding(0, look.px(6f), 0, look.px(10f))
        })
        val input = EditText(this).apply {
            id = R.id.pair_paste_input
            setHint(R.string.pair_paste_hint)
            protectInput(multiLine = true)
            typeface = android.graphics.Typeface.MONOSPACE
            textSize = 12f
            minLines = 2
        }
        column.addView(input, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        val dialog = pairSheetDialog(this, look, getString(R.string.pair_paste_title), column)
        dialog.setOnDismissListener { input.text.clear() }
        val check = look.pairButton(this, getString(R.string.pair_paste_check)) {
            val value = input.text.toString().trim()
            dialog.dismiss()
            if (value.isNotEmpty()) handleInput(value, PairScanSource.PASTE)
        }.apply { id = R.id.pair_paste_check }
        val cancel = look.pairButton(this, getString(R.string.pair_paste_cancel), primary = false) { dialog.dismiss() }
        column.addView(buttonRow(check to 1f, cancel to 1f))
        dialog.show()
    }

    companion object {
        /** Extra: start Pathweft when the screen opens (the first-run guide). */
        const val START = "start"

        /** Only for instrumented tests, in debug builds. Null in the app. */
        @Volatile internal var pictureInternet: JSONObject? = null
        @Volatile internal var pictureStatus: JSONObject? = null
        @Volatile internal var picturePendingOutgoing: JSONObject? = null
        @Volatile internal var pictureRequests: JSONObject? = null
        @Volatile internal var pictureQr: JSONObject? = null
        @Volatile internal var pictureScanResult: JSONObject? = null
        @Volatile internal var pictureScanError: String? = null
        @Volatile internal var pictureDecideResult: JSONObject? = null
        @Volatile internal var pictureDecideError: String? = null
        @Volatile internal var pictureDecideDelayMs = 0L
        @Volatile internal var pictureCancelError: String? = null
        @Volatile internal var pictureShareResult: JSONObject? = null
        @Volatile internal var pictureShareError: String? = null
        @Volatile internal var pictureLegacyInfo: JSONObject? = null
        @Volatile internal var pictureLegacyCard: JSONObject? = null
        @Volatile internal var pictureAddContactOk: Boolean? = null
        @Volatile internal var pictureAddContactError: String? = null
        @Volatile internal var pictureScanCount = 0
        @Volatile internal var pictureDecideCount = 0
        @Volatile internal var pictureCancelCount = 0
        @Volatile internal var pictureShareCount = 0
        @Volatile internal var pictureAddContactCount = 0
    }
}
