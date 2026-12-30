package org.estudely.pathweft

import org.json.JSONObject
import java.time.Instant
import java.time.format.DateTimeFormatter
import java.util.Locale

/*
 * What the Nearby channel shows (docs/nearby-design.md section F, docs/nearby-node-contract.md).
 * Pure: no Android types, so NearbyModelTest checks every state and text on the JVM.
 * Names and texts come from strangers: every one is cleaned here (length, line breaks, invisible
 * and direction-changing characters removed, see FeedText) and is only ever shown as plain text.
 * Nothing here logs a name, a text or an author id.
 */

/** Every text of Nearby. The Android side reads them from `res/values/nearby.xml` ("nearby_" + lower case). */
internal enum class NearbyMsg {
    TITLE, PUBLIC, WRITE_TO_EVERYONE, OFF, OFF_TEXT, OPEN_NETWORK, UNAVAILABLE,
    NOBODY_TITLE, NOBODY_BOTH, NOBODY_BLUETOOTH, NOBODY_WIFI, NOBODY_VERSION, NOTHING_TITLE, ONLY_OLDER_TITLE,
    ONLY_OLDER_TEXT, BEFORE_YOU_WRITE, EVERYONE_CAN_READ, YOUR_NAME, NAME_HINT, NAME_HELP, RULE_1, RULE_2, RULE_3,
    RULE_4, DISAPPEAR, TERMS_OF_USE, AGREE_AND_WRITE, NOT_NOW, BAD_NAME_SHORT, BAD_NAME_RESERVED, CHANGE_NAME, SAVE,
    PASSED_ON, WAITING_NEARBY, TIME_AND_STATE, CLOCK_STRIP, BUSY_STRIP, NEW_DAY, NOT_THE_SAME, PERSON_INTRO, BLOCK,
    UNBLOCK, REPORT, COPY, CANCEL, BLOCK_TITLE, BLOCK_TEXT_1, BLOCK_TEXT_2, REPORT_TITLE, REPORT_INTRO, REPORT_HINT,
    REPORT_HELP, SEND_REPORT, REPORT_AND_BLOCK, REPORT_SENT, REPORT_SAVED, SETTINGS_TITLE, NAME_TODAY, NAME_NOT_SET,
    REPORT_INTRO_MAIL, COPIED, BLOCK_NOT_SAVED, UNBLOCK_NOT_SAVED,
    NOTIFICATIONS, NOTIFICATIONS_OFF, NOTIFICATIONS_ON, BLOCKED, BLOCKED_NONE, RULES, RULES_SUB, PASSING_ON,
    STAY_6H, COMPOSER_HINT, SEND_BUTTON, SOMEONE, TRY_AGAIN, BAD_TEXT, MESSAGE_DESCRIPTION, OPEN_PERSON,
    NOTIFICATION_TITLE, NOTIFICATION_CHANNEL, NEW_MANY, MAY_NOT_CONTACT, LOADING, ON_HINT, OFF_HINT,
    ASK_TO_CHAT, ASK_TITLE, ASK_BODY_1, ASK_BODY_2, ASK_BUTTON, ASK_STATE_ASKED, ASK_STATE_NO_ANSWER,
    ASK_STATE_DAY_ENDED, ASK_ERROR_AGAIN, ASK_ERROR_TOO_MANY, ASK_ERROR_FULL, BLOCK_FULL, ASK_REQUEST_TITLE,
    ASK_REQUEST_INTRO, ASK_WROTE_AT, ASK_REQUEST_CARD_NAMED, ASK_REQUEST_CARD_UNNAMED, ASK_YES,
    ASK_WAITING_FINISH, ASK_DID_NOT_FINISH, ASK_AGREED_TITLE, ASK_AGREED_BODY, ASK_NAME_LABEL,
    ASK_OPEN_CHAT, ASK_LATER, ASK_NAME_CONFLICT, ASK_NAME_OWN_CLASH, ASK_LIST_TITLE, ASK_LIST_EMPTY,
    ASK_DISMISS, ASKS_ALLOWED, ASKS_ALLOWED_ON, ASKS_ALLOWED_OFF, ASKS_OFF_NOTE, ASK_NOTIFICATION_TITLE,
    ASK_NOTIFICATION_CHANNEL, ASK_REPORT_TITLE, ASK_REPORT_INTRO, ASK_REPORT_INTRO_MAIL, ASK_REPORT_HELP,
    ASK_CONTINUE, ASK_STATE_ON, ASK_STATE_OFF, ASK_ERROR_OFF, ASK_ERROR_CONTACTS_FULL,
    ASK_ERROR_BAD_NAME, ASK_NOT_SAVED, ASK_NO_ROOM, ASK_NEARBY_SETTINGS,
}

