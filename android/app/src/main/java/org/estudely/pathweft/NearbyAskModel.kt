package org.estudely.pathweft

import org.json.JSONObject

/*
 * Pure logic for Ask to chat (docs/ask-to-chat-contract.md, docs/nearby-design.md parts D and F).
 * Zero Android UI types: every state, text, save order, restart recovery, double-event dedup,
 * look-alike check and notification throttle is covered on the JVM.
 * Nothing here logs a name, signs, author id, ask id, contact id or public key.
 */

internal enum class NearbyAskDirection(val wire: String) {
    OUT("out"),
    IN("in");

    companion object {
        fun parse(value: String): NearbyAskDirection? = when (value) {
            "out" -> OUT
            "in" -> IN
            else -> null
        }
    }
}

internal enum class NearbyAskState(val wire: String) {
    ASKED("asked"),
    AGREED("agreed"),
    NO_ANSWER("no_answer"),
    WAITING("waiting"),
    YES_SENT("yes_sent"),
    NOT_NOW("not_now"),
    EXPIRED("expired"),
    /** Both said yes, but the contact list is full: not saved until there is room. */
    NO_ROOM("no_room");

    val isEnded: Boolean
        get() = this == NO_ANSWER || this == NOT_NOW || this == EXPIRED || this == AGREED

    companion object {
        fun parse(value: String): NearbyAskState? = when (value) {
            "asked" -> ASKED
            "agreed" -> AGREED
            "no_answer", "day_ended" -> NO_ANSWER
            "waiting" -> WAITING
            "yes_sent" -> YES_SENT
            "not_now" -> NOT_NOW
            "expired", "yes_expired" -> EXPIRED
            "no_room" -> NO_ROOM
            else -> null
        }
    }
}

/**
 * One row of `nearby_asks`. Hostile names and signs are cleaned on parse; [displayName] also
 * replaces any name ending in fake signs with the fallback so signs can never be forged.
 */
internal data class NearbyAskRow(
    val id: String,
    val direction: NearbyAskDirection,
    val author: String,
    val name: String,
    val signs: String,
    val askedAtMs: Long,
    val expiresAtMs: Long,
    val state: NearbyAskState,
    /** For `out` `no_answer`: their day key ended first (D3). */
    val dayEnded: Boolean = false,
    /** For `in` `expired`: this phone had already said yes (`yes_sent` that expired). */
    val wasYesSent: Boolean = false,
    val contact: String? = null,
    val publicKey: String? = null,
    val cardName: String? = null,
    val contactSaved: Boolean = false,
) {
    fun displayName(fallback: String): String = NearbySafe.askName(name, fallback)

    companion object {
        fun parse(row: JSONObject?): NearbyAskRow? {
            if (row == null) return null
            val id = row.optString("id").takeIf { it.isNotEmpty() }?.take(256) ?: return null
            val direction = NearbyAskDirection.parse(row.optString("direction")) ?: return null
            val rawState = row.optString("state")
            val state = NearbyAskState.parse(rawState) ?: return null
            val author = row.optString("author").takeIf { it.isNotEmpty() }?.take(256) ?: return null
            val dayEnded = row.optBoolean("day_ended", false) || rawState == "day_ended" ||
                row.optString("reason") == "day_ended"
            val wasYesSent = state == NearbyAskState.YES_SENT ||
                row.optBoolean("was_yes_sent", false) || row.optBoolean("yes_sent", false) ||
                rawState == "yes_expired"
            val contact = if (row.has("contact") && !row.isNull("contact"))
                row.optString("contact").takeIf { it.isNotEmpty() }?.take(256) else null
            val publicKey = if (row.has("public_key") && !row.isNull("public_key"))
                row.optString("public_key").takeIf { it.isNotEmpty() }?.take(256) else null
            val cardName = if (row.has("card_name") && !row.isNull("card_name"))
                Contacts.label(row.optString("card_name")) else null
            return NearbyAskRow(
                id = id,
                direction = direction,
                author = author,
                name = NearbySafe.name(row.optString("name"), ""),
                signs = NearbySafe.signs(row.optString("signs")),
                askedAtMs = row.optLong("asked_at_ms", 0).coerceAtLeast(0),
                expiresAtMs = row.optLong("expires_at_ms", 0).coerceAtLeast(0),
                state = state,
                dayEnded = dayEnded,
                wasYesSent = wasYesSent,
                contact = contact,
                publicKey = publicKey,
                cardName = cardName,
                contactSaved = row.optBoolean("contact_saved", false),
            )
        }
    }
}

