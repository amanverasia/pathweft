package org.estudely.pathweft

/** One waiting internet request shown at the top of Add a person. */
internal data class IncomingRequestSummary(val name: String?, val expires: Long) {
    override fun toString(): String = "IncomingRequestSummary(redacted)"
}

/** One active shared invite link. */
internal data class ActiveInviteSummary(val id: String, val expires: Long) {
    override fun toString(): String = "ActiveInviteSummary(expires=$expires)"
}

internal data class AddPersonInput(
    val networkRunning: Boolean,
    val networkStarting: Boolean = false,
    val internet: InternetModel? = null,
    val internetLabel: String = "",
    val ownName: String? = null,
    val qr: PairQr? = null,
    val status: PairStatus? = null,
    val pendingOutgoing: PendingOutgoing? = null,
    val requests: List<IncomingRequestSummary> = emptyList(),
    val activeInvites: List<ActiveInviteSummary> = emptyList(),
    val nowSec: Long,
    val elapsedSinceScanMs: Long? = null,
    val scannedCanFallback: Boolean = false,
    val collisionWarning: Boolean = false,
    val rotatedNotice: Boolean = false,
    val notice: String? = null,
    val loadingQr: Boolean = false,
    /** Plain sentence when making the own code failed (for example `too_many_pairings`). */
    val qrError: String? = null,
) {
    override fun toString(): String =
        "AddPersonInput(networkRunning=$networkRunning, internetState=${internet?.state}, " +
            "requests=${requests.size}, activeInvites=${activeInvites.size}, redacted)"
}

internal sealed interface PairCard {
    val key: String

    /** Own code is absent and not being made: ask for a new one or say why there is none. */
    data class NoCode(
        override val key: String = "no_code",
        val title: String,
        val detail: String,
        val actionLabel: String,
    ) : PairCard {
        override fun toString(): String = "NoCode(redacted)"
    }

    /** Someone used a shared link and waits for Review. */
    data class IncomingRequests(
        override val key: String = "requests",
        val count: Int,
        val title: String,
        val detail: String,
        val actionLabel: String,
    ) : PairCard {
        override fun toString(): String = "IncomingRequests(count=$count, redacted)"
    }

    /** Phone B hid the typed-digit sheet with Back; Open brings it back while the session lives. */
    data class IncomingSession(
        override val key: String,
        val title: String,
        val detail: String,
        val actionLabel: String,
        val sessionId: String,
    ) : PairCard {
        override fun toString(): String = "IncomingSession(redacted)"
    }

    /** Phone A scanned a code and the nearby reply has not arrived yet. No digits are shown. */
    data class Checking(
        override val key: String = "outgoing",
        val title: String,
        val detail: String,
        val expired: Boolean,
        val fallbackLabel: String?,
        val cancelLabel: String,
        val scanAgainLabel: String?,
        val inviteId: String,
    ) : PairCard {
        override fun toString(): String =
            "Checking(expired=$expired, canFallback=${fallbackLabel != null}, redacted)"
    }

    /** Phone A verified the signed challenge: show the 6 digits only when native says so. */
    data class Challenged(
        override val key: String = "outgoing",
        val title: String,
        val detail: String,
        val matchCode: String?,
        val codeGroups: List<String>,
        val showCodeLabel: String,
        val cancelLabel: String,
        val inviteId: String,
        val sessionId: String?,
    ) : PairCard {
        override fun toString(): String =
            "Challenged(digitsShown=${matchCode != null}, codeGroups=${codeGroups.size}, redacted)"
    }

    /** A completed local pairing, never a finishing one. */
    data class Completed(
        override val key: String,
        val title: String,
        val text: String,
        val chips: List<String>,
        val messageLabel: String,
        val doneLabel: String,
        val contact: String,
        val publicKey: String,
        val name: String?,
        val internetReady: Boolean,
    ) : PairCard {
        override fun toString(): String = "Completed(internetReady=$internetReady, redacted)"
    }

    /** Phone B finished locally but the other phone has not acknowledged yet. Never success. */
    data class Finishing(
        override val key: String,
        val badge: String,
        val title: String,
        val detail: String,
    ) : PairCard {
        override fun toString(): String = "Finishing(redacted)"
    }

    /** A contact whose phone never answered the last step. */
    data class OneSided(
        override val key: String,
        val badge: String,
        val detail: String,
        val actionLabel: String,
    ) : PairCard {
        override fun toString(): String = "OneSided(redacted)"
    }