/** The texts with a number in them: the form follows the number. */
internal enum class NearbyPlural { DEVICES_CONNECTED, DEVICES_FIRST, SEND_AGAIN, BLOCKED_NAMES }

internal interface NearbyTexts {
    fun text(id: NearbyMsg, vararg args: Any): String
    fun plural(id: NearbyPlural, count: Int, vararg args: Any): String
}

/** The exact `error` texts of the node contract, and what the screens do with each. */
internal enum class NearbyError {
    OFF, BAD_NAME, RESERVED_NAME, BAD_TEXT, TOO_FAST, CLOCK, NO_NAME, UNKNOWN_MESSAGE,
    ASK_UNKNOWN, ASK_OWN, ASK_BLOCKED, ASK_AGAIN, ASK_TOO_MANY, ASK_FULL, ASK_NOT_FOUND, ASK_WRONG_STATE,
    ASK_OFF, ASK_CONTACTS_FULL, BLOCK_FULL,
    /** A block or unblock that holds but could not be written yet. */
    NOT_SAVED, OTHER;

    companion object {
        /** Matches exact error text or the contract's error prefix (`startsWith`). */
        fun of(error: String): NearbyError = when {
            error.startsWith("nearby_ask_wrong_state") -> ASK_WRONG_STATE
            error.startsWith("nearby_ask_off") -> ASK_OFF
            error.startsWith("nearby_ask_contacts_full") -> ASK_CONTACTS_FULL
            error.startsWith("nearby_ask_not_found") -> ASK_NOT_FOUND
            error.startsWith("nearby_ask_too_many") -> ASK_TOO_MANY
            error.startsWith("nearby_ask_unknown") -> ASK_UNKNOWN
            error.startsWith("nearby_ask_blocked") -> ASK_BLOCKED
            error.startsWith("nearby_ask_again") -> ASK_AGAIN
            error.startsWith("nearby_ask_full") -> ASK_FULL
            error.startsWith("nearby_ask_own") -> ASK_OWN
            error.startsWith("Block list is full") || error.startsWith("nearby_block_full") || error.contains("BlockListFull") -> BLOCK_FULL
            error.startsWith("nearby_reserved_name") -> RESERVED_NAME
            error.startsWith("nearby_bad_name") -> BAD_NAME
            error.startsWith("nearby_bad_text") -> BAD_TEXT
            error.startsWith("nearby_too_fast") -> TOO_FAST
            error.startsWith("nearby_no_name") -> NO_NAME
            error.startsWith("nearby_unknown") -> UNKNOWN_MESSAGE
            error.startsWith("nearby_clock") -> CLOCK
            error.startsWith("nearby_off") -> OFF
            error.startsWith("nearby_not_saved") -> NOT_SAVED
            else -> OTHER
        }
    }
}

/** The `latest` of `nearby_status`: who wrote last and what, for the row in Chats. */
internal data class NearbyLatest(val name: String, val text: String)

/** The result of `nearby_status` (see the contract). [name] is null before the first message. */
internal data class NearbyStatus(
    val name: String?,
    val signs: String,
    val nameDayChanged: Boolean,
    val devices: Int,
    val oldDevices: Int,
    val unread: Int,
    val clockOk: Boolean,
    val busy: Boolean,
    /** `next_send_ms`: how long to wait before the next own message, in ms. A duration, not a clock time. */
    val nextSendWaitMs: Long,
    val latest: NearbyLatest?,
    /** `asks_allowed`: the switch "Let people ask to chat" (on by default, D-122). */
    val asksAllowed: Boolean = true,
    /** `asks_waiting`: incoming requests in `waiting`, for the line in Chats. */
    val asksWaiting: Int = 0,
    /** True when the node reported `asks_allowed`; false for an older node that does not know Ask to chat. */
    val asksSupported: Boolean = true,
) {
    companion object {
        /** Null when the reply says nothing usable, so the row in Chats is not shown on a guess. */
        fun parse(result: JSONObject?): NearbyStatus? {
            if (result == null || !result.has("on")) return null
            val latest = result.optJSONObject("latest")?.let {
                NearbyLatest(NearbySafe.name(it.optString("name"), ""), NearbySafe.text(it.optString("text")))
            }
            val asksSupported = result.has("asks_allowed")
            return NearbyStatus(
                name = if (result.isNull("name")) null else NearbySafe.name(result.optString("name"), "").takeIf { it.isNotEmpty() },
                signs = NearbySafe.signs(result.optString("signs")),
                nameDayChanged = result.optBoolean("name_day_changed"),
                devices = result.optInt("devices", 0).coerceIn(0, 100_000),
                oldDevices = result.optInt("old_devices", 0).coerceIn(0, 100_000),
                unread = result.optInt("unread", 0).coerceIn(0, 1_000_000),
                clockOk = result.optBoolean("clock_ok", true),
                busy = result.optBoolean("busy"),
                nextSendWaitMs = result.optLong("next_send_ms", 0).coerceAtLeast(0),
                latest = latest,
                asksAllowed = if (asksSupported) result.optBoolean("asks_allowed", true) else false,
                asksWaiting = if (asksSupported) result.optInt("asks_waiting", 0).coerceIn(0, 1_000) else 0,
                asksSupported = asksSupported,
            )
        }
    }
}