/** Result of `nearby_ask`: request id and its initial state ("asked" or "agreed"). */
internal data class NearbyAskCreated(val id: String, val state: String) {
    companion object {
        fun parse(result: JSONObject?): NearbyAskCreated? {
            if (result == null) return null
            val id = result.optString("id").takeIf { it.isNotEmpty() }?.take(256) ?: return null
            val state = result.optString("state").takeIf { it.isNotEmpty() } ?: return null
            return NearbyAskCreated(id, state)
        }
    }
}

/** Result of `nearby_asks`: rows newest first, waiting count, and monotonic revision. */
internal data class NearbyAsksPage(
    val asks: List<NearbyAskRow>,
    val waiting: Int,
    val revision: Long,
) {
    companion object {
        fun parse(result: JSONObject?): NearbyAsksPage? {
            if (result == null || !result.has("asks")) return null
            val array = result.optJSONArray("asks") ?: return null
            val rows = (0 until array.length()).mapNotNull { NearbyAskRow.parse(array.optJSONObject(it)) }
            val waiting = if (result.has("waiting")) result.optInt("waiting", 0).coerceIn(0, 1_000)
                else rows.count { it.direction == NearbyAskDirection.IN && it.state == NearbyAskState.WAITING }
            val revision = result.optLong("revision", 0).coerceAtLeast(0)
            return NearbyAsksPage(rows, waiting, revision)
        }
    }
}

/** Exactly what a report of an incoming request may contain (`nearby_ask_report_text`). */
internal data class NearbyAskReport(
    val id: String,
    val name: String,
    val signs: String,
    val askedAtMs: Long?,
) {
    fun toMailText(extra: String, timeText: String): String {
        val cleanName = NearbySafe.askName(name, "Someone")
        val whenLine = askedAtMs?.let { timeText.takeIf { t -> t.isNotEmpty() } }
        return listOfNotNull(
            "Name: $cleanName $signs".trim(),
            whenLine?.let { "Time: $it" },
            "Request to chat in Nearby",
            NearbySafe.text(extra).takeIf { it.isNotEmpty() }?.let { "What is wrong:\n$it" },
        ).joinToString("\n\n")
    }

    companion object {
        fun parse(result: JSONObject?, id: String = ""): NearbyAskReport? {
            if (result == null) return null
            val asked = if (result.has("asked_at_ms") && !result.isNull("asked_at_ms"))
                result.optLong("asked_at_ms").takeIf { it > 0 } else null
            return NearbyAskReport(
                id = (result.optString("id").ifEmpty { id }).take(256),
                name = NearbySafe.name(result.optString("name"), ""),
                signs = NearbySafe.signs(result.optString("signs")),
                askedAtMs = asked,
            )
        }
    }
}

/** Parsed node events for Ask to chat (contract "Events"). */
internal sealed interface NearbyAskEvent {
    data class Changed(val revision: Long) : NearbyAskEvent
    data class Received(val id: String, val name: String, val signs: String) : NearbyAskEvent
    data class Agreed(
        val id: String,
        val contact: String,
        val publicKey: String,
        val cardName: String?,
        val name: String = "",
        val signs: String = "",
    ) : NearbyAskEvent
}

/** What the person sheet shows for Ask to chat. */
internal sealed interface PersonAskView {
    /** Older node that does not know Ask to chat: show nothing at all. */
    object Hidden : PersonAskView
    /** Can ask (or auto-agree if they already have an incoming waiting request). */
    object CanAsk : PersonAskView
    /** Switch "Let people ask to chat" is off and there is no active/ended ask to show. */
    object AsksOff : PersonAskView
    /** Existing ask state for this author. */
    data class Status(
        val text: String,
        val row: NearbyAskRow,
        val canOpenChat: Boolean = false,
        val canDismiss: Boolean = false,
    ) : PersonAskView
}

