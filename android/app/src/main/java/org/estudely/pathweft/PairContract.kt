package org.estudely.pathweft

import org.json.JSONObject

/*
 * The native command contract for Add a person (E-121, docs/pair-commands.md). No Android types:
 * every screen reads these parsed rows, and JVM tests cover each state, unknown fields and the
 * redaction of everything that must never reach a log.
 */

private fun JSONObject.nameOrNull(key: String): String? =
    if (!has(key) || isNull(key)) null else optString(key, "").takeIf { it.isNotEmpty() }

private fun JSONObject.stringOrEmpty(key: String): String =
    if (!has(key) || isNull(key)) "" else optString(key, "")

private fun JSONArrayStrings(array: org.json.JSONArray?): List<String> =
    buildList {
        if (array != null) for (index in 0 until array.length()) {
            array.optString(index, "").takeIf { it.isNotEmpty() }?.let(::add)
        }
    }

internal data class PairQr(
    val inviteId: String,
    val text: String,
    val name: String?,
    val kind: String,
    val expires: Long,
    val rows: List<String>,
    val accepting: Boolean = false,
    val foreground: Boolean = false,
    val graceRemainingMs: Long = 0,
    val foregroundRemainingMs: Long = 0,
) {
    val isNearbyOnly: Boolean get() = kind == "offline_only"
    override fun toString(): String =
        "PairQr(kind=$kind, rows=${rows.size}, accepting=$accepting, foreground=$foreground, redacted)"
}

internal data class PairIncoming(
    val sessionId: String,
    val inviteId: String,
    val reqHash: String,
    val publicKey: String,
    val contact: String,
    val name: String?,
    val code: String,
    val wrongAttempts: Int,
    val expiresInMs: Long,
) {
    override fun toString(): String = "PairIncoming(wrongAttempts=$wrongAttempts, redacted)"

    companion object {
        fun parse(json: JSONObject): PairIncoming = PairIncoming(
            sessionId = json.stringOrEmpty("session_id"),
            inviteId = json.stringOrEmpty("invite_id"),
            reqHash = json.stringOrEmpty("req_hash"),
            publicKey = json.stringOrEmpty("public_key"),
            contact = json.stringOrEmpty("contact"),
            name = json.nameOrNull("name"),
            code = json.stringOrEmpty("code"),
            wrongAttempts = json.optInt("wrong_attempts", 0),
            expiresInMs = json.optLong("expires_in_ms", 0),
        )
    }
}

internal data class PairOutgoing(
    val state: String,
    val inviteId: String,
    val publicKey: String,
    val contact: String,
    val name: String?,
    val code: String,
    val sessionId: String?,
    val matchCode: String?,
    val digitsVisible: Boolean,
    val digitsRemainingMs: Long,
    val alsoInternet: Boolean,
    val checkingCanFallback: Boolean,
    val checkingExpired: Boolean,
    val contactSaved: Boolean,
    val reqHashCount: Int,
    val expiresInMs: Long,
    /** Far-apart completed row (null session/match code, no req hashes). */
    val farApart: Boolean = false,
) {
    override fun toString(): String =
        "PairOutgoing(state=$state, digitsVisible=$digitsVisible, alsoInternet=$alsoInternet, " +
            "checkingCanFallback=$checkingCanFallback, checkingExpired=$checkingExpired, " +
            "contactSaved=$contactSaved, reqHashCount=$reqHashCount, redacted)"

    /** The 6 digits only when the native row says they are visible and gives a full code. */
    fun visibleMatchCode(): String? {
        if (state != "challenged" || !digitsVisible) return null
        val raw = matchCode ?: return null
        val digits = raw.filter(Char::isDigit)
        if (digits.length != 6) return null
        return digits.chunked(3).joinToString(" ")
    }

    companion object {
        fun parse(json: JSONObject, defaultState: String = ""): PairOutgoing {
            val state = json.stringOrEmpty("state").ifEmpty { defaultState }
            val sessionId = json.nameOrNull("session_id")
            val matchCode = json.nameOrNull("match_code")
            val alsoInternet = json.optBoolean("also_internet", false)
            val reqHashCount = json.optInt("req_hash_count", 0)
            return PairOutgoing(
                state = state,
                inviteId = json.stringOrEmpty("invite_id"),
                publicKey = json.stringOrEmpty("public_key"),
                contact = json.stringOrEmpty("contact"),
                name = json.nameOrNull("name"),
                code = json.stringOrEmpty("code"),
                sessionId = sessionId,
                matchCode = matchCode,
                digitsVisible = json.optBoolean("digits_visible", false),
                digitsRemainingMs = json.optLong("digits_remaining_ms", 0),
                alsoInternet = alsoInternet,
                checkingCanFallback = json.optBoolean("checking_can_fallback", false),
                checkingExpired = json.optBoolean("checking_expired", false),
                // Missing treated as false: the app saves and acks, which is safe to repeat.
                contactSaved = json.optBoolean("contact_saved", false),
                reqHashCount = reqHashCount,
                expiresInMs = json.optLong("expires_in_ms", 0),
                farApart = state == "completed" && alsoInternet && sessionId == null && reqHashCount == 0,
            )
        }
    }
}