/** One message of `nearby_read`: `state` is "waiting"/"passed_on" for own messages, otherwise null. */
internal data class NearbyMessage(
    val id: String,
    val seq: Long,
    val author: String,
    val name: String,
    val signs: String,
    val text: String,
    val writtenAtMs: Long?,
    val ageMs: Long,
    val own: Boolean,
    val state: String?,
    val sameNameBeforeMs: Long?,
) {
    companion object {
        fun parse(row: JSONObject?): NearbyMessage? {
            if (row == null) return null
            val id = row.optString("id")
            val author = row.optString("author")
            if (id.isEmpty() || author.isEmpty() || !row.has("seq")) return null
            val written = if (row.has("written_at_ms") && !row.isNull("written_at_ms")) row.optLong("written_at_ms").takeIf { it > 0 } else null
            val same = if (row.has("same_name_before_ms") && !row.isNull("same_name_before_ms")) row.optLong("same_name_before_ms").takeIf { it > 0 } else null
            val state = row.optString("state").takeIf { it == "waiting" || it == "passed_on" }
            return NearbyMessage(
                id = id.take(256), seq = row.optLong("seq").coerceAtLeast(0), author = author.take(256),
                name = NearbySafe.name(row.optString("name"), ""), signs = NearbySafe.signs(row.optString("signs")),
                text = NearbySafe.text(row.optString("text")), writtenAtMs = written,
                ageMs = row.optLong("age_ms", 0).coerceIn(0, 7L * 24 * 3600 * 1000),
                own = row.optBoolean("own"), state = state, sameNameBeforeMs = same,
            )
        }

        fun parsePage(result: JSONObject?): Pair<List<NearbyMessage>, Long>? {
            if (result == null) return null
            val rows = result.optJSONArray("messages") ?: return null
            val messages = (0 until rows.length()).mapNotNull { parse(rows.optJSONObject(it)) }
            val last = if (result.has("last_seq") && !result.isNull("last_seq")) result.optLong("last_seq")
                else messages.maxOfOrNull { it.seq } ?: 0
            return messages to last.coerceAtLeast(0)
        }
    }
}

/** Who is blocked, also from earlier days: an author, with the name and signs they wrote under. */
internal data class NearbyBlocked(val author: String, val name: String, val signs: String) {
    companion object {
        fun parseList(result: JSONObject?): List<NearbyBlocked> {
            val rows = result?.optJSONArray("authors") ?: return emptyList()
            return (0 until rows.length()).mapNotNull { index ->
                val row = rows.optJSONObject(index) ?: return@mapNotNull null
                val author = row.optString("author").takeIf { it.isNotEmpty() } ?: return@mapNotNull null
                NearbyBlocked(author.take(256), NearbySafe.name(row.optString("name"), ""),
                    NearbySafe.signs(row.optString("signs")))
            }
        }
    }
}

/**
 * Exactly what a report may contain (`nearby_report_text`): the message, its name and time.
 * [toMailText] is the content the mail report opens with until the in-app report is connected.
 */