/** Result of checking a suggested contact name against existing contacts and own name. */
internal sealed interface SuggestedContactName {
    data class Valid(val label: String) : SuggestedContactName
    data class Conflict(val existingContactName: String) : SuggestedContactName
    object OwnNameClash : SuggestedContactName
    object None : SuggestedContactName
}

internal data class AskingSheetContent(
    val targetName: String,
    val targetSigns: String,
    val titleDescription: String,
    val body1: String,
    val body2: String,
    val askButton: String,
    val cancelButton: String,
)

internal data class RequestSheetContent(
    val row: NearbyAskRow,
    val name: String,
    val signs: String,
    val titleDescription: String,
    val intro: String,
    val quoteText: String?,
    val quoteTimeLine: String?,
    val contactWarning: String?,
    val cardText: String,
    val statusText: String?,
    val canAnswer: Boolean,
    val canDismiss: Boolean,
    val canOpenChat: Boolean,
)

internal data class AgreedSheetContent(
    val row: NearbyAskRow,
    val title: String,
    val body: String,
    val initialName: String,
    val conflictWarning: String?,
    val nameLabel: String,
    val openChatButton: String,
    val laterButton: String,
)

internal object NearbyAskModel {
    const val NOTIFICATION_INTERVAL_MS = 10L * 60 * 1000

    /** Parse a single node event JSON object, or null if not an Ask-to-chat event. */
    fun parseEvent(event: JSONObject?): NearbyAskEvent? {
        if (event == null) return null
        val type = event.optString("event")
        val details = event.optJSONObject("details") ?: event
        return when (type) {
            "nearby_asks_changed" -> NearbyAskEvent.Changed(details.optLong("revision", 0).coerceAtLeast(0))
            "nearby_ask_received" -> {
                val id = details.optString("id").takeIf { it.isNotEmpty() }?.take(256) ?: return null
                NearbyAskEvent.Received(
                    id = id,
                    name = NearbySafe.name(details.optString("name"), ""),
                    signs = NearbySafe.signs(details.optString("signs")),
                )
            }
            "nearby_ask_agreed" -> {
                val id = details.optString("id").takeIf { it.isNotEmpty() }?.take(256) ?: return null
                val contact = details.optString("contact").takeIf { it.isNotEmpty() }?.take(256) ?: return null
                val publicKey = details.optString("public_key").takeIf { it.isNotEmpty() }?.take(256) ?: return null
                val cardName = if (details.has("card_name") && !details.isNull("card_name"))
                    Contacts.label(details.optString("card_name")) else null
                NearbyAskEvent.Agreed(
                    id = id,
                    contact = contact,
                    publicKey = publicKey,
                    cardName = cardName,
                    name = NearbySafe.name(details.optString("name"), ""),
                    signs = NearbySafe.signs(details.optString("signs")),
                )
            }
            else -> null
        }
    }

    /**
     * Pick the most relevant row for [author] on the person sheet:
     * agreed > asked / yes_sent > no_answer / yes_sent-expired.
     * Incoming `waiting` returns null here so tapping "Ask to chat" acts as yes (contract D1).
     * Incoming `not_now` or plain `expired` returns null (hidden; a fresh ask is allowed).
     */
    fun rowForAuthor(asks: List<NearbyAskRow>, author: String, wasYesSentIds: Set<String> = emptySet()): NearbyAskRow? {
        val matching = asks.filter { it.author == author }.filter { row ->
            when {
                row.state == NearbyAskState.AGREED || row.state == NearbyAskState.NO_ROOM -> true
                row.direction == NearbyAskDirection.OUT -> true
                row.state == NearbyAskState.YES_SENT -> true
                row.state == NearbyAskState.EXPIRED && (row.wasYesSent || row.id in wasYesSentIds) -> true
                else -> false
            }
        }
        if (matching.isEmpty()) return null
        fun rank(r: NearbyAskRow): Int = when (r.state) {
            NearbyAskState.AGREED, NearbyAskState.NO_ROOM -> 4
            NearbyAskState.ASKED, NearbyAskState.YES_SENT -> 3
            NearbyAskState.NO_ANSWER, NearbyAskState.EXPIRED -> 2
            else -> 1
        }
        return matching.maxWithOrNull(compareBy<NearbyAskRow> { rank(it) }.thenBy { it.askedAtMs })
    }