internal data class PairFinishing(
    val inviteId: String,
    val contact: String,
    val publicKey: String,
    val name: String?,
    val since: Long,
    val contactSaved: Boolean,
    val expiresInMs: Long = 0,
) {
    override fun toString(): String = "PairFinishing(since=$since, contactSaved=$contactSaved, redacted)"

    companion object {
        fun parse(json: JSONObject): PairFinishing = PairFinishing(
            inviteId = json.stringOrEmpty("invite_id"),
            contact = json.stringOrEmpty("contact"),
            publicKey = json.stringOrEmpty("public_key"),
            name = json.nameOrNull("name"),
            since = json.optLong("since", 0),
            // Missing treated as false: the app saves and acks, which is safe to repeat.
            contactSaved = json.optBoolean("contact_saved", false),
            expiresInMs = json.optLong("expires_in_ms", 0),
        )
    }
}

internal data class OneSidedContact(
    val contact: String,
    val publicKey: String,
    val name: String?,
    val since: Long,
    val contactSaved: Boolean = false,
) {
    override fun toString(): String = "OneSidedContact(since=$since, contactSaved=$contactSaved, redacted)"

    companion object {
        fun parse(json: JSONObject): OneSidedContact = OneSidedContact(
            contact = json.stringOrEmpty("contact"),
            publicKey = json.stringOrEmpty("public_key"),
            name = json.nameOrNull("name"),
            since = json.optLong("since", 0),
            // Missing treated as false: the app saves and acks, which is safe to repeat.
            contactSaved = json.optBoolean("contact_saved", false),
        )
    }
}

internal data class PairFinishingInternet(
    val inviteId: String,
    val contact: String,
    val publicKey: String,
    val name: String?,
    val since: Long,
    val status: String,
) {
    override fun toString(): String = "PairFinishingInternet(status=$status, redacted)"

    companion object {
        fun parse(json: JSONObject): PairFinishingInternet = PairFinishingInternet(
            inviteId = json.stringOrEmpty("invite_id"),
            contact = json.stringOrEmpty("contact"),
            publicKey = json.stringOrEmpty("public_key"),
            name = json.nameOrNull("name"),
            since = json.optLong("since", 0),
            status = json.stringOrEmpty("status"),
        )
    }
}

internal data class PairStatus(
    val qr: PairQr?,
    val refresh: Boolean,
    val incoming: PairIncoming?,
    val outgoing: PairOutgoing?,
    val completed: List<PairOutgoing>,
    val finishing: List<PairFinishing>,
    val oneSided: List<OneSidedContact>,
    val finishingInternet: List<PairFinishingInternet>,
) {
    override fun toString(): String =
        "PairStatus(refresh=$refresh, hasQr=${qr != null}, incoming=${incoming != null}, " +
            "outgoing=${outgoing != null}, completed=${completed.size}, finishing=${finishing.size}, " +
            "oneSided=${oneSided.size}, finishingInternet=${finishingInternet.size})"

    companion object {
        val EMPTY = PairStatus(null, false, null, null, emptyList(), emptyList(), emptyList(), emptyList())

        fun parse(json: JSONObject): PairStatus {
            val rows = json.optJSONArray("qr")
            val qr = json.optJSONObject("qr")?.let { parseQr(it, rows) }
            val completed = json.rows("completed").map { PairOutgoing.parse(it, defaultState = "completed") }
            return PairStatus(
                qr = qr,
                refresh = json.optBoolean("refresh", false),
                incoming = json.optJSONObject("incoming")?.let(PairIncoming::parse),
                outgoing = json.optJSONObject("outgoing")?.let { PairOutgoing.parse(it) },
                completed = completed,
                finishing = json.rows("finishing").map(PairFinishing::parse),
                oneSided = json.rows("one_sided").map(OneSidedContact::parse),
                finishingInternet = json.rows("finishing_internet").map(PairFinishingInternet::parse),
            )
        }
    }
}