internal data class NearbyReport(
    val id: String, val name: String, val signs: String, val text: String, val writtenAtMs: Long?,
) {
    fun toMailText(extra: String, timeText: String): String {
        val whenLine = writtenAtMs?.let { timeText }
        return listOfNotNull(
            "Name: ${name.ifEmpty { "Someone" }} $signs".trim(),
            whenLine?.let { "Time: $it" },
            "Message:\n$text",
            NearbySafe.text(extra).takeIf { it.isNotEmpty() }?.let { "What is wrong:\n$it" },
        ).joinToString("\n\n")
    }

    companion object {
        fun parse(result: JSONObject?, id: String = ""): NearbyReport? {
            if (result == null) return null
            val written = if (result.has("written_at_ms") && !result.isNull("written_at_ms"))
                result.optLong("written_at_ms").takeIf { it > 0 } else null
            return NearbyReport(
                id = (result.optString("id").ifEmpty { id }).take(256), name = NearbySafe.name(result.optString("name"), ""),
                signs = NearbySafe.signs(result.optString("signs")), text = NearbySafe.text(result.optString("text")),
                writtenAtMs = written,
            )
        }
    }
}

/** Cleaning for everything that comes from strangers: plain text only, bounded, no invisible or direction tricks. */
internal object NearbySafe {
    const val MAX_NAME_CHARS = 20
    const val MAX_TEXT_CHARS = 1024
    const val MAX_LINES = 8

    /**
     * Second layer, on top of FeedText's set. Names also drop joiners, variation selectors, combining
     * grapheme joiner, Mongolian vowels and the tag block; message texts also drop the unassigned and
     * interlinear/object-replacement marks. Emoji (with ZWJ), Persian and Hindi are not in either set.
     */
    private fun droppedName(code: Int): Boolean =
        code == 0x200C || code == 0x200D || code == 0xFE0E || code == 0xFE0F || code == 0x034F ||
            code in 0x180B..0x180F || code in 0xE0000..0xE0FFF

    private fun droppedText(code: Int): Boolean =
        code == 0x2065 || code in 0x206A..0x206F || code in 0xFFF9..0xFFFB

    private fun drop(value: String, which: (Int) -> Boolean): String {
        val out = StringBuilder(value.length)
        var index = 0
        while (index < value.length) {
            val code = value.codePointAt(index)
            if (!which(code)) out.appendCodePoint(code)
            index += Character.charCount(code)
        }
        return out.toString()
    }

    /** A name as one line: invisible and control characters gone (FeedText), at most 20 characters. */
    fun name(value: String?, fallback: String): String =
        drop(FeedText.clean(value.orEmpty(), MAX_NAME_CHARS), ::droppedName).takeIf { it.isNotEmpty() } ?: fallback

    /** A name from an Ask row: cleaned, and any name ending in fake signs falls back to [fallback]. */
    fun askName(value: String?, fallback: String): String {
        val cleaned = name(value, fallback)
        return if (nameEndsWithSigns(cleaned)) fallback else cleaned
    }

    /** Message text: lines kept (at most 8), invisible and control characters gone, length bounded. */
    fun text(value: String?): String {
        val cleaned = drop(FeedText.clean(value.orEmpty(), MAX_TEXT_CHARS, keepLines = true), ::droppedText)
        return cleaned.lines().take(MAX_LINES).joinToString("\n").trim()
    }

    /**
     * A person's title as its two parts, unchanged: the name (already cleaned when it was read) and the
     * 4 signs. Titles show both in full; in the view only the name is ellipsized, never the signs.
     */
    fun signsTitle(name: String, signs: String): Pair<String, String> = name to signs

    /**
     * Whether [name] ends in a character that is not a letter or digit, followed by four
     * signs-alphabet characters (0-9, A-H, J, K, M, N, P-T, V-Z, in upper case), such as
     * "Kite K7QD" or "Kite-K7QD": that could fake someone's signs. This is the node's rule;
     * "Mary Jane", "Big Bear", "Kite1K7QD" and the whole name "K7QD" are fine.
     */
    fun nameEndsWithSigns(name: String): Boolean {
        val trimmed = name.trim()
        if (trimmed.length < 5) return false
        if (trimmed[trimmed.length - 5].isLetterOrDigit()) return false
        return trimmed.takeLast(4).all { it in SIGNS_ALPHABET }
    }

    private const val SIGNS_ALPHABET = "0123456789ABCDEFGHJKMNPQRSTVWXYZ"

    /**
     * Which bad-name words to show: the length words only when the length really is wrong;
     * any other bad name (a node `nearby_bad_name`, a reserved name) gets the plain words.
     */
    fun badNameText(error: NearbyError, lengthWrong: Boolean): NearbyMsg = when (error) {
        NearbyError.RESERVED_NAME -> NearbyMsg.BAD_NAME_RESERVED
        else -> if (lengthWrong) NearbyMsg.BAD_NAME_SHORT else NearbyMsg.BAD_NAME_RESERVED
    }