    /** Ravi waits for Maya to approve. */
    data class Pending(
        override val key: String,
        val title: String,
        val detail: String,
        val codeLabel: String,
        val cancelLabel: String,
        val codeGroups: List<String>,
        val publicKey: String,
        val name: String?,
    ) : PairCard {
        override fun toString(): String = "Pending(codeGroups=${codeGroups.size}, redacted)"
    }

    /** Maya approved: Ravi must confirm the 30-digit code. */
    data class Ready(
        override val key: String,
        val title: String,
        val detail: String,
        val alreadyContact: Boolean,
        val finishLabel: String,
        val publicKey: String,
        val name: String?,
    ) : PairCard {
        override fun toString(): String = "Ready(alreadyContact=$alreadyContact, redacted)"
    }

    /** Maya approved over the internet and waits for Ravi's phone. Never success, never cancellable. */
    data class FinishingInternet(
        override val key: String,
        val badge: String,
        val title: String,
        val detail: String,
    ) : PairCard {
        override fun toString(): String = "FinishingInternet(redacted)"
    }
}

internal data class ActiveInviteRow(
    val id: String,
    val title: String,
    val detail: String,
) {
    override fun toString(): String = "ActiveInviteRow(redacted)"
}

internal data class PairScreen(
    val networkOff: Boolean,
    val networkStarting: Boolean,
    val cards: List<PairCard>,
    val qrRows: List<String>,
    val qrKind: String?,
    val ownName: String?,
    val badge: String,
    val shareEnabled: Boolean,
    val shareHint: String,
    val activeInvites: ActiveInviteRow?,
    val notice: String?,
    val collisionWarning: Boolean,
    val needsRefresh: Boolean,
    val loadingQr: Boolean,
    val intro: String,
    val scanLabel: String,
    val shareLabel: String,
    val pasteLabel: String,
    val changeNameLabel: String,
    val legacyLinkLabel: String,
    val activeLinksLabel: String,
    val qrDescription: String,
    val networkOffTitle: String,
    val networkOffText: String,
    val turnOnLabel: String,
    val startingLabel: String,
    val loadingLabel: String,
) {
    override fun toString(): String =
        "PairScreen(networkOff=$networkOff, cards=${cards.map { it::class.simpleName }}, " +
            "hasQr=${qrRows.isNotEmpty()}, qrKind=$qrKind, shareEnabled=$shareEnabled, " +
            "collisionWarning=$collisionWarning, needsRefresh=$needsRefresh, redacted)"
}