internal fun parseQr(json: JSONObject, rowsOverride: org.json.JSONArray? = null): PairQr = PairQr(
    inviteId = json.stringOrEmpty("invite_id"),
    text = json.stringOrEmpty("text"),
    name = json.nameOrNull("name"),
    kind = json.stringOrEmpty("kind"),
    expires = json.optLong("expires", 0),
    rows = JSONArrayStrings(rowsOverride ?: json.optJSONArray("qr")),
    accepting = json.optBoolean("accepting", false),
    foreground = json.optBoolean("foreground", false),
    graceRemainingMs = json.optLong("grace_remaining_ms", 0),
    foregroundRemainingMs = json.optLong("foreground_remaining_ms", 0),
)

internal sealed interface PairScanResult {
    data class Pairing(
        val format: String,
        val inviteId: String,
        val contact: String,
        val publicKey: String,
        val name: String?,
        val outgoing: PairOutgoing,
    ) : PairScanResult {
        override fun toString(): String = "Pairing(format=$format, state=${outgoing.state}, redacted)"
    }

    data class LegacyCard(val contact: String, val publicKey: String, val name: String?) : PairScanResult {
        override fun toString(): String = "LegacyCard(redacted)"
    }

    data class Invite(
        val legacy: Boolean,
        val contact: String,
        val publicKey: String,
        val inviteId: String,
        val relays: List<String>,
        val expires: Long,
        val name: String?,
    ) : PairScanResult {
        override fun toString(): String = "Invite(legacy=$legacy, relays=${relays.size}, redacted)"
    }

    data object Unknown : PairScanResult {
        override fun toString(): String = "Unknown"
    }

    companion object {
        fun parse(json: JSONObject): PairScanResult = when (val kind = json.stringOrEmpty("kind")) {
            "pairing" -> Pairing(
                format = json.stringOrEmpty("format"),
                inviteId = json.stringOrEmpty("invite_id"),
                contact = json.stringOrEmpty("contact"),
                publicKey = json.stringOrEmpty("public_key"),
                name = json.nameOrNull("name"),
                outgoing = json.optJSONObject("outgoing")?.let { PairOutgoing.parse(it, defaultState = "checking") }
                    ?: PairOutgoing.parse(json.optJSONObject("outgoing") ?: JSONObject(), defaultState = "checking"),
            )
            "legacy_card" -> LegacyCard(
                contact = json.stringOrEmpty("contact"),
                publicKey = json.stringOrEmpty("public_key"),
                name = json.nameOrNull("name"),
            )
            "legacy_internet_invite", "internet_invite" -> Invite(
                legacy = kind == "legacy_internet_invite",
                contact = json.stringOrEmpty("contact"),
                publicKey = json.stringOrEmpty("public_key"),
                inviteId = json.stringOrEmpty("invite_id"),
                relays = JSONArrayStrings(json.optJSONArray("relays")),
                expires = json.optLong("expires", 0),
                name = json.nameOrNull("name"),
            )
            else -> Unknown
        }
    }
}

internal data class PendingRow(
    val inviteId: String,
    val contact: String,
    val publicKey: String,
    val name: String?,
    val code: String,
    val relays: List<String>,
    val expires: Long,
    val status: String,
) {
    override fun toString(): String = "PendingRow(status=$status, relays=${relays.size}, redacted)"

    companion object {
        fun parse(json: JSONObject): PendingRow = PendingRow(
            inviteId = json.stringOrEmpty("invite_id"),
            contact = json.stringOrEmpty("contact"),
            publicKey = json.stringOrEmpty("public_key"),
            name = json.nameOrNull("name"),
            code = json.stringOrEmpty("code"),
            relays = JSONArrayStrings(json.optJSONArray("relays")),
            expires = json.optLong("expires", 0),
            status = json.stringOrEmpty("status"),
        )
    }
}