    /** Exact state text for a single ask row (contract "States and texts (part F)"). */
    fun stateText(row: NearbyAskRow, texts: NearbyTexts, wasYesSentIds: Set<String> = emptySet()): String? {
        val fallback = texts.text(NearbyMsg.SOMEONE)
        val shownName = NearbySafe.wrapped(row.displayName(fallback))
        if (row.state == NearbyAskState.NO_ROOM) return texts.text(NearbyMsg.ASK_NO_ROOM, shownName)
        return when (row.direction) {
            NearbyAskDirection.OUT -> when (row.state) {
                NearbyAskState.ASKED -> texts.text(NearbyMsg.ASK_STATE_ASKED)
                NearbyAskState.AGREED -> texts.text(NearbyMsg.ASK_AGREED_TITLE, shownName)
                NearbyAskState.NO_ANSWER -> texts.text(
                    if (row.dayEnded) NearbyMsg.ASK_STATE_DAY_ENDED else NearbyMsg.ASK_STATE_NO_ANSWER
                )
                else -> null
            }
            NearbyAskDirection.IN -> when (row.state) {
                NearbyAskState.WAITING -> texts.text(NearbyMsg.ASK_REQUEST_TITLE, shownName, row.signs)
                NearbyAskState.YES_SENT -> texts.text(NearbyMsg.ASK_WAITING_FINISH, shownName)
                NearbyAskState.AGREED -> texts.text(NearbyMsg.ASK_AGREED_TITLE, shownName)
                NearbyAskState.NOT_NOW -> null
                NearbyAskState.EXPIRED -> if (row.wasYesSent || row.id in wasYesSentIds)
                    texts.text(NearbyMsg.ASK_DID_NOT_FINISH, shownName) else null
                else -> null
            }
        }
    }

    /** What the person sheet displays for Ask to chat. */
    fun personAskView(
        asksSupported: Boolean,
        asksAllowed: Boolean,
        author: String,
        asks: List<NearbyAskRow>,
        texts: NearbyTexts,
        wasYesSentIds: Set<String> = emptySet(),
    ): PersonAskView {
        if (!asksSupported) return PersonAskView.Hidden
        val row = rowForAuthor(asks, author, wasYesSentIds)
        if (row != null) {
            val label = stateText(row, texts, wasYesSentIds)
            if (label != null) {
                return PersonAskView.Status(
                    text = label,
                    row = row,
                    canOpenChat = row.state == NearbyAskState.AGREED && !row.contact.isNullOrEmpty(),
                    canDismiss = row.state == NearbyAskState.NO_ANSWER ||
                        (row.state == NearbyAskState.EXPIRED && (row.wasYesSent || row.id in wasYesSentIds)),
                )
            }
        }
        return if (asksAllowed) PersonAskView.CanAsk else PersonAskView.AsksOff
    }

    /** The asking sheet's exact texts (contract & design part F). */
    fun askingSheet(targetName: String, targetSigns: String, ownName: String, texts: NearbyTexts): AskingSheetContent {
        val fallback = texts.text(NearbyMsg.SOMEONE)
        val shownTarget = NearbySafe.askName(targetName, fallback)
        val shownSigns = NearbySafe.signs(targetSigns)
        val shownOwn = NearbySafe.wrapped(NearbySafe.name(ownName, fallback))
        return AskingSheetContent(
            targetName = shownTarget,
            targetSigns = shownSigns,
            titleDescription = texts.text(NearbyMsg.ASK_TITLE, shownTarget, shownSigns),
            body1 = texts.text(NearbyMsg.ASK_BODY_1, shownOwn),
            body2 = texts.text(NearbyMsg.ASK_BODY_2),
            askButton = texts.text(NearbyMsg.ASK_BUTTON),
            cancelButton = texts.text(NearbyMsg.CANCEL),
        )
    }