internal object PairScreenModel {
    fun build(input: AddPersonInput, texts: PairTexts): PairScreen {
        val status = input.status
        // While the node asks for a refresh, show the newly created code rather than the old one.
        val effectiveQr = if (status?.refresh == true) (input.qr ?: status.qr) else (status?.qr ?: input.qr)
        val internetState = input.internet?.state ?: "off"
        val internetOn = internetState == "on"
        val networkOff = !input.networkRunning && !input.networkStarting
        val networkStarting = !input.networkRunning && input.networkStarting

        val cards = mutableListOf<PairCard>()
        if (input.networkRunning && effectiveQr == null && !input.loadingQr) {
            cards += PairCard.NoCode(
                title = texts.text(PairMsg.NO_CODE_TITLE),
                detail = input.qrError ?: if (status?.refresh == true) texts.text(PairMsg.NO_CODE_REFRESHED)
                    else texts.text(PairMsg.NO_CODE_DETAIL),
                actionLabel = texts.text(PairMsg.NO_CODE_ACTION),
            )
        }

        fun safe(name: String?): String? = name?.let { FeedText.bidiWrap(it) }
        if (input.requests.isNotEmpty()) {
            val count = input.requests.size
            val first = input.requests.first()
            val left = timeLeftSeconds(first.expires, input.nowSec)
            val who = safe(first.name)
            val detail = when (left) {
                null -> if (who != null) texts.text(PairMsg.REQUESTS_DETAIL_UNKNOWN_NAMED, who)
                    else texts.text(PairMsg.REQUESTS_DETAIL_UNKNOWN)
                TimeLeft.Ended -> if (who != null) texts.text(PairMsg.REQUESTS_DETAIL_ENDED_NAMED, who)
                    else texts.text(PairMsg.REQUESTS_DETAIL_ENDED)
                else -> if (who != null) texts.text(PairMsg.REQUESTS_DETAIL_NAMED, who, texts.time(left))
                    else texts.text(PairMsg.REQUESTS_DETAIL, texts.time(left))
            }
            cards += PairCard.IncomingRequests(
                count = count,
                title = texts.plural(PairPlural.REQUESTS_TITLE, count, count),
                detail = detail,
                actionLabel = texts.text(PairMsg.REVIEW),
            )
        }

        status?.incoming?.let { incoming ->
            val who = safe(incoming.name)
            cards += PairCard.IncomingSession(
                key = "incoming:${incoming.sessionId}",
                title = if (who != null) texts.text(PairMsg.SHEET_CARD_TITLE_NAMED, who)
                    else texts.text(PairMsg.SHEET_CARD_TITLE_UNNAMED),
                detail = texts.text(PairMsg.SHEET_CARD_DETAIL),
                actionLabel = texts.text(PairMsg.OPEN),
                sessionId = incoming.sessionId,
            )
        }

        status?.outgoing?.let { outgoing ->
            val name = safe(outgoing.name)
            when (outgoing.state) {
                "checking", "challenged" -> {
                    if (outgoing.state == "checking") {
                        val fallback = fallbackAvailable(outgoing, internetOn, input.scannedCanFallback, input.elapsedSinceScanMs)
                        if (outgoing.checkingExpired) {
                            cards += PairCard.Checking(
                                title = texts.text(PairMsg.NO_NEARBY_TITLE),
                                detail = if (name != null) texts.text(PairMsg.NO_NEARBY_DETAIL, name)
                                    else texts.text(PairMsg.NO_NEARBY_DETAIL_UNNAMED),
                                expired = true,
                                fallbackLabel = if (fallback) texts.text(PairMsg.FALLBACK) else null,
                                cancelLabel = texts.text(PairMsg.CANCEL),
                                scanAgainLabel = texts.text(PairMsg.SCAN_AGAIN),
                                inviteId = outgoing.inviteId,
                            )
                        } else {
                            cards += PairCard.Checking(
                                title = if (name != null) texts.text(PairMsg.CHECKING_TITLE, name)
                                    else texts.text(PairMsg.CHECKING_TITLE_UNNAMED),
                                detail = if (name != null) texts.text(PairMsg.CHECKING_DETAIL, name)
                                    else texts.text(PairMsg.CHECKING_DETAIL_UNNAMED),
                                expired = false,
                                fallbackLabel = if (fallback) texts.text(PairMsg.FALLBACK) else null,
                                cancelLabel = texts.text(PairMsg.CANCEL),
                                scanAgainLabel = null,
                                inviteId = outgoing.inviteId,
                            )
                        }
                    } else {
                        val visible = outgoing.visibleMatchCode()
                        cards += PairCard.Challenged(
                            title = if (visible != null) {
                                if (name != null) texts.text(PairMsg.CHALLENGED_TITLE, name)
                                else texts.text(PairMsg.CHALLENGED_TITLE_UNNAMED)
                            } else {
                                if (name != null) texts.text(PairMsg.DIGITS_HIDDEN_TITLE, name)
                                else texts.text(PairMsg.DIGITS_HIDDEN_TITLE_UNNAMED)
                            },
                            detail = if (visible != null) {
                                if (name != null) texts.text(PairMsg.CHALLENGED_DETAIL, name)
                                else texts.text(PairMsg.CHALLENGED_DETAIL_UNNAMED)
                            } else {
                                if (name != null) texts.text(PairMsg.DIGITS_HIDDEN_DETAIL, name)
                                else texts.text(PairMsg.DIGITS_HIDDEN_DETAIL_UNNAMED)
                            },
                            matchCode = visible,
                            codeGroups = safetyCodeGroups(outgoing.code),
                            showCodeLabel = texts.text(PairMsg.SHOW_CODE),
                            cancelLabel = texts.text(PairMsg.CANCEL),
                            inviteId = outgoing.inviteId,
                            sessionId = outgoing.sessionId,
                        )
                    }
                }
            }
        }

        val completed = buildList {
            if (status != null) addAll(status.completed)
            val out = status?.outgoing
            if (out?.state == "completed" && none { it.publicKey == out.publicKey && it.inviteId == out.inviteId }) add(out)
        }
        completed.forEach { row ->
            val name = row.name
            val shown = safe(name)
            // Only the app's existing internet state for this person may say the internet path is ready.
            val internetReady = input.internet?.reaches(row.contact) == true
            val farApart = row.farApart
            val chips = buildList {
                // In-person verification must never be claimed for a far-apart completed row.
                if (!farApart) add(texts.text(PairMsg.CHIP_VERIFIED))
                if (internetReady) add(texts.text(PairMsg.CHIP_INTERNET))
            }
            cards += PairCard.Completed(
                key = "completed:${row.publicKey.ifEmpty { row.contact.ifEmpty { row.inviteId } }}",
                title = if (shown != null) texts.text(PairMsg.COMPLETED_TITLE, shown)
                    else texts.text(PairMsg.COMPLETED_TITLE_UNNAMED),
                text = when {
                    farApart -> texts.text(PairMsg.COMPLETED_TEXT_REMOTE)
                    internetReady -> texts.text(PairMsg.COMPLETED_TEXT_BOTH)
                    else -> texts.text(PairMsg.COMPLETED_TEXT_NEARBY)
                },
                chips = chips,
                messageLabel = if (shown != null) texts.text(PairMsg.MESSAGE, shown)
                    else texts.text(PairMsg.MESSAGE_UNNAMED),
                doneLabel = texts.text(PairMsg.DONE),
                contact = row.contact,
                publicKey = row.publicKey,
                name = name,
                internetReady = internetReady,
            )
        }

        input.pendingOutgoing?.pending?.forEach { row ->
            val name = row.name
            val shown = safe(name)
            val left = timeLeftSeconds(row.expires, input.nowSec)
            val detail = when (left) {
                null -> texts.text(PairMsg.PENDING_DETAIL_UNKNOWN)
                TimeLeft.Ended -> texts.text(PairMsg.PENDING_DETAIL_ENDED)
                else -> texts.text(PairMsg.PENDING_DETAIL, texts.time(left))
            }
            cards += PairCard.Pending(
                key = "pending:${row.publicKey.ifEmpty { row.inviteId }}",
                title = if (shown != null) texts.text(PairMsg.PENDING_TITLE, shown)
                    else texts.text(PairMsg.PENDING_TITLE_UNNAMED),
                detail = detail,
                codeLabel = texts.text(PairMsg.PENDING_ACTION_CODE),
                cancelLabel = texts.text(PairMsg.PENDING_ACTION_CANCEL),
                codeGroups = safetyCodeGroups(row.code),
                publicKey = row.publicKey,
                name = name,
            )
        }

        input.pendingOutgoing?.ready?.forEach { row ->
            val name = row.name
            val shown = safe(name)
            cards += PairCard.Ready(
                key = "ready:${row.publicKey.ifEmpty { row.inviteId }}",
                title = texts.text(PairMsg.READY_TITLE),
                detail = when {
                    row.alreadyContact -> texts.text(PairMsg.READY_ALREADY_CONTACT)
                    shown != null -> texts.text(PairMsg.READY_DETAIL, shown)
                    else -> texts.text(PairMsg.READY_DETAIL_UNNAMED)
                },
                alreadyContact = row.alreadyContact,
                finishLabel = texts.text(PairMsg.READY_TITLE),
                publicKey = row.publicKey,
                name = name,
            )
        }

        status?.finishing?.forEach { row ->
            val name = safe(row.name)
            cards += PairCard.Finishing(
                key = "finishing:${row.publicKey.ifEmpty { row.inviteId.ifEmpty { row.contact } }}",
                badge = texts.text(PairMsg.FINISHING_BADGE),
                title = if (name != null) texts.text(PairMsg.WAITING_TITLE_NAMED, name)
                    else texts.text(PairMsg.WAITING_TITLE_UNNAMED),
                detail = if (name != null) texts.text(PairMsg.FINISHING_DETAIL, name)
                    else texts.text(PairMsg.FINISHING_DETAIL_UNNAMED),
            )
        }

        status?.oneSided?.forEach { row ->
            val name = safe(row.name)
            cards += PairCard.OneSided(
                key = "one_sided:${row.publicKey.ifEmpty { row.contact }}",
                badge = texts.text(PairMsg.ONE_SIDED_BADGE),
                detail = if (name != null) texts.text(PairMsg.ONE_SIDED_DETAIL, name)
                    else texts.text(PairMsg.ONE_SIDED_DETAIL_UNNAMED),
                actionLabel = texts.text(PairMsg.ONE_SIDED_ACTION),
            )
        }

        val finishingInternet = LinkedHashMap<String, PairFinishingInternet>()
        status?.finishingInternet?.forEach { finishingInternet[it.publicKey.ifEmpty { it.inviteId }] = it }
        input.pendingOutgoing?.finishing?.forEach { row ->
            val key = row.publicKey.ifEmpty { row.inviteId }
            if (key !in finishingInternet) {
                finishingInternet[key] = PairFinishingInternet(row.inviteId, row.contact, row.publicKey, row.name,
                    row.since, row.status)
            }
        }
        finishingInternet.values.forEach { row ->
            val name = safe(row.name)
            cards += PairCard.FinishingInternet(
                key = "finishing_internet:${row.publicKey.ifEmpty { row.inviteId.ifEmpty { row.contact } }}",
                badge = texts.text(PairMsg.FINISHING_BADGE),
                title = if (name != null) texts.text(PairMsg.WAITING_TITLE_NAMED, name)
                    else texts.text(PairMsg.WAITING_TITLE_UNNAMED),
                detail = if (name != null) texts.text(PairMsg.FINISHING_INTERNET_DETAIL, name)
                    else texts.text(PairMsg.FINISHING_INTERNET_DETAIL_UNNAMED),
            )
        }

        val shareEnabled = input.networkRunning && internetOn
        val shareHint = when {
            !input.networkRunning -> texts.text(PairMsg.NETWORK_OFF_TEXT)
            internetOn -> texts.text(PairMsg.SHARE_HINT)
            internetState == "off" || input.internet == null -> texts.text(PairMsg.SHARE_DISABLED_OFF)
            else -> texts.text(PairMsg.SHARE_DISABLED_REASON, input.internetLabel)
        }

        val badge = when {
            effectiveQr == null -> texts.text(PairMsg.BADGE_NO_CODE)
            effectiveQr.isNearbyOnly -> texts.text(PairMsg.BADGE_NEARBY)
            else -> texts.text(PairMsg.BADGE_ON_SCREEN)
        }

        val notice = when {
            input.collisionWarning -> texts.text(PairMsg.NOTICE_COLLISION)
            input.rotatedNotice -> texts.text(PairMsg.NOTICE_ROTATED)
            else -> input.notice
        }

        val activeInvites = if (input.activeInvites.isNotEmpty()) {
            val count = input.activeInvites.size
            val earliest = input.activeInvites.minByOrNull { it.expires }?.expires ?: 0
            val left = timeLeftSeconds(earliest, input.nowSec)
            val detail = if (left == null || left == TimeLeft.Ended)
                texts.plural(PairPlural.ACTIVE_LINKS_NO_TIME, count, count)
            else texts.plural(PairPlural.ACTIVE_LINKS_DETAIL, count, count, texts.time(left))
            ActiveInviteRow(id = input.activeInvites.first().id, title = texts.text(PairMsg.ACTIVE_LINKS), detail = detail)
        } else null

        return PairScreen(
            networkOff = networkOff,
            networkStarting = networkStarting,
            cards = cards,
            qrRows = if (input.networkRunning) effectiveQr?.rows.orEmpty() else emptyList(),
            qrKind = effectiveQr?.kind,
            ownName = input.ownName ?: effectiveQr?.name,
            badge = badge,
            shareEnabled = shareEnabled,
            shareHint = shareHint,
            activeInvites = activeInvites,
            notice = notice,
            collisionWarning = input.collisionWarning,
            needsRefresh = status?.refresh == true,
            loadingQr = input.loadingQr,
            intro = texts.text(PairMsg.INTRO),
            scanLabel = texts.text(PairMsg.SCAN),
            shareLabel = texts.text(PairMsg.SHARE),
            pasteLabel = texts.text(PairMsg.PASTE),
            changeNameLabel = texts.text(PairMsg.CHANGE_NAME),
            legacyLinkLabel = texts.text(PairMsg.LEGACY_LINK),
            activeLinksLabel = texts.text(PairMsg.ACTIVE_LINKS),
            qrDescription = texts.text(PairMsg.QR_DESCRIPTION),
            networkOffTitle = texts.text(PairMsg.NETWORK_OFF_TITLE),
            networkOffText = texts.text(PairMsg.NETWORK_OFF_TEXT),
            turnOnLabel = texts.text(PairMsg.TURN_ON),
            startingLabel = texts.text(PairMsg.STARTING),
            loadingLabel = texts.text(PairMsg.LOADING_QR),
        )
    }
}