    /** The 4 signs: letters and digits only, upper case, at most 4. */
    fun signs(value: String?): String = value.orEmpty().uppercase(Locale.ENGLISH)
        .filter { it.isLetterOrDigit() && it.code < 128 }.take(4)

    /** Signs spaced for TalkBack: "K7QD" is read as "K 7 Q D". */
    fun spokenSigns(signs: String): String = signs.toCharArray().joinToString(" ")

    /** A name inside another sentence, so a right-to-left name cannot reorder the words around it. */
    fun wrapped(name: String): String = FeedText.bidiWrap(name)

    /** One line for a preview: new lines become spaces and the result ends with an ellipsis when cut. */
    fun oneLine(value: String, maxChars: Int): String {
        val flat = FeedText.clean(value, maxChars)
        if (flat.codePointCount(0, flat.length) <= maxChars) return flat
        val cut = flat.substring(0, flat.offsetByCodePoints(0, maxChars)).trimEnd()
        return if (cut.isEmpty()) flat else "$cut…"
    }
}

/** Why the phone cannot look for nearby devices right now; the texts and button are the Network screen's. */
internal enum class NearbyRegion { NONE, BLUETOOTH_OFF, BLUETOOTH_NOT_ALLOWED, BLUETOOTH_MISSING, BLUETOOTH_TOO_OLD }

/** What the channel is waiting for, most important first; null when messages (or the empty states) speak for themselves. */
internal enum class NearbyBlocker { OFF, UNAVAILABLE, REGION }

/** The one strip at the top of the channel, in the order of section F: clock, busy, new day. */
internal sealed interface NearbyStrip {
    val key: String
    object Clock : NearbyStrip { override val key = "clock" }
    object Busy : NearbyStrip { override val key = "busy" }
    data class NewDay(val name: String, val signs: String) : NearbyStrip { override val key = "new-day" }
}

/** The screen's own state when there is nothing to read, or a reason the channel cannot work. */
internal sealed interface NearbyEmpty {
    val key: String
    object Off : NearbyEmpty { override val key = "off" }
    object Unavailable : NearbyEmpty { override val key = "unavailable" }
    data class Region(val region: NearbyRegion) : NearbyEmpty { override val key = "region:$region" }
    object OnlyOlder : NearbyEmpty { override val key = "only-older" }
    object Loading : NearbyEmpty { override val key = "loading" }
    object Nobody : NearbyEmpty { override val key = "nobody" }
    data class DevicesNoMessages(val devices: Int) : NearbyEmpty { override val key = "devices-empty" }
}

internal data class NearbyMessageLine(
    val key: String,
    val id: String,
    val author: String,
    val own: Boolean,
    /** The author's name above the text; null for own messages (as drawn). */
    val authorName: String?,
    val signs: String,
    val text: String,
    /** "18:05 · passed on" for own messages, "18:02" for others; "" when no time can be shown. */
    val small: String,
    /** "Not the Kite from 18:02" when another author used this name before; null otherwise. */
    val sameName: String?,
    /** One stop for TalkBack: name, signs, text, time, then the same-name line. */
    val description: String,
    val copyText: String,
    val canReport: Boolean,
    val passedOn: Boolean = false,
)

internal data class NearbyScreen(
    val subtitle: String,
    val strip: NearbyStrip?,
    val stripText: String,
    val empty: NearbyEmpty?,
    val messages: List<NearbyMessageLine>,
    /** The count of the "N new" button: messages past the newest one the owner was reading at the bottom. */
    val newBelow: Int,
    val lastSeq: Long,
    /** Seconds until the owner may send again; 0 might send now. */
    val sendAgainSeconds: Long,
    val canSend: Boolean,
    val unread: Int,
)