internal data class ReadyRow(
    val inviteId: String,
    val contact: String,
    val publicKey: String,
    val name: String?,
    val code: String,
    val expires: Long,
    val alreadyContact: Boolean,
    val status: String,
) {
    override fun toString(): String =
        "ReadyRow(alreadyContact=$alreadyContact, status=$status, redacted)"

    companion object {
        fun parse(json: JSONObject): ReadyRow = ReadyRow(
            inviteId = json.stringOrEmpty("invite_id"),
            contact = json.stringOrEmpty("contact"),
            publicKey = json.stringOrEmpty("public_key"),
            name = json.nameOrNull("name"),
            code = json.stringOrEmpty("code"),
            expires = json.optLong("expires", 0),
            alreadyContact = json.optBoolean("already_contact", false),
            status = json.stringOrEmpty("status"),
        )
    }
}

internal data class PendingFinishingRow(
    val inviteId: String,
    val contact: String,
    val publicKey: String,
    val name: String?,
    val since: Long,
    val status: String,
) {
    override fun toString(): String = "PendingFinishingRow(status=$status, redacted)"

    companion object {
        fun parse(json: JSONObject): PendingFinishingRow = PendingFinishingRow(
            inviteId = json.stringOrEmpty("invite_id"),
            contact = json.stringOrEmpty("contact"),
            publicKey = json.stringOrEmpty("public_key"),
            name = json.nameOrNull("name"),
            since = json.optLong("since", 0),
            status = json.stringOrEmpty("status"),
        )
    }
}

internal data class PendingOutgoing(
    val pending: List<PendingRow>,
    val ready: List<ReadyRow>,
    val finishing: List<PendingFinishingRow>,
) {
    override fun toString(): String =
        "PendingOutgoing(pending=${pending.size}, ready=${ready.size}, finishing=${finishing.size})"

    companion object {
        val EMPTY = PendingOutgoing(emptyList(), emptyList(), emptyList())

        fun parse(json: JSONObject): PendingOutgoing = PendingOutgoing(
            pending = json.rows("pending").map(PendingRow::parse),
            ready = json.rows("ready").map(ReadyRow::parse),
            finishing = json.rows("finishing").map(PendingFinishingRow::parse),
        )
    }
}

/**
 * One row of `internet_status.invites[]` (docs/pair-commands.md). `on_screen` is true for the
 * Add-a-person screen QR and refreshed codes; share links and 0.3.26 links are false.
 */
internal data class InternetInviteSummary(
    val id: String,
    val expires: Long,
    val requests: Int,
    val onScreen: Boolean,
) {
    override fun toString(): String =
        "InternetInviteSummary(onScreen=$onScreen, requests=$requests, redacted)"

    companion object {
        fun parse(json: JSONObject): InternetInviteSummary = InternetInviteSummary(
            id = json.stringOrEmpty("id"),
            expires = json.optLong("expires", 0),
            requests = json.optInt("requests", 0),
            onScreen = json.optBoolean("on_screen", false),
        )

        /** Unused shared invite links; the on-screen QR code is not a shared link. */
        fun sharedInvites(status: JSONObject?): List<InternetInviteSummary> =
            status?.rows("invites").orEmpty().map { parse(it) }
                .filter { it.id.isNotEmpty() && !it.onScreen }
    }
}

internal data class LegacyCardInfo(
    val contact: String,
    val publicKey: String,
    val name: String?,
    val code: String,
) {
    override fun toString(): String = "LegacyCardInfo(redacted)"

    companion object {
        /** From `verification_code`/`contact_parse` for a 0.3.26 card already classified by `pair_scan`. */
        fun parse(peer: JSONObject, scannedName: String?): LegacyCardInfo = LegacyCardInfo(
            contact = peer.stringOrEmpty("id").ifEmpty { peer.stringOrEmpty("contact") },
            publicKey = peer.stringOrEmpty("public_key"),
            name = peer.nameOrNull("name") ?: scannedName,
            code = peer.stringOrEmpty("code"),
        )
    }
}

// ---- Input routing ---------------------------------------------------------

internal enum class PairScanSource(val wire: String) { CAMERA("camera"), PASTE("paste") }

internal sealed interface EntryRoute {
    val toStringRedacted: String

    data class Scan(val text: String, val source: PairScanSource, val alsoInternet: Boolean?) : EntryRoute {
        override val toStringRedacted: String get() = "Scan(source=${source.wire}, alsoInternet=$alsoInternet, redacted)"
        override fun toString(): String = toStringRedacted
    }

    data class OpenInvite(val link: InviteLink) : EntryRoute {
        override val toStringRedacted: String get() = "OpenInvite(redacted)"
        override fun toString(): String = toStringRedacted
    }