    /** The incoming request sheet's exact texts (contract & design part F). */
    fun requestSheet(
        row: NearbyAskRow,
        ownCardName: String?,
        quoteText: String?,
        quoteTimeMs: Long?,
        contactNames: List<String>,
        clock: NearbyClock,
        texts: NearbyTexts,
        wasYesSentIds: Set<String> = emptySet(),
    ): RequestSheetContent {
        val fallback = texts.text(NearbyMsg.SOMEONE)
        val shownName = row.displayName(fallback)
        val shownSigns = row.signs
        val cleanOwn = ownCardName?.let { Contacts.label(it) }
        val cardText = if (!cleanOwn.isNullOrEmpty())
            texts.text(NearbyMsg.ASK_REQUEST_CARD_NAMED, NearbySafe.wrapped(cleanOwn))
        else texts.text(NearbyMsg.ASK_REQUEST_CARD_UNNAMED)
        val cleanQuote = quoteText?.let { NearbySafe.text(it) }?.takeIf { it.isNotEmpty() }
        val quoteTimeLine = if (cleanQuote != null && quoteTimeMs != null && quoteTimeMs > 0)
            texts.text(NearbyMsg.ASK_WROTE_AT, clock.time(quoteTimeMs)) else null
        val warning = NearbyModel.contactWarning(shownName, contactNames, texts)
        val statusText = when (row.state) {
            NearbyAskState.WAITING -> null
            else -> stateText(row, texts, wasYesSentIds)
        }
        return RequestSheetContent(
            row = row,
            name = shownName,
            signs = shownSigns,
            titleDescription = texts.text(NearbyMsg.ASK_REQUEST_TITLE, shownName, shownSigns),
            intro = texts.text(NearbyMsg.ASK_REQUEST_INTRO),
            quoteText = cleanQuote,
            quoteTimeLine = quoteTimeLine,
            contactWarning = warning,
            cardText = cardText,
            statusText = statusText,
            canAnswer = row.direction == NearbyAskDirection.IN && row.state == NearbyAskState.WAITING,
            canDismiss = row.state == NearbyAskState.EXPIRED && (row.wasYesSent || row.id in wasYesSentIds),
            canOpenChat = row.state == NearbyAskState.AGREED && !row.contact.isNullOrEmpty(),
        )
    }

    /**
     * Suggest a contact name for an agreed ask, using the Nearby name (or card name fallback),
     * rejecting fake-signs names and running the existing look-alike check against contacts and own name.
     */
    fun suggestContactName(
        row: NearbyAskRow,
        existingContactKeys: List<String>,
        existingContactNames: Map<String, String>,
        ownCardName: String?,
    ): SuggestedContactName {
        val publicKey = row.publicKey.orEmpty()
        val rawCandidate = row.name.takeIf { it.isNotBlank() && !NearbySafe.nameEndsWithSigns(it) }
            ?: row.cardName?.takeIf { it.isNotBlank() && !NearbySafe.nameEndsWithSigns(it) }
            ?: return SuggestedContactName.None
        val label = Contacts.label(rawCandidate) ?: return SuggestedContactName.None
        val conflictKey = Contacts.similar(existingContactKeys, existingContactNames, publicKey, label)
        if (conflictKey != null) {
            val conflictName = existingContactNames[conflictKey].orEmpty()
            return SuggestedContactName.Conflict(conflictName)
        }
        if (!ownCardName.isNullOrBlank() && Contacts.looksSame(label, ownCardName)) {
            return SuggestedContactName.OwnNameClash
        }
        return SuggestedContactName.Valid(label)
    }

    /** Validate a typed contact name in the Agreed sheet before saving. */
    fun checkTypedContactName(
        typed: String,
        publicKey: String,
        existingSavedName: String?,
        existingContactKeys: List<String>,
        existingContactNames: Map<String, String>,
        ownCardName: String?,
        texts: NearbyTexts,
    ): Pair<String?, String?> {
        val label = Contacts.label(typed) ?: return null to null
        val conflictKey = Contacts.similar(existingContactKeys, existingContactNames, publicKey, label)
        if (conflictKey != null) {
            val existing = existingContactNames[conflictKey].orEmpty()
            return null to texts.text(NearbyMsg.ASK_NAME_CONFLICT, NearbySafe.wrapped(existing))
        }
        if (label != existingSavedName && !ownCardName.isNullOrBlank() && Contacts.looksSame(label, ownCardName)) {
            return null to texts.text(NearbyMsg.ASK_NAME_OWN_CLASH)
        }
        return label to null
    }