/** Everything the channel needs, read where it lives: the node's replies and this phone's radios. */
internal data class NearbyInput(
    val running: Boolean,
    /** The node answered `nearby_status` (or an older node refused it); null until it answered, false when refused. */
    val known: Boolean?,
    val status: NearbyStatus?,
    val messages: List<NearbyMessage> = emptyList(),
    val lastSeq: Long = 0,
    val region: NearbyRegion = NearbyRegion.NONE,
    /** What the phone is looking over, for the "Nobody nearby" sentence: only what is switched on is named. */
    val looksBluetooth: Boolean = true,
    val looksWifi: Boolean = true,
    val nowMs: Long,
    val zone: java.time.ZoneId,
    val is24Hour: Boolean,
    /** The newest seq shown at the bottom when the owner was last at the bottom; null = at the bottom. */
    val bottomSeq: Long? = null,
    /** Monotonic ms since [NearbyStatus] arrived; its wait counts down from the answer, not from a clock time. */
    val statusAgeMs: Long = 0,
    /** The Network screen's texts for the Bluetooth states, passed in by the activity. */
    val regionTexts: RegionTexts,
)

/** The Network screen's own Bluetooth texts and buttons, so Nearby shows the existing words there. */
internal data class RegionTexts(
    val offTitle: String, val offText: String, val turnOn: String,
    val notAllowedText: String, val allow: String,
    val missingText: String, val tooOldText: String,
) {
    fun title(region: NearbyRegion): String? = when (region) {
        NearbyRegion.BLUETOOTH_OFF -> offTitle
        NearbyRegion.BLUETOOTH_NOT_ALLOWED, NearbyRegion.BLUETOOTH_MISSING, NearbyRegion.BLUETOOTH_TOO_OLD -> null
        NearbyRegion.NONE -> null
    }
    fun body(region: NearbyRegion): String = when (region) {
        NearbyRegion.BLUETOOTH_OFF -> offText
        NearbyRegion.BLUETOOTH_NOT_ALLOWED -> notAllowedText
        NearbyRegion.BLUETOOTH_MISSING -> missingText
        NearbyRegion.BLUETOOTH_TOO_OLD -> tooOldText
        NearbyRegion.NONE -> ""
    }
    fun button(region: NearbyRegion): String? = when (region) {
        NearbyRegion.BLUETOOTH_OFF -> turnOn
        NearbyRegion.BLUETOOTH_NOT_ALLOWED -> allow
        else -> null
    }
}

internal object NearbyModel {
    /** How many of the newest messages one read asks for (the contract's limit). */
    const val READ_LIMIT = 200
    /** When the newest message may take at most this many dp in landscape (section F, behaviour). */
    const val LANDSCAPE_MAX_DP = 560

    /**
     * The blocker, most important first: the network itself, a node that does not know Nearby, Bluetooth.
     * Bluetooth off only blocks when nothing is connected and nothing has arrived: a channel already carried
     * over Wi-Fi stays readable (and writable) with Bluetooth off.
     */
    fun blocker(input: NearbyInput): NearbyBlocker? = when {
        !input.running -> NearbyBlocker.OFF
        input.known == false -> NearbyBlocker.UNAVAILABLE
        input.region != NearbyRegion.NONE &&
            (input.status == null || (input.status.devices == 0 && input.messages.isEmpty())) -> NearbyBlocker.REGION
        else -> null
    }

    fun build(received: NearbyInput, texts: NearbyTexts): NearbyScreen {
        // Second line of defence: a received name that ends like signs is never shown
        // (the node hides such messages too; it still spreads them).
        val input = received.copy(messages = received.messages.filterNot { NearbySafe.nameEndsWithSigns(it.name) })
        val status = input.status
        val clock = NearbyClock(input.zone, input.is24Hour)
        val subtitle = if (status != null && status.devices > 0)
            texts.plural(NearbyPlural.DEVICES_CONNECTED, status.devices, status.devices) else texts.text(NearbyMsg.PUBLIC)
        val strip = strip(status, texts)
        val lines = input.messages.map { line(it, input.nowMs, clock, texts) }
        val blocker = blocker(input)
        val empty = when (blocker) {
            NearbyBlocker.OFF -> NearbyEmpty.Off
            NearbyBlocker.UNAVAILABLE -> NearbyEmpty.Unavailable
            NearbyBlocker.REGION -> NearbyEmpty.Region(input.region)
            null -> when {
                lines.isNotEmpty() -> null
                // The first status has not answered yet (or failed briefly): say so, never a blank screen.
                status == null -> NearbyEmpty.Loading
                status.devices == 0 && status.oldDevices > 0 -> NearbyEmpty.OnlyOlder
                status.devices == 0 -> NearbyEmpty.Nobody
                else -> NearbyEmpty.DevicesNoMessages(status.devices)
            }
        }
        val bottomSeq = input.bottomSeq
        val newBelow = if (bottomSeq == null) 0 else input.messages.count { it.seq > bottomSeq }
        val remainingMs = (status?.nextSendWaitMs ?: 0) - input.statusAgeMs
        val seconds = if (remainingMs > 0) (remainingMs + 999) / 1000 else 0
        return NearbyScreen(
            subtitle = subtitle, strip = strip?.first, stripText = strip?.second.orEmpty(), empty = empty,
            messages = lines, newBelow = newBelow, lastSeq = input.lastSeq,
            sendAgainSeconds = seconds, canSend = blocker == null && seconds == 0L && empty !is NearbyEmpty.Loading,
            unread = status?.unread ?: 0,
        )
    }