// ---- Legacy 0.3.26 card ----------------------------------------------------

internal data class LegacyCardScreen(
    val title: String,
    val message: String,
    val badge: String,
    val safetyLabel: String,
    val codeGroups: List<String>,
    val safetyNote: String,
    val addLabel: String,
    val showMyCardLabel: String,
    val closeLabel: String,
    val alreadyContact: Boolean,
    val info: LegacyCardInfo?,
) {
    override fun toString(): String =
        "LegacyCardScreen(alreadyContact=$alreadyContact, codeGroups=${codeGroups.size}, redacted)"
}

internal object LegacyCardModel {
    fun build(info: LegacyCardInfo, alreadyContact: Boolean, texts: PairTexts): LegacyCardScreen {
        val name = info.name?.let { FeedText.bidiWrap(it) }
        return LegacyCardScreen(
            title = if (name != null) texts.text(PairMsg.LEGACY_ADD_TITLE, name)
                else texts.text(PairMsg.LEGACY_ADD_TITLE_UNNAMED),
            message = if (alreadyContact) texts.text(PairMsg.LEGACY_ALREADY)
                else texts.text(PairMsg.LEGACY_ADD_TEXT),
            badge = texts.text(PairMsg.ONE_SIDED_BADGE),
            safetyLabel = texts.text(PairMsg.LEGACY_SAFETY_LABEL),
            codeGroups = safetyCodeGroups(info.code),
            safetyNote = texts.text(PairMsg.LEGACY_SAFETY_NOTE),
            addLabel = if (name != null) texts.text(PairMsg.LEGACY_ADD_BUTTON, name)
                else texts.text(PairMsg.LEGACY_ADD_BUTTON_UNNAMED),
            showMyCardLabel = texts.text(PairMsg.LEGACY_SHOW_MY_CARD),
            closeLabel = texts.text(PairMsg.LEGACY_CLOSE),
            alreadyContact = alreadyContact,
            info = info,
        )
    }
}