    data class Refuse(val reason: RouteRefusal) : EntryRoute {
        override val toStringRedacted: String get() = "Refuse($reason)"
        override fun toString(): String = toStringRedacted
    }
}

internal enum class RouteRefusal { EMPTY, TOO_LARGE, BAD_LINK }

private val PASTE_TRIM = charArrayOf('"', '\'', '<', '>', '(', ')', '[', ']', '.', ',', ';', '!', '?', '“', '”')

/** A Pathweft person code token inside a pasted message: nearby invite or legacy card. */
private fun personCodeToken(text: String): String? {
    if (text.length > MAX_PASTED_CHARS) return null
    return text.splitToSequence(' ', '\n', '\r', '\t')
        .map { it.trim(*PASTE_TRIM) }
        .firstOrNull { it.startsWith(QrFrameDecoder.CONTACT_INVITE_PREFIX) || it.startsWith(QrFrameDecoder.CARD_PREFIX) }
        ?.takeIf { it.length <= MAX_PASTED_CHARS }
}

/**
 * What a scanned or pasted text opens. Internet links (unified or old invite text) go straight to
 * the Invite screen; everything else goes to `pair_scan` with the source that matches.
 */
internal fun routeEntry(text: String, source: PairScanSource, alsoInternet: Boolean?): EntryRoute {
    val trimmed = text.trim()
    if (trimmed.isEmpty()) return EntryRoute.Refuse(RouteRefusal.EMPTY)
    if (trimmed.length > MAX_PASTED_CHARS) return EntryRoute.Refuse(RouteRefusal.TOO_LARGE)
    if (source == PairScanSource.PASTE) {
        InviteLink.inMessage(trimmed)?.let { return EntryRoute.OpenInvite(it) }
        inviteToken(trimmed)?.let { token ->
            return InviteLink.fromInvite(null, token)?.let { EntryRoute.OpenInvite(it) }
                ?: EntryRoute.Refuse(RouteRefusal.BAD_LINK)
        }
        if (InviteLink.looksLike(trimmed)) return EntryRoute.Refuse(RouteRefusal.BAD_LINK)
        return EntryRoute.Scan(personCodeToken(trimmed) ?: trimmed, source, alsoInternet)
    }
    return EntryRoute.Scan(trimmed, source, alsoInternet)
}

/**
 * The public key (128 lowercase hex) inside a nearby contact invite, internet invite text or unified
 * link, read only to tell whether a scanned code belongs to an already saved contact. No signature
 * check here: the node validates the code. Null when the text is not a readable invite.
 */
internal fun scanInviteKey(text: String): String? {
    val trimmed = text.trim()
    val body = when {
        trimmed.startsWith(QrFrameDecoder.CONTACT_INVITE_PREFIX) ->
            trimmed.removePrefix(QrFrameDecoder.CONTACT_INVITE_PREFIX)
        trimmed.startsWith(QrFrameDecoder.INTERNET_INVITE_PREFIX) ->
            trimmed.removePrefix(QrFrameDecoder.INTERNET_INVITE_PREFIX)
        trimmed.startsWith(InviteLink.PREFIX) -> InviteLink.parse(trimmed)?.body ?: return null
        else -> return null
    }
    if (body.isEmpty() || body.length > 6000) return null
    val bytes = runCatching { java.util.Base64.getUrlDecoder().decode(body) }.getOrNull() ?: return null
    if (bytes.size < 65 || bytes[0].toInt() != 1) return null
    val out = StringBuilder(128)
    for (index in 1..64) out.append(String.format(java.util.Locale.ROOT, "%02x", bytes[index].toInt() and 0xFF))
    return out.toString()
}

/**
 * pair_scan also_internet: omitted (null) only when re-scanning a saved contact without a switch;
 * a new contact sends true (the switch is on by default, D-122).
 */
internal fun scanAlsoInternet(text: String, savedKeys: Collection<String>): Boolean? {
    val key = scanInviteKey(text)
    return if (key != null && savedKeys.contains(key)) null else true
}

internal fun pairScanPayload(text: String, source: PairScanSource, alsoInternet: Boolean?): JSONObject {
    val payload = JSONObject().put("text", text).put("source", source.wire)
    if (alsoInternet != null) payload.put("also_internet", alsoInternet)
    return payload
}