    /** One strip at a time, in this order: clock, busy, new day (section F). */
    private fun strip(status: NearbyStatus?, texts: NearbyTexts): Pair<NearbyStrip, String>? {
        if (status == null) return null
        return when {
            !status.clockOk -> NearbyStrip.Clock to texts.text(NearbyMsg.CLOCK_STRIP)
            status.busy -> NearbyStrip.Busy to texts.text(NearbyMsg.BUSY_STRIP)
            status.nameDayChanged && !status.name.isNullOrEmpty() ->
                NearbyStrip.NewDay(status.name, status.signs) to
                    texts.text(NearbyMsg.NEW_DAY, NearbySafe.wrapped(status.name), status.signs)
            else -> null
        }
    }

    /** The states' own texts, for the activity to draw and tests to check word for word. */
    fun emptyTexts(empty: NearbyEmpty, input: NearbyInput, texts: NearbyTexts): Triple<String, String, String?> = when (empty) {
        NearbyEmpty.Off -> Triple(texts.text(NearbyMsg.OFF), texts.text(NearbyMsg.OFF_TEXT), texts.text(NearbyMsg.OPEN_NETWORK))
        NearbyEmpty.Unavailable -> Triple(texts.text(NearbyMsg.TITLE), texts.text(NearbyMsg.UNAVAILABLE), null)
        is NearbyEmpty.Region -> Triple(
            input.regionTexts.title(empty.region) ?: texts.text(NearbyMsg.TITLE),
            input.regionTexts.body(empty.region), input.regionTexts.button(empty.region))
        NearbyEmpty.Loading -> Triple(texts.text(NearbyMsg.TITLE), texts.text(NearbyMsg.LOADING), null)
        NearbyEmpty.OnlyOlder -> Triple(texts.text(NearbyMsg.ONLY_OLDER_TITLE), texts.text(NearbyMsg.ONLY_OLDER_TEXT), null)
        NearbyEmpty.Nobody -> Triple(
            texts.text(NearbyMsg.NOBODY_TITLE),
            listOf(
                texts.text(when {
                    input.looksBluetooth && input.looksWifi -> NearbyMsg.NOBODY_BOTH
                    input.looksBluetooth -> NearbyMsg.NOBODY_BLUETOOTH
                    else -> NearbyMsg.NOBODY_WIFI
                }),
                texts.text(NearbyMsg.NOBODY_VERSION),
            ).joinToString("\n"),
            null,
        )
        is NearbyEmpty.DevicesNoMessages -> Triple(
            texts.text(NearbyMsg.NOTHING_TITLE),
            texts.plural(NearbyPlural.DEVICES_FIRST, empty.devices, empty.devices), null)
    }

    private fun line(message: NearbyMessage, nowMs: Long, clock: NearbyClock, texts: NearbyTexts): NearbyMessageLine {
        val shownMs = message.writtenAtMs ?: (nowMs - message.ageMs).takeIf { it > 0 }
        val time = shownMs?.let { clock.time(it) }.orEmpty()
        val name = NearbySafe.name(message.name, texts.text(NearbyMsg.SOMEONE))
        val small = if (!message.own) time else {
            val state = texts.text(if (message.state == "passed_on") NearbyMsg.PASSED_ON else NearbyMsg.WAITING_NEARBY)
            if (time.isEmpty()) state else texts.text(NearbyMsg.TIME_AND_STATE, time, state)
        }
        val sameName = message.sameNameBeforeMs?.let { texts.text(NearbyMsg.NOT_THE_SAME, NearbySafe.wrapped(name), clock.time(it)) }
        // One stop for TalkBack, as drawn: "Kite, signs K 7 Q D. Is the food stall still open? 18:02."
        // Then "Not the Kite from 18:02" if shown. Each part ends as a sentence.
        val parts = mutableListOf<String>()
        if (!message.own) parts += texts.text(NearbyMsg.MESSAGE_DESCRIPTION, name, NearbySafe.spokenSigns(message.signs), "", "").trim()
        parts += listOf(message.text, time.takeIf { !message.own }).filterNotNull().filter { it.isNotEmpty() }
        if (message.own) parts += small
        if (sameName != null) parts += sameName
        val description = parts.joinToString(" ") { part ->
            val text = part.trim()
            if (text.lastOrNull() in listOf('.', '!', '?', '…')) text else "$text."
        }
        return NearbyMessageLine(
            key = "seq:${message.seq}", id = message.id, author = message.author, own = message.own,
            authorName = name.takeIf { !message.own }, signs = message.signs, text = message.text, small = small,
            sameName = sameName,
            description = description,
            copyText = message.text, canReport = !message.own, passedOn = message.state == "passed_on",
        )
    }