// ---- Incoming 6-digit sheet ------------------------------------------------

/** The 6 typed digits. Never shown in toString; no comparison happens here. */
internal class DigitsField {
    private var value: String = ""
    val text: String get() = value
    val isComplete: Boolean get() = value.length == 6
    val length: Int get() = value.length

    fun set(raw: CharSequence?) {
        value = raw?.toString().orEmpty().filter(Char::isDigit).take(6)
    }

    fun clear() { value = "" }

    fun backspace() { if (value.isNotEmpty()) value = value.dropLast(1) }

    override fun toString(): String = "DigitsField(length=$length)"
}

internal class IncomingSheetModel(
    val sessionId: String,
    val inviteId: String,
    val claimedName: String?,
    val code: String,
    wrongAttempts: Int,
    val expiresInMs: Long,
    /** False for a saved-contact repair/re-scan, where the internet switch is not shown. */
    val alsoInternetShown: Boolean = true,
) {
    val digits = DigitsField()
    var typedName: String = claimedName.orEmpty()
        set(value) { field = Contacts.label(value).orEmpty() }
    var alsoInternet: Boolean = true
    var submitting: Boolean = false
        private set
    var approvedByNative: Boolean = false
        private set
    /** Set only by a native approval; never from comparing digits in the app. */
    var digitsMatchByNative: Boolean = false
        private set
    var wrongAttempts: Int = wrongAttempts
        private set
    var closed: Boolean = false
        private set
    var expired: Boolean = false
    var lastError: String? = null
        private set

    val triesLeft: Int get() = (5 - wrongAttempts).coerceAtLeast(0)
    val canConfirm: Boolean
        get() = digits.isComplete && !submitting && !approvedByNative && !closed && !expired

    val titleName: String? get() = Contacts.label(typedName)?.takeIf { it.isNotEmpty() } ?: claimedName

    fun submit() { if (canConfirm) submitting = true }

    fun onApproved() {
        submitting = false
        approvedByNative = true
        digitsMatchByNative = true
        lastError = null
    }

    fun onWrongDigits(newWrongAttempts: Int) {
        submitting = false
        wrongAttempts = newWrongAttempts.coerceAtLeast(wrongAttempts + 1)
        lastError = "wrong_digits"
        digits.clear()
    }

    fun onSessionClosed() {
        submitting = false
        closed = true
        lastError = "session_closed"
    }

    fun syncWrongAttempts(attempts: Int) {
        if (attempts >= 0) wrongAttempts = attempts
    }

    fun onError(code: String) {
        submitting = false
        lastError = code
        when (code.removePrefix("internet:")) {
            "session_closed" -> closed = true
            "expired" -> expired = true
            "wrong_digits" -> digits.clear()
        }
    }

    fun onTypedNameForSubmit(): String? = Contacts.label(typedName)

    override fun toString(): String =
        "IncomingSheetModel(length=${digits.length}, alsoInternet=$alsoInternet, " +
            "alsoInternetShown=$alsoInternetShown, " +
            "submitting=$submitting, approvedByNative=$approvedByNative, wrongAttempts=$wrongAttempts, " +
            "closed=$closed, redacted)"
}