/**
 * pair_decide payload: always true/false when the switch was shown (new contact); omitted when it
 * was not shown (repair/re-scan of a saved contact).
 */
internal fun pairDecidePayload(
    sessionId: String,
    digits: String,
    switchShown: Boolean,
    switchOn: Boolean,
    name: String? = null,
): JSONObject {
    val payload = JSONObject().put("session_id", sessionId).put("digits", digits)
    if (switchShown) payload.put("also_internet", switchOn)
    if (name != null) payload.put("name", name)
    return payload
}

// ---- Errors ----------------------------------------------------------------

internal enum class PairErrorKind {
    NOT_RUNNING, BAD_PAYLOAD, TOO_LARGE, BAD_INVITE, SELF, BLOCKED, BLOCKED_OR_CONFLICT,
    NO_SESSION, WRONG_SESSION, WRONG_DIGITS, SESSION_CLOSED, EXPIRED, TOO_MANY_CONTACTS,
    INTERNET_OFF, STORE_FAILED, UNKNOWN_PENDING, NOT_CANCELLABLE, NOT_READY, FAILED,
    SCAN_IN_PERSON, TOO_MANY_PAIRINGS, GENERAL,
}

/** True when a `pair_two_phones_collision`/`pair_code_rotated` event actually minted a new code. */
internal fun pairEventHasNewInvite(details: JSONObject): Boolean =
    details.has("new_invite_id") && !details.isNull("new_invite_id") &&
        details.optString("new_invite_id").isNotEmpty()

internal fun pairErrorKind(code: String): PairErrorKind = when (code.removePrefix("internet:")) {
    "not_running" -> PairErrorKind.NOT_RUNNING
    "bad_payload" -> PairErrorKind.BAD_PAYLOAD
    "too_large" -> PairErrorKind.TOO_LARGE
    "bad_invite" -> PairErrorKind.BAD_INVITE
    "self" -> PairErrorKind.SELF
    "blocked" -> PairErrorKind.BLOCKED
    "blocked_or_conflict" -> PairErrorKind.BLOCKED_OR_CONFLICT
    "no_session" -> PairErrorKind.NO_SESSION
    "wrong_session" -> PairErrorKind.WRONG_SESSION
    "wrong_digits" -> PairErrorKind.WRONG_DIGITS
    "session_closed" -> PairErrorKind.SESSION_CLOSED
    "expired" -> PairErrorKind.EXPIRED
    "too_many_contacts" -> PairErrorKind.TOO_MANY_CONTACTS
    "internet_off", "off", "not_on" -> PairErrorKind.INTERNET_OFF
    "store_failed", "store_unavailable" -> PairErrorKind.STORE_FAILED
    "unknown_pending", "unknown_request" -> PairErrorKind.UNKNOWN_PENDING
    "not_cancellable" -> PairErrorKind.NOT_CANCELLABLE
    "not_ready" -> PairErrorKind.NOT_READY
    "failed" -> PairErrorKind.FAILED
    "scan_in_person" -> PairErrorKind.SCAN_IN_PERSON
    "too_many_pairings" -> PairErrorKind.TOO_MANY_PAIRINGS
    else -> PairErrorKind.GENERAL
}

/** The resource for a stable error code from the pairing contract; unknown codes get the general text. */
internal fun pairErrorResource(code: String): Int {
    val base = code.removePrefix("internet:")
    return when (pairErrorKind(code)) {
        PairErrorKind.NOT_RUNNING -> R.string.pair_error_not_running
        PairErrorKind.BAD_PAYLOAD -> R.string.pair_error_bad_payload
        PairErrorKind.TOO_LARGE -> R.string.pair_error_too_large
        PairErrorKind.BAD_INVITE -> R.string.pair_error_bad_invite
        PairErrorKind.SELF -> R.string.pair_error_self
        PairErrorKind.BLOCKED -> R.string.pair_error_blocked
        PairErrorKind.BLOCKED_OR_CONFLICT -> R.string.pair_error_blocked_conflict
        PairErrorKind.NO_SESSION -> R.string.pair_error_no_session
        PairErrorKind.WRONG_SESSION -> R.string.pair_error_wrong_session
        PairErrorKind.WRONG_DIGITS -> R.string.pair_error_wrong_digits
        PairErrorKind.SESSION_CLOSED -> R.string.pair_error_session_closed
        PairErrorKind.EXPIRED -> R.string.pair_error_expired
        PairErrorKind.TOO_MANY_CONTACTS -> R.string.pair_error_too_many_contacts
        PairErrorKind.INTERNET_OFF -> R.string.pair_error_internet_off
        PairErrorKind.STORE_FAILED -> R.string.pair_error_store_failed
        PairErrorKind.UNKNOWN_PENDING -> R.string.pair_error_unknown_pending
        PairErrorKind.NOT_CANCELLABLE -> R.string.pair_error_not_cancellable
        PairErrorKind.NOT_READY -> R.string.pair_error_not_ready
        PairErrorKind.FAILED -> R.string.pair_error_failed
        PairErrorKind.SCAN_IN_PERSON -> R.string.pair_error_scan_in_person
        PairErrorKind.TOO_MANY_PAIRINGS -> R.string.pair_error_too_many_pairings
        PairErrorKind.GENERAL -> if (base in OLD_INTERNET_ERRORS) internetError(code) else R.string.pair_error_unknown
    }
}