    /** Fill `contact`, `public_key` and `card_name` on a saved agreed row whose node row no longer carries them. */
    fun withRememberedCard(row: NearbyAskRow, contact: String?, publicKey: String?, cardName: String?): NearbyAskRow {
        if (row.state != NearbyAskState.AGREED) return row
        if (!row.contact.isNullOrEmpty() && !row.publicKey.isNullOrEmpty()) return row
        if (contact.isNullOrEmpty() || publicKey.isNullOrEmpty()) return row
        return row.copy(
            contact = row.contact?.takeIf { it.isNotEmpty() } ?: contact,
            publicKey = row.publicKey?.takeIf { it.isNotEmpty() } ?: publicKey,
            cardName = row.cardName ?: cardName,
        )
    }

    /** The Agreed sheet's exact texts (contract & design part F). */
    fun agreedSheet(
        row: NearbyAskRow,
        savedName: String?,
        existingContactKeys: List<String>,
        existingContactNames: Map<String, String>,
        ownCardName: String?,
        texts: NearbyTexts,
    ): AgreedSheetContent {
        val fallback = texts.text(NearbyMsg.SOMEONE)
        val shownName = savedName?.takeIf { it.isNotBlank() } ?: row.displayName(fallback)
        val (initialName, warning) = if (!savedName.isNullOrBlank()) {
            savedName to null
        } else when (val suggested = suggestContactName(row, existingContactKeys, existingContactNames, ownCardName)) {
            is SuggestedContactName.Valid -> suggested.label to null
            is SuggestedContactName.Conflict -> "" to texts.text(
                NearbyMsg.ASK_NAME_CONFLICT, NearbySafe.wrapped(suggested.existingContactName)
            )
            SuggestedContactName.OwnNameClash -> "" to texts.text(NearbyMsg.ASK_NAME_OWN_CLASH)
            SuggestedContactName.None -> "" to null
        }
        return AgreedSheetContent(
            row = row,
            title = texts.text(NearbyMsg.ASK_AGREED_TITLE, NearbySafe.wrapped(shownName)),
            body = texts.text(NearbyMsg.ASK_AGREED_BODY),
            initialName = initialName,
            conflictWarning = warning,
            nameLabel = texts.text(NearbyMsg.ASK_NAME_LABEL),
            openChatButton = texts.text(NearbyMsg.ASK_OPEN_CHAT),
            laterButton = texts.text(NearbyMsg.ASK_LATER),
        )
    }

    /** Error message for Ask to chat failures (contract "Errors"). */
    fun askErrorText(error: NearbyError, texts: NearbyTexts): String = when (error) {
        NearbyError.ASK_AGAIN -> texts.text(NearbyMsg.ASK_ERROR_AGAIN)
        NearbyError.ASK_TOO_MANY -> texts.text(NearbyMsg.ASK_ERROR_TOO_MANY)
        NearbyError.ASK_FULL -> texts.text(NearbyMsg.ASK_ERROR_FULL)
        NearbyError.ASK_OFF -> texts.text(NearbyMsg.ASK_ERROR_OFF)
        NearbyError.ASK_CONTACTS_FULL -> texts.text(NearbyMsg.ASK_ERROR_CONTACTS_FULL)
        NearbyError.BAD_NAME -> texts.text(NearbyMsg.ASK_ERROR_BAD_NAME)
        NearbyError.NOT_SAVED -> texts.text(NearbyMsg.ASK_NOT_SAVED)
        NearbyError.CLOCK -> texts.text(NearbyMsg.CLOCK_STRIP)
        NearbyError.OFF -> texts.text(NearbyMsg.UNAVAILABLE)
        NearbyError.BLOCK_FULL -> texts.text(NearbyMsg.BLOCK_FULL)
        else -> texts.text(NearbyMsg.TRY_AGAIN)
    }

    /**
     * The row an open sheet shows now: the one with its [id], else the newest one of the same [author]
     * (a row replaced under an open sheet never ends in "not found"). Null when the author has none.
     */
    fun rowForSheet(asks: List<NearbyAskRow>, id: String, author: String): NearbyAskRow? =
        asks.firstOrNull { it.id == id } ?: asks.filter { it.author == author }.maxByOrNull { it.askedAtMs }