    /**
     * The row in Chats, or null when it must not show (the node does not know Nearby, or Nearby is
     * off there). With the network off it shows only once the node has answered `nearby_status`
     * successfully at least once; an older node that never answered keeps the row hidden even then.
     */
    fun row(input: NearbyRowInput, texts: NearbyTexts): NearbyRow? {
        // Switched off here: no row at all, whatever the network or the node last said.
        if (!input.switchedOn) return null
        if (!input.running) return if (input.nodeAnswered)
            NearbyRow(visible = true, preview = texts.text(NearbyMsg.OFF), unread = 0, timeMs = 0) else null
        // Checked first, so a definitive nearby_off hides the row even with no status behind it.
        if (input.error == NearbyError.OFF) return null
        val status = input.status ?: return null
        val latest = status.latest
        val preview = if (latest != null && latest.text.isNotEmpty() &&
            !NearbySafe.nameEndsWithSigns(latest.name)) {
            val who = NearbySafe.name(latest.name, texts.text(NearbyMsg.SOMEONE))
            // Cleaned first (it strips direction marks), then the name is isolated in place.
            val plain = NearbySafe.oneLine("$who: ${latest.text}", 120)
            if (plain.startsWith("$who:")) "${NearbySafe.wrapped(who)}${plain.substring(who.length)}" else plain
        } else texts.text(NearbyMsg.WRITE_TO_EVERYONE)
        return NearbyRow(visible = true, preview = preview, unread = status.unread, timeMs = 0)
    }

    /**
     * The look-alike warning for the person sheet (design B): [name] matches one of the owner's
     * contact names under the existing look-alike check, so it may not be that contact.
     */
    fun contactWarning(name: String, contactNames: List<String>, texts: NearbyTexts): String? =
        contactNames.firstOrNull { Contacts.looksSame(it, name) }
            ?.let { texts.text(NearbyMsg.MAY_NOT_CONTACT, NearbySafe.wrapped(it)) }

    /** At 200% text (or on a very narrow screen) Send moves under the field (section F, behaviour). */
    fun composerStacked(fontScale: Float, widthDp: Int): Boolean = fontScale >= 1.8f || widthDp < 320

    /** The "N new" button's words: "3 new", and "99+ new" over 99. */
    fun newLabel(count: Int, many: String): String = if (count > 99) many else "$count new"
}

/** What the row in Chats is drawn from: the node's `nearby_status`, or the fact that the network is off. */
internal data class NearbyRowInput(
    val running: Boolean, val status: NearbyStatus?, val error: NearbyError? = null,
    /** The node has answered `nearby_status` successfully at least once (kept in NearbyPrefs). */
    val nodeAnswered: Boolean = false,
    /** The Nearby switch on this phone: off means no row, whatever the network does. */
    val switchedOn: Boolean = true,
)

/** The fixed first row in Chats: a grey count, never part of the badge below. */
internal data class NearbyRow(val visible: Boolean, val preview: String, val unread: Int, val timeMs: Long) {
    /** The grey number on the row: "4 new", "99+ new" over 99, nothing at zero. */
    fun countText(many: String): String? = when {
        unread <= 0 -> null
        unread > 99 -> many
        else -> "$unread new"
    }
}

internal class NearbyClock(private val zone: java.time.ZoneId, private val is24Hour: Boolean) {
    private val formatter = DateTimeFormatter.ofPattern(if (is24Hour) "H:mm" else "h:mm a", Locale.getDefault())
    fun time(ms: Long): String = formatter.format(Instant.ofEpochMilli(ms).atZone(zone))
}