/** Errors from the existing internet table that keep their own wording when nothing newer covers them. */
private val OLD_INTERNET_ERRORS = setOf("busy", "default_relay", "own_invite", "already_connected", "unknown_request",
    "bad_relay_url", "relay_exists", "too_many_relays", "settings_newer", "needs_enrollment", "stale",
    "stopped", "no_network", "no_relay", "no_relay_change")

// ---- Timers and plain time -------------------------------------------------

/** Preferred own-code square on Add a person: about 240 dp when tall, 220 dp or a little less on small screens. */
internal fun ownQrTargetDp(screenHeightDp: Float, fontScale: Float): Float {
    val effective = screenHeightDp / fontScale.coerceAtLeast(1f)
    return when {
        effective >= 880f -> 240f
        effective >= 780f -> 220f
        else -> (180f + (effective - 700f) * 0.5f).coerceIn(180f, 220f)
    }
}

internal const val LEGACY_QR_TARGET_DP = 240f

internal object PairTiming {
    const val FALLBACK_MS = 5_000L
    const val DIGITS_VISIBLE_MS = 120_000L
    const val INVITE_LIFETIME_MS = 24 * 60 * 60 * 1000L
    const val FINISH_LIFETIME_MS = 7 * 24 * 60 * 60 * 1000L
}

/**
 * The fallback button: native `checking_can_fallback` or about five seconds since the scan, only
 * for an internet-capable scanned code while Internet is on.
 */
internal fun fallbackAvailable(
    outgoing: PairOutgoing?,
    internetOn: Boolean,
    scannedCanFallback: Boolean,
    elapsedSinceScanMs: Long?,
): Boolean =
    outgoing != null && outgoing.state == "checking" && internetOn && scannedCanFallback &&
        (outgoing.checkingCanFallback || (elapsedSinceScanMs != null && elapsedSinceScanMs >= PairTiming.FALLBACK_MS))

internal sealed interface TimeLeft {
    data object Unknown : TimeLeft
    data object Ended : TimeLeft
    data object UnderMinute : TimeLeft
    data class Minutes(val minutes: Int) : TimeLeft
    data class Hours(val hours: Int) : TimeLeft
    data class Days(val days: Int) : TimeLeft
}

/** Plain remaining time: days, hours, minutes, under a minute, or ended. Unknown stays unknown. */
internal fun timeLeft(remainingMs: Long?): TimeLeft {
    if (remainingMs == null || remainingMs < 0 && remainingMs == Long.MIN_VALUE) return TimeLeft.Unknown
    if (remainingMs <= 0) return TimeLeft.Ended
    val day = 24 * 60 * 60 * 1000L
    val hour = 60 * 60 * 1000L
    val minute = 60 * 1000L
    return when {
        remainingMs >= day -> TimeLeft.Days((remainingMs / day).toInt())
        remainingMs >= hour -> TimeLeft.Hours((remainingMs / hour).toInt())
        remainingMs >= minute -> TimeLeft.Minutes((remainingMs / minute).toInt())
        else -> TimeLeft.UnderMinute
    }
}

/** Time left from a Unix expiry in seconds, or null when the expiry is not known (clockless). */
internal fun timeLeftSeconds(expires: Long, nowSec: Long): TimeLeft? =
    if (expires <= 0) null else timeLeft((expires - nowSec) * 1000L)

internal fun secondsLeftMs(expiresInMs: Long): Long = expiresInMs