    /** Incoming rows still waiting for an answer. */
    fun waitingRequests(asks: List<NearbyAskRow>): List<NearbyAskRow> =
        asks.filter { it.direction == NearbyAskDirection.IN && it.state == NearbyAskState.WAITING }

    /**
     * Rows to show in the Requests review sheet from Chats:
     * incoming `waiting`, incoming `yes_sent`, incoming `yes_sent` that expired, and unseen `agreed` rows.
     */
    fun reviewRows(
        asks: List<NearbyAskRow>,
        wasYesSentIds: Set<String> = emptySet(),
        seenAgreedIds: Set<String> = emptySet(),
    ): List<NearbyAskRow> = asks.filter { row ->
        when {
            row.direction == NearbyAskDirection.IN && row.state == NearbyAskState.WAITING -> true
            row.direction == NearbyAskDirection.IN && row.state == NearbyAskState.YES_SENT -> true
            row.direction == NearbyAskDirection.IN && row.state == NearbyAskState.EXPIRED &&
                (row.wasYesSent || row.id in wasYesSentIds) -> true
            row.state == NearbyAskState.AGREED && row.id !in seenAgreedIds -> true
            row.state == NearbyAskState.NO_ROOM -> true
            else -> false
        }
    }

    /** Whether a screen or background poll should fetch `nearby_asks` now. */
    fun shouldRefresh(
        loadedRevision: Long,
        eventRevision: Long,
        lastFetchMs: Long,
        nowMs: Long,
        pollMs: Long,
        force: Boolean = false,
    ): Boolean {
        if (force) return true
        if (loadedRevision < 0) return true
        if (eventRevision >= 0 && eventRevision != loadedRevision) return true
        return lastFetchMs <= 0 || nowMs - lastFetchMs < 0 || nowMs - lastFetchMs >= pollMs
    }

    /**
     * Whether the silent request notification may post now (owner question 1):
     * silent, no name, even when Nearby channel notifications are off, at most one every 10 minutes.
     * Never posts when Nearby or asks are off, when nothing is waiting, or while the review sheet is open.
     */
    fun mayNotifyAsk(
        nearbyOn: Boolean,
        asksAllowed: Boolean,
        waiting: Int,
        reviewOpen: Boolean,
        lastNotifiedMs: Long,
        nowMs: Long,
    ): Boolean = nearbyOn && asksAllowed && waiting > 0 && !reviewOpen &&
        (lastNotifiedMs <= 0L || nowMs - lastNotifiedMs < 0 || nowMs - lastNotifiedMs >= NOTIFICATION_INTERVAL_MS)
}

/**
 * Storage and node bridge used by [NearbyAskSaver]. Pure interface so JVM tests verify exact order,
 * restart recovery, double events, busy/failing nodes, and look-alike handling without Android.
 */
internal interface NearbyContactStore {
    fun savedContactKeys(): List<String>
    fun addContact(publicKey: String, done: (Boolean) -> Unit)
    fun contactNames(): Map<String, String>
    fun ownName(): String?
    fun saveContactName(publicKey: String, name: String): Boolean
    fun markMetInNearby(publicKey: String, contactId: String): Boolean
    /** Keep the agreed row's contact fields for screens opened after the node clears them on save. */
    fun rememberAsk(id: String, contact: String, publicKey: String, cardName: String?) {}
    fun askSaved(id: String, done: (Boolean) -> Unit)
}

internal enum class NearbyAskSaveStatus {
    SAVED,
    ALREADY_IN_PROGRESS_OR_DONE,
    NOT_NEEDED,
    FAILED_ADD_CONTACT,
    FAILED_SAVE_CONTACT,
    FAILED_ACK_SAVED,
}

/**
 * Saves contacts from agreed Nearby asks in the exact contract order:
 * 1. `addContact(publicKey)` (only if not already in saved contacts),
 * 2. set suggested name (never over a name the owner gave, and only if look-alike check passes),
 * 3. mark "You met in Nearby" (for newly added contacts),
 * 4. call `nearby_ask_saved(id)`.
 *
 * Thread-safe: concurrent events and polls for the same ask id run strictly once. If a step fails,
 * the id leaves [inFlight] (and is not added to [completed]) so a later poll or restart retries it.
 */