// ---- Finish connecting (ReadyToFinishInternet) -----------------------------

internal data class FinishCard(
    val publicKey: String,
    val contact: String,
    val name: String?,
    val codeGroups: List<String>,
    val alreadyContact: Boolean,
    val expires: Long,
    val heading: String,
    val intro: String,
    val safetyLabel: String,
    val compareLabel: String,
    val addLabel: String,
    val cancelLabel: String,
    val cancelNote: String,
    val note: String,
    val after: String,
    val expiryText: String?,
    val expired: Boolean,
) {
    val needsCheck: Boolean get() = !alreadyContact
    override fun toString(): String =
        "FinishCard(alreadyContact=$alreadyContact, expired=$expired, codeGroups=${codeGroups.size}, redacted)"
}

internal data class FinishScreen(
    val cards: List<FinishCard>,
    val title: String,
    val emptyText: String,
) {
    override fun toString(): String = "FinishScreen(cards=${cards.size}, redacted)"
}

internal object FinishConnectingModel {
    fun canFinish(card: FinishCard, checked: Boolean, submitting: Boolean): Boolean =
        !submitting && !card.expired && (!card.needsCheck || checked)

    fun build(ready: List<ReadyRow>, nowSec: Long, texts: PairTexts): FinishScreen {
        val cards = ready.map { row ->
            val name = row.name
            val shown = name?.let { FeedText.bidiWrap(it) }
            val left = timeLeftSeconds(row.expires, nowSec)
            val expired = left == TimeLeft.Ended || (row.expires > 0 && row.expires <= nowSec)
            val expiry = when {
                expired -> texts.text(PairMsg.FINISH_EXPIRED)
                left == null -> null
                else -> texts.text(PairMsg.FINISH_EXPIRES, texts.time(left))
            }
            FinishCard(
                publicKey = row.publicKey,
                contact = row.contact,
                name = name,
                codeGroups = safetyCodeGroups(row.code),
                alreadyContact = row.alreadyContact,
                expires = row.expires,
                heading = if (shown != null) texts.text(PairMsg.FINISH_HEADING_NAMED, shown)
                    else texts.text(PairMsg.FINISH_HEADING),
                intro = if (row.alreadyContact) texts.text(PairMsg.FINISH_ALREADY)
                    else if (shown != null) texts.text(PairMsg.FINISH_INTRO_NAMED, shown)
                    else texts.text(PairMsg.FINISH_INTRO),
                safetyLabel = texts.text(PairMsg.FINISH_SAFETY_LABEL),
                compareLabel = if (shown != null) texts.text(PairMsg.FINISH_COMPARE_NAMED, shown)
                    else texts.text(PairMsg.FINISH_COMPARE),
                addLabel = if (shown != null) texts.text(PairMsg.FINISH_ADD_NAMED, shown)
                    else texts.text(PairMsg.FINISH_ADD),
                cancelLabel = texts.text(PairMsg.FINISH_CANCEL),
                cancelNote = texts.text(PairMsg.FINISH_CANCEL_NOTE),
                note = if (shown != null) texts.text(PairMsg.FINISH_NOTE_NAMED, shown)
                    else texts.text(PairMsg.FINISH_NOTE),
                after = if (shown != null) texts.text(PairMsg.FINISH_AFTER_NAMED, shown)
                    else texts.text(PairMsg.FINISH_AFTER),
                expiryText = expiry,
                expired = expired,
            )
        }
        return FinishScreen(cards, texts.text(PairMsg.FINISH_LIST_TITLE), texts.text(PairMsg.FINISH_NONE))
    }
}