internal class NearbyAskSaver(private val store: NearbyContactStore) {
    private val lock = Any()
    private val inFlight = mutableSetOf<String>()
    private val completed = mutableSetOf<String>()

    fun clear() = synchronized(lock) {
        inFlight.clear()
        completed.clear()
    }

    fun isCompleted(id: String): Boolean = synchronized(lock) { id in completed }

    /** Save every agreed row with `contact_saved == false`. */
    fun saveAllUnsaved(asks: List<NearbyAskRow>, onEach: (String, NearbyAskSaveStatus) -> Unit = { _, _ -> }) {
        for (row in asks) {
            if (row.state == NearbyAskState.AGREED && !row.contactSaved) {
                saveIfNeeded(row) { onEach(row.id, it) }
            }
        }
    }

    fun saveIfNeeded(row: NearbyAskRow, onDone: (NearbyAskSaveStatus) -> Unit = {}) {
        if (row.state != NearbyAskState.AGREED || row.contactSaved) {
            onDone(NearbyAskSaveStatus.NOT_NEEDED)
            return
        }
        val publicKey = row.publicKey?.takeIf { it.isNotEmpty() }
        val contact = row.contact?.takeIf { it.isNotEmpty() }
        if (publicKey == null || contact == null) {
            onDone(NearbyAskSaveStatus.NOT_NEEDED)
            return
        }
        val acquired = synchronized(lock) {
            if (row.id in completed || row.id in inFlight) false
            else { inFlight += row.id; true }
        }
        if (!acquired) {
            onDone(NearbyAskSaveStatus.ALREADY_IN_PROGRESS_OR_DONE)
            return
        }

        val existingKeys = store.savedContactKeys()
        val alreadyContact = publicKey in existingKeys

        fun afterAdded(addedNew: Boolean) {
            // Never overwrite a name the owner already gave.
            val currentNames = store.contactNames()
            val allKeys = if (publicKey in existingKeys) existingKeys else existingKeys + publicKey
            if (currentNames[publicKey].isNullOrBlank()) {
                val suggested = NearbyAskModel.suggestContactName(row, allKeys, currentNames, store.ownName())
                if (suggested is SuggestedContactName.Valid) {
                    val savedName = runCatching { store.saveContactName(publicKey, suggested.label) }.getOrDefault(false)
                    if (!savedName) {
                        synchronized(lock) { inFlight -= row.id }
                        onDone(NearbyAskSaveStatus.FAILED_SAVE_CONTACT)
                        return
                    }
                }
            }
            // Always mark (idempotent): a crash after adding the contact and before this mark
            // must not lose "You met in Nearby" when the next start retries the row.
            val marked = runCatching { store.markMetInNearby(publicKey, contact) }.getOrDefault(false)
            if (!marked) {
                synchronized(lock) { inFlight -= row.id }
                onDone(NearbyAskSaveStatus.FAILED_SAVE_CONTACT)
                return
            }
            // The node drops contact/public_key/card_name once it is acked; keep them for the agreed sheet.
            runCatching { store.rememberAsk(row.id, contact, publicKey, row.cardName) }
            store.askSaved(row.id) { ackOk ->
                synchronized(lock) {
                    inFlight -= row.id
                    if (ackOk) completed += row.id
                }
                onDone(if (ackOk) NearbyAskSaveStatus.SAVED else NearbyAskSaveStatus.FAILED_ACK_SAVED)
            }
        }

        if (alreadyContact) {
            // Already in saved contacts (e.g. crash before nearby_ask_saved, or existing contact):
            // do not call addContact twice; still ensure nearby_ask_saved completes.
            afterAdded(addedNew = false)
        } else {
            store.addContact(publicKey) { addOk ->
                if (!addOk) {
                    synchronized(lock) { inFlight -= row.id }
                    onDone(NearbyAskSaveStatus.FAILED_ADD_CONTACT)
                } else {
                    afterAdded(addedNew = true)
                }
            }
        }
    }
}
