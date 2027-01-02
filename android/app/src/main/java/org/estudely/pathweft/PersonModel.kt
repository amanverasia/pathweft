package org.estudely.pathweft

import org.json.JSONObject
import java.time.Instant
import java.time.format.DateTimeFormatter
import java.time.format.FormatStyle
import java.time.format.TextStyle

/*
 * What the page of one person shows (D-56, "Person"), and the list of people that leads to it, worked out from the
 * node's replies, the names the owner gave, the grants of other apps and the time. No Android types: the screens only
 * draw the result, and JVM tests check every state.
 */

/**
 * The node's row about one person. It comes from `{"command":"network","contact":…,"watching":true}`, whose `people`
 * holds only that row (none when the person is blocked or no contact). A node that does not know `contact` yet answers
 * with every person, and the row is picked out of them. Everything but the person can be missing.
 */
internal data class PersonReply(val nowMs: Long?, val row: Row?) {
    /** [over] is "bluetooth", "lan", "direct_wifi", "other" or "fixed"; a fixed route has no hops. [sinceMs]: when the path was found. */
    data class Path(val over: String, val fewest: Int?, val most: Int?, val sinceMs: Long?, val transport: String? = null)
    data class Row(val path: Path?, val looking: Boolean, val reachedMs: Long?, val waiting: Int,
                   val format: String? = null)

    companion object {
        fun parse(json: JSONObject, contact: String): PersonReply {
            fun long(from: JSONObject, key: String) = if (from.has(key) && !from.isNull(key)) from.optLong(key) else null
            val people = json.optJSONArray("people")
            val found = List(people?.length() ?: 0) { people?.optJSONObject(it) }.firstOrNull { it?.optString("id") == contact }
            return PersonReply(long(json, "now_ms"), found?.let { row ->
                val path = row.optJSONObject("path")?.let { open ->
                    val hops = open.optJSONArray("hops")
                    fun hop(index: Int) = if (hops != null && hops.length() > index && !hops.isNull(index)) hops.optInt(index) else null
                    val transport = open.optNonEmptyString("transport")
                    Path(open.optString("over").ifEmpty { "other" }, hop(0), hop(1), long(open, "since_ms"), transport)
                }
                Row(path, row.optBoolean("looking"), long(row, "reached_ms"), row.optInt("waiting"),
                    row.optString("format").takeIf { it == "older" || it == "newer" })
            })
        }

        /**
         * Whether the node refused the request because it does not know the field `contact` yet. The page then asks
         * as the Network screen does, but without `watching`: a page about one person must not make the node look for
         * everybody.
         */
        fun lacksContact(error: String): Boolean = error.contains("unknown field") && error.contains("contact")
    }
}

/** The safety code: the 30 digits that both phones show, or why there are none. */
internal sealed interface PersonSafetyCode {
    object Unknown : PersonSafetyCode
    object Loading : PersonSafetyCode
    data class Shown(val text: String) : PersonSafetyCode
    data class Failed(val error: String) : PersonSafetyCode
}

internal data class PersonInput(
    /** The person's node ID. */
    val id: String,
    /** What this phone knows of the person. Null until it was read. */
    val known: Known?,
    /** The node runs. */
    val running: Boolean,
    /** The service runs and the node is not up yet. */
    val starting: Boolean = false,
    /** The node's last answer about the person, while it runs. Null until the first one. */
    val reply: PersonReply? = null,
    val code: PersonSafetyCode = PersonSafetyCode.Unknown,
    /** The node's `sessions` rows; DISABLED while it is stopped. */
    val sessions: SessionsView = SessionsView.DISABLED,
    /** The names of the other apps that may reach the person. Null until they were read. */
    val apps: List<String>? = null,
    val nowMs: Long,
    val times: NetworkTimes,
    /** Why the person could not be read, while nothing was read yet. */
    val failed: String? = null,
    /** The words of "Delete contact" in the menu (E-66, D-62 item 4); null leaves it out. */
    val deleteLabel: String? = null,
    /** The internet card under "Write to …" (D-95): null until the bridge was read, so nothing flashes. */
    val internet: InternetCardInput? = null,
    /** One-sided until they scan you: an old-card add or pair_status.one_sided. */
    val oneSided: Boolean = false,
    /** Local Finishing… (Phone B until ack) or Waiting for X's phone (internet finishing). */
    val finishing: Boolean = false,
    val waitingForPhone: Boolean = false,
    /** D-142 local safety-code mark; null for contacts from before this version (no row). */
    val safetyCode: SafetyCodeMarks.State? = null,
    /** E-148 V: what this phone knows of the person's published list (page_shelf). */
    val pages: PageShelf? = null,
) {
    /**
     * [state] is the bridge's per-contact state (`active`, `setting_up`, `waiting_for_contact`,
     * `needs_relay_consent`, `stopped`, `not_in_reach`), or null when it has no row for this person.
     * [enabled] is internet chat on this phone. [relayHosts] are the relay names the existing consent
     * shows, for `needs_relay_consent`. [notice] says in the card that nothing could be sent now.
     */
    data class InternetCardInput(val state: String?, val enabled: Boolean, val relayHosts: String? = null, val notice: String? = null)
    /** [key] is null for a blocked node ID that is not among the contacts, and for an ID nobody added. */
    data class Known(val key: String?, val name: String?, val blocked: Boolean, val hasMailboxLabel: Boolean = false,
                     val metInNearby: Boolean = false)
}

/**
 * Blocked value to show right after a `contact_block`/`contact_unblock` reply before the page reads
 * the real state again. A block error may still mean the block was saved, so never show the person
 * as unblocked before that read; unblocking shows unblocked only when it succeeded.
 */
internal fun blockedAfterChange(operation: String, ok: Boolean): Boolean? = when {
    operation == "contact_block" -> true
    operation == "contact_unblock" && ok -> false
    else -> null
}

internal enum class PersonTone { INK, SOFT, LIVE, ATTENTION }

/** One stop on the way from this phone to the person. */
internal data class PersonLeg(val kind: Kind, val title: String, val link: Link? = null, val linkText: String? = null,
                        val note: String? = null, val rings: Int = 1) {
    enum class Kind { PHONE, DEVICES, PERSON }
    enum class Link { BLUETOOTH, WIFI, OTHER }
}

internal enum class PersonAction { STOP_INTERNET, WRITE, ANSWER_RESTART, BLOCK, UNBLOCK, RENAME, MAILBOX, REPORT, DELETE,
    INTERNET_SETUP, INTERNET_INVITE, INTERNET_REVIEW, INTERNET_TURN_ON, CHECK_SAFETY_CODE, PAGES }

internal sealed interface PersonItem {
    val key: String

    /** The state of the path at the top: a [title] in the colour of the state, and lines below it. */
    data class Status(override val key: String, val title: String, val tone: PersonTone,
                      val lines: List<Pair<String, PersonTone>>, val description: String) : PersonItem
    /** The way from this phone to the person, one leg per stop. */
    data class Route(override val key: String, val legs: List<PersonLeg>) : PersonItem
    data class Write(override val key: String, val label: String) : PersonItem
    /** E-148 V: the Pages row under Write, with a second line ("2 pages", "No pages for contacts") or none. */
    data class Pages(override val key: String, val label: String, val line: String?) : PersonItem
    /** [groups] are the digits in groups of five; empty when there is no code, and [text] says why. */
    data class Code(override val key: String, val title: String, val groups: List<String>, val text: String,
                    val description: String) : PersonItem
    /** A fact with a line above it, like "Encryption" and "Apps that may reach …". */
    data class Fact(override val key: String, val title: String, val text: String) : PersonItem
    /** A sentence that belongs to the fact above it. */
    data class Note(override val key: String, val text: String, val tone: PersonTone = PersonTone.SOFT) : PersonItem
    /** Something that waits for the owner: a sentence and one button. */
    data class Need(override val key: String, val text: String, val button: String, val action: PersonAction) : PersonItem
    /** The internet card under "Write to …" (D-95): a plain row when [plain], otherwise a card with a small button. */
    data class InternetCard(override val key: String, val title: String, val text: String, val button: String?,
                            val action: PersonAction?, val plain: Boolean = false) : PersonItem
    /** One quiet row for the local safety-code mark (D-142), with a Check button while unchecked. */
    data class SafetyCodeMark(override val key: String, val text: String, val button: String?, val action: PersonAction?) : PersonItem
    /** The strict choice: whether new keys of the person wait for the owner's answer. [state] is what TalkBack says of it. */
    data class Strict(override val key: String, val title: String, val text: String, val on: Boolean, val state: String) : PersonItem
    data class Block(override val key: String, val label: String, val action: PersonAction) : PersonItem
}

internal data class PersonScreen(
    val title: String,
    val items: List<PersonItem>,
    /** What the menu at the top offers, in order. */
    val menu: List<Pair<PersonAction, String>>,
)

/** Every text of the page and the list. The Android side reads them from `res/values/person.xml`. */
internal enum class PersonMsg {
    INTERNET_ACTIVE_TITLE, INTERNET_ACTIVE_TEXT, INTERNET_STOP, INTERNET_SETUP, INTERNET_SEND_INVITE,
    INTERNET_REVIEW, INTERNET_TURN_ON, INTERNET_SETTING_UP_TITLE, INTERNET_SETTING_UP_TEXT,
    INTERNET_ALSO_TITLE, INTERNET_NOT_IN_REACH_TEXT, INTERNET_WAITING_TEXT, INTERNET_RELAYS_TITLE,
    INTERNET_STOPPED_TITLE, INTERNET_TURN_ON_TEXT, INTERNET_NOTHING_SENT,
    STATUS_PATH_OPEN, STATUS_PATH_DIRECT, STATUS_PATH_HOPS, STATUS_PATH_THROUGH_OTHERS, STATUS_FIXED, STATUS_FIXED_TEXT,
    STATUS_NO_PATH, STATUS_LOOKING, STATUS_OFF, STATUS_OFF_TEXT, STATUS_STARTING, STATUS_BLOCKED, STATUS_BLOCKED_TEXT,
    STATUS_NOT_CONTACT, STATUS_NOT_CONTACT_TEXT, BLOCKED_MEMBER,
    FOUND_AND_ANSWER, FOUND, LAST_ANSWER, LAST_REACHED, NOT_REACHED_YET, LOOKING, WAITING_GO_OUT, YESTERDAY,
    THIS_PHONE, LINK_BLUETOOTH, LINK_WIFI, LINK_WIFI_AWARE, LINK_WIFI_DIRECT, LINK_DIRECT_WIFI, LINK_OTHER, LINK_FIXED, ANOTHER_DEVICE, SOME_DEVICES, DEVICE_NOTE, DEVICES_NOTE,
    MAYBE_DEVICES,
    WRITE_TO, FORMAT_OLDER, FORMAT_NEWER,
    CODE_TITLE, CODE_NOTE, CODE_LOOKING_UP, CODE_UNKNOWN, CODE_FAILED, CODE_DESCRIPTION, CODE_MET_IN_NEARBY,
    SAFETY_UNCHECKED, SAFETY_CHECKED, SAFETY_CHECK, SAFETY_DIALOG_TITLE, SAFETY_DIALOG_TEXT,
    SAFETY_CONFIRM,
    ENCRYPTION_TITLE, KEYS_CHANGE, KEYS_STARTING, KEYS_NEXT, KEYS_NOT_YET,
    STRICT_TITLE, STRICT_ON, STRICT_OFF, STRICT_STATE_ON, STRICT_STATE_OFF, NEED_RESTART, ANSWER, REQUEST_APPROVED, RESTART_PENDING, PEER_SILENT,
    RESTARTED, LOST, FALLBACK_NOTE, UNEXPECTED,
    APPS_TITLE, APPS_CHAT, APPS_BLOCKED, APPS_NONE, MAILBOX_ACTIVE, MAILBOX_REMOVING,
    BLOCK, UNBLOCK, MENU_RENAME, MENU_MAILBOX, MENU_REPORT,
    PEOPLE_BLOCKED, PEOPLE_BLOCKED_NOTE, PEOPLE_EMPTY, PEOPLE_ALL_BLOCKED, PEOPLE_NOT_CONTACT, PEOPLE_BLOCKED_DESCRIPTION,
    PEOPLE_FAILED, ONE_SIDED_BADGE, FINISHING_BADGE, WAITING_FOR_PHONE_NAMED, WAITING_FOR_PHONE_UNNAMED,
}

internal enum class PersonPlural { MESSAGES_WAITING, OTHER_DEVICES }

internal interface PersonTexts {
    fun text(id: PersonMsg, vararg args: Any): String
    fun plural(id: PersonPlural, count: Int, vararg args: Any): String
}

internal object PersonModel {
    /** So many devices in between are drawn as rings; the text says the number. */
    private const val MOST_RINGS = 3
    private const val WEEK_DAYS = 6L

    /**
     * The person's name on their page and in the list: a contact by the name the person gave them; somebody who is no
     * contact by the name they had in a group with the start of their ID after it, as the group's page shows them,
     * because anybody can take any name there (E-66 review L4); without a name by the start of their ID.
     */
    fun name(id: String, known: PersonInput.Known?): String {
        val given = known?.name?.takeIf { it.isNotBlank() } ?: return SavedMessages.shortId(id)
        return if (known?.key == null) "$given · ${SavedMessages.shortId(id)}" else given
    }

    /**
     * What the page asks the node about the person now (`{"command":"network",…}` without the command), or null when it
     * asks nothing. Only while the page is in front and the node runs, and only about a contact who is not blocked: the
     * node has nothing to say about anybody else. Not while the person is being read again: a block may have changed
     * them. With `watching` the node looks for this one person ([nodeKnowsContact]). A node without `contact` would
     * look for everybody with `watching`, so it is asked as the Network screen asks, but without `watching`.
     */
    fun ask(id: String, known: PersonInput.Known?, front: Boolean, running: Boolean, reading: Boolean, nodeKnowsContact: Boolean): JSONObject? {
        if (!front || !running || reading || known?.key == null || known.blocked) return null
        return if (nodeKnowsContact) JSONObject().put("contact", id).put("watching", true) else JSONObject()
    }

    fun build(input: PersonInput, texts: PersonTexts, pageTexts: PageTexts): PersonScreen {
        val known = input.known
        val name = name(input.id, known)
        val reply = input.reply.takeIf { input.running }
        val clock = PersonClock(input.times, reply?.nowMs ?: input.nowMs, texts)
        val contact = known?.key != null
        val blocked = known?.blocked == true
        val items = mutableListOf<PersonItem>()
        // Nothing was read yet, and the last read failed: say so instead of an empty page. It is tried again.
        if (known == null && input.failed != null) items += status(texts.text(PersonMsg.PEOPLE_FAILED, input.failed), PersonTone.ATTENTION)
        if (known != null) items += path(input, reply, name, contact, blocked, clock, texts)
        if (contact && input.oneSided) items += PersonItem.Note("one_sided", texts.text(PersonMsg.ONE_SIDED_BADGE), PersonTone.ATTENTION)
        if (contact && input.finishing) items += PersonItem.Note("finishing", texts.text(PersonMsg.FINISHING_BADGE), PersonTone.ATTENTION)
        if (contact && input.waitingForPhone) {
            val saved = known?.name?.takeIf { it.isNotBlank() }
            items += PersonItem.Note("waiting_for_phone",
                if (saved != null) texts.text(PersonMsg.WAITING_FOR_PHONE_NAMED, FeedText.bidiWrap(saved))
                else texts.text(PersonMsg.WAITING_FOR_PHONE_UNNAMED), PersonTone.ATTENTION)
        }
        val format = reply?.row?.format
        if (contact && !blocked && format != null) {
            val text = when (format) {
                "older" -> texts.text(PersonMsg.FORMAT_OLDER, FeedText.bidiWrap(name))
                else -> texts.text(PersonMsg.FORMAT_NEWER, FeedText.bidiWrap(name))
            }
            items += PersonItem.Note("format", text, PersonTone.ATTENTION)
        }
        if (contact && !blocked) items += PersonItem.Write("write", texts.text(PersonMsg.WRITE_TO, name))
        if (contact && !blocked) items += PersonItem.Pages(
            "pages", pageTexts.text(PageMsg.PERSON_PAGES), PageModel.personPagesSummary(input.pages, pageTexts),
        )
        // The one internet card, right under Write (D-95). Never for a blocked person or one who is no contact:
        // their card is not a contact's card, so nothing is set up for them.
        if (contact && !blocked) input.internet?.let { internetCard(it, name, texts)?.let { card -> items += card } }
        if (known != null) {
            items += code(input.code, name, contact, texts)
            if (contact && !blocked) input.safetyCode?.let { mark ->
                val checked = mark == SafetyCodeMarks.State.CHECKED
                items += PersonItem.SafetyCodeMark(
                    "safety_code_mark",
                    if (checked) texts.text(PersonMsg.SAFETY_CHECKED) else texts.text(PersonMsg.SAFETY_UNCHECKED),
                    if (checked) null else texts.text(PersonMsg.SAFETY_CHECK),
                    if (checked) null else PersonAction.CHECK_SAFETY_CODE,
                )
            }
            if (contact && known.metInNearby && input.safetyCode != SafetyCodeMarks.State.CHECKED) {
                items += PersonItem.Note("met-in-nearby", texts.text(PersonMsg.CODE_MET_IN_NEARBY), PersonTone.ATTENTION)
            }
            if (contact && !blocked) items += keys(input, name, clock, texts)
            val apps = when {
                !contact -> texts.text(PersonMsg.APPS_NONE)
                blocked -> texts.text(PersonMsg.APPS_BLOCKED, name)
                else -> (listOf(texts.text(PersonMsg.APPS_CHAT)) + input.apps.orEmpty()).joinToString(", ")
            }
            items += PersonItem.Fact("apps", texts.text(PersonMsg.APPS_TITLE, name), apps)
            if (known.hasMailboxLabel && !blocked) items += PersonItem.Note("mailbox", texts.text(PersonMsg.MAILBOX_ACTIVE, name))
            items += if (blocked) PersonItem.Block("block", texts.text(PersonMsg.UNBLOCK, name), PersonAction.UNBLOCK)
            else PersonItem.Block("block", texts.text(PersonMsg.BLOCK, name), PersonAction.BLOCK)
        }
        val menu = listOfNotNull(
            (PersonAction.RENAME to texts.text(PersonMsg.MENU_RENAME)).takeIf { contact },
            (PersonAction.MAILBOX to texts.text(PersonMsg.MENU_MAILBOX)).takeIf { contact },
            PersonAction.REPORT to texts.text(PersonMsg.MENU_REPORT),
            // Only a contact can be deleted; a blocked one too (E-66).
            input.deleteLabel?.takeIf { contact }?.let { PersonAction.DELETE to it },
        )
        return PersonScreen(name, items, menu)
    }

    /** The internet card for one bridge state (D-95). An unknown state shows no card rather than a wrong one. */
    private fun internetCard(input: PersonInput.InternetCardInput, name: String, texts: PersonTexts): PersonItem.InternetCard? {
        fun card(title: String, text: String, button: String? = null, action: PersonAction? = null, plain: Boolean = false) =
            PersonItem.InternetCard("internet", title, text, button, action, plain)
        fun notInReach() = card(texts.text(PersonMsg.INTERNET_ALSO_TITLE), texts.text(PersonMsg.INTERNET_NOT_IN_REACH_TEXT),
            texts.text(PersonMsg.INTERNET_SEND_INVITE), PersonAction.INTERNET_INVITE)
        if (!input.enabled) {
            return card(texts.text(PersonMsg.INTERNET_ALSO_TITLE),
                texts.text(PersonMsg.INTERNET_TURN_ON_TEXT), texts.text(PersonMsg.INTERNET_TURN_ON), PersonAction.INTERNET_TURN_ON)
        }
        return when (input.state) {
            "active" -> card(texts.text(PersonMsg.INTERNET_ACTIVE_TITLE), texts.text(PersonMsg.INTERNET_ACTIVE_TEXT),
                texts.text(PersonMsg.INTERNET_STOP), PersonAction.STOP_INTERNET, plain = true)
            "setting_up" -> card(texts.text(PersonMsg.INTERNET_SETTING_UP_TITLE), texts.text(PersonMsg.INTERNET_SETTING_UP_TEXT))
            "waiting_for_contact" -> card(texts.text(PersonMsg.INTERNET_ALSO_TITLE), texts.text(PersonMsg.INTERNET_WAITING_TEXT, name))
            "needs_relay_consent" -> card(texts.text(PersonMsg.INTERNET_RELAYS_TITLE, name), input.relayHosts.orEmpty(),
                texts.text(PersonMsg.INTERNET_REVIEW), PersonAction.INTERNET_REVIEW)
            "stopped" -> card(texts.text(PersonMsg.INTERNET_STOPPED_TITLE, name), input.notice.orEmpty(),
                texts.text(PersonMsg.INTERNET_SETUP), PersonAction.INTERNET_SETUP)
            "not_in_reach", null -> notInReach()
            else -> null
        }
    }

    private fun status(title: String, tone: PersonTone, vararg lines: Pair<String, PersonTone>?): PersonItem.Status {
        val shown = lines.filterNotNull()
        return PersonItem.Status("status", title, tone, shown, (listOf(title) + shown.map { it.first }).joinToString(". "))
    }

    private fun soft(text: String?) = text?.let { it to PersonTone.SOFT }

    /** The top of the page: the state of the path, and the way it takes. */
    private fun path(input: PersonInput, reply: PersonReply?, name: String, contact: Boolean, blocked: Boolean,
                     clock: PersonClock, texts: PersonTexts): List<PersonItem> {
        val row = reply?.row
        val path = row?.path
        return when {
            // Somebody blocked who is no contact (a group member, or a contact who was deleted): what they write in
            // groups is hidden here (E-66), nothing else.
            blocked -> listOf(status(texts.text(PersonMsg.STATUS_BLOCKED), PersonTone.ATTENTION,
                soft(if (contact) texts.text(PersonMsg.STATUS_BLOCKED_TEXT, name) else texts.text(PersonMsg.BLOCKED_MEMBER)),
                soft(texts.text(PersonMsg.MAILBOX_REMOVING).takeIf { input.known?.hasMailboxLabel == true })))
            !contact -> listOf(status(texts.text(PersonMsg.STATUS_NOT_CONTACT), PersonTone.INK,
                soft(texts.text(PersonMsg.STATUS_NOT_CONTACT_TEXT))))
            !input.running && input.starting -> listOf(status(texts.text(PersonMsg.STATUS_STARTING), PersonTone.INK))
            !input.running -> listOf(status(texts.text(PersonMsg.STATUS_OFF), PersonTone.INK, soft(texts.text(PersonMsg.STATUS_OFF_TEXT))))
            // No answer yet: the first search is about to begin, so the person is not called out of reach yet.
            reply == null -> listOf(status(texts.text(PersonMsg.STATUS_LOOKING), PersonTone.INK))
            path == null -> {
                val last = row?.reachedMs?.let { texts.text(PersonMsg.LAST_REACHED, clock.whenAt(it)) } ?: texts.text(PersonMsg.NOT_REACHED_YET)
                val waiting = row?.waiting?.takeIf { it > 0 }
                listOf(status(texts.text(PersonMsg.STATUS_NO_PATH), PersonTone.INK, soft(last),
                    soft(texts.text(PersonMsg.LOOKING).takeIf { row?.looking == true }),
                    waiting?.let { texts.plural(PersonPlural.MESSAGES_WAITING, it, it) to PersonTone.ATTENTION},
                    soft(texts.text(PersonMsg.WAITING_GO_OUT).takeIf { waiting != null })))
            }
            path.over == "fixed" -> listOf(
                status(texts.text(PersonMsg.STATUS_FIXED), PersonTone.LIVE, soft(texts.text(PersonMsg.STATUS_FIXED_TEXT))),
                PersonItem.Route("route", listOf(
                    PersonLeg(PersonLeg.Kind.PHONE, texts.text(PersonMsg.THIS_PHONE), PersonLeg.Link.OTHER, texts.text(PersonMsg.LINK_FIXED)),
                    maybe(texts), PersonLeg(PersonLeg.Kind.PERSON, name))))
            else -> {
                val found = path.sinceMs?.let { clock.whenAt(it) }
                val answer = row?.reachedMs?.let { clock.whenAt(it) }
                val line = when {
                    found != null && answer != null -> texts.text(PersonMsg.FOUND_AND_ANSWER, found, answer)
                    found != null -> texts.text(PersonMsg.FOUND, found)
                    answer != null -> texts.text(PersonMsg.LAST_ANSWER, answer)
                    else -> null
                }
                listOf(status(pathTitle(path, texts), PersonTone.LIVE, soft(line)), PersonItem.Route("route", legs(path, name, texts)))
            }
        }
    }

    /** The fewest and most hops, when they say anything. Nobody proves them, and a relay could lie. */
    private fun hops(path: PersonReply.Path): Pair<Int, Int>? {
        val fewest = path.fewest?.takeIf { it >= 1 } ?: return null
        return fewest to maxOf(path.most ?: fewest, fewest)
    }

    /** "Direct" when only one link fits, a number when only one number fits, otherwise "through other devices". */
    fun pathTitle(path: PersonReply.Path, texts: PersonTexts): String {
        val (fewest, most) = hops(path) ?: return texts.text(PersonMsg.STATUS_PATH_OPEN)
        return when {
            fewest == 1 && most == 1 -> texts.text(PersonMsg.STATUS_PATH_DIRECT)
            fewest == most -> texts.text(PersonMsg.STATUS_PATH_HOPS, fewest)
            fewest >= 2 -> texts.text(PersonMsg.STATUS_PATH_THROUGH_OTHERS)
            else -> texts.text(PersonMsg.STATUS_PATH_OPEN) // One device or several are possible.
        }
    }

    /** Only what is certain is drawn: the devices that every path of this length has to cross. Never whose they are. */
    private fun legs(path: PersonReply.Path, name: String, texts: PersonTexts): List<PersonLeg> {
        val (link, linkText) = when (connectionLink(path.over, path.transport)) {
            ConnectionLink.BLUETOOTH -> PersonLeg.Link.BLUETOOTH to texts.text(PersonMsg.LINK_BLUETOOTH)
            ConnectionLink.SAME_WIFI -> PersonLeg.Link.WIFI to texts.text(PersonMsg.LINK_WIFI)
            ConnectionLink.WIFI_AWARE -> PersonLeg.Link.WIFI to texts.text(PersonMsg.LINK_WIFI_AWARE)
            ConnectionLink.WIFI_DIRECT -> PersonLeg.Link.WIFI to texts.text(PersonMsg.LINK_WIFI_DIRECT)
            ConnectionLink.DIRECT_WIFI -> PersonLeg.Link.WIFI to texts.text(PersonMsg.LINK_DIRECT_WIFI)
            ConnectionLink.FIXED, ConnectionLink.OTHER -> PersonLeg.Link.OTHER to texts.text(PersonMsg.LINK_OTHER)
        }
        val phone = PersonLeg(PersonLeg.Kind.PHONE, texts.text(PersonMsg.THIS_PHONE), link, linkText)
        val person = PersonLeg(PersonLeg.Kind.PERSON, name)
        // Without its length the path is not drawn as a direct one.
        val (fewest, most) = hops(path) ?: return listOf(phone, maybe(texts), person)
        val certain = fewest - 1
        val between = when {
            certain <= 0 && most > 1 -> maybe(texts) // One link, or several: nothing in between is certain.
            certain <= 0 -> null
            fewest == most && certain == 1 -> PersonLeg(PersonLeg.Kind.DEVICES, texts.text(PersonMsg.ANOTHER_DEVICE), note = texts.text(PersonMsg.DEVICE_NOTE))
            fewest == most -> PersonLeg(PersonLeg.Kind.DEVICES, texts.plural(PersonPlural.OTHER_DEVICES, certain, certain),
                note = texts.text(PersonMsg.DEVICES_NOTE), rings = certain.coerceAtMost(MOST_RINGS))
            else -> PersonLeg(PersonLeg.Kind.DEVICES, texts.text(PersonMsg.SOME_DEVICES), note = texts.text(PersonMsg.DEVICES_NOTE),
                rings = certain.coerceAtMost(MOST_RINGS))
        }
        return listOfNotNull(phone, between, person)
    }

    /** A stop that may not be there: no ring, and words that say so. */
    private fun maybe(texts: PersonTexts) = PersonLeg(PersonLeg.Kind.DEVICES, "", note = texts.text(PersonMsg.MAYBE_DEVICES), rings = 0)

    private fun code(code: PersonSafetyCode, name: String, contact: Boolean, texts: PersonTexts): PersonItem.Code {
        val title = texts.text(PersonMsg.CODE_TITLE)
        fun without(text: String) = PersonItem.Code("code", title, emptyList(), text, "$title. $text")
        if (!contact) return without(texts.text(PersonMsg.CODE_UNKNOWN, name))
        return when (code) {
            PersonSafetyCode.Unknown, PersonSafetyCode.Loading -> without(texts.text(PersonMsg.CODE_LOOKING_UP))
            is PersonSafetyCode.Failed -> without(texts.text(PersonMsg.CODE_FAILED, code.error))
            is PersonSafetyCode.Shown -> {
                val groups = safetyCodeGroups(code.text)
                // Read out digit by digit, group by group, so that two people can compare them aloud.
                val spoken = groups.joinToString(", ") { group -> group.toList().joinToString(" ") }
                PersonItem.Code("code", title, groups, texts.text(PersonMsg.CODE_NOTE, name),
                    texts.text(PersonMsg.CODE_DESCRIPTION, spoken) + ". " + texts.text(PersonMsg.CODE_NOTE, name))
            }
        }
    }

    /** That keys change as you write, and what waits for the owner about them (forward secrecy, slice 4b). */
    private fun keys(input: PersonInput, name: String, clock: PersonClock, texts: PersonTexts): List<PersonItem> {
        val row = input.sessions.row(input.id)?.takeIf { input.running && input.sessions.enabled }
        val text = when {
            // Stopped, or not read yet: keys always change, and that is all that is known.
            row == null -> texts.text(PersonMsg.KEYS_CHANGE)
            row.session == "established" -> texts.text(PersonMsg.KEYS_CHANGE)
            row.session == "started" -> texts.text(PersonMsg.KEYS_STARTING, name)
            row.conversation == "secure" -> texts.text(PersonMsg.KEYS_NEXT)
            else -> texts.text(PersonMsg.KEYS_NOT_YET)
        }
        val items = mutableListOf<PersonItem>(PersonItem.Fact("keys", texts.text(PersonMsg.ENCRYPTION_TITLE), text))
        if (row == null) return items
        row.request?.let { request ->
            items += if (!request.approved) PersonItem.Need("restart-request", texts.text(PersonMsg.NEED_RESTART, name),
                texts.text(PersonMsg.ANSWER), PersonAction.ANSWER_RESTART)
            else PersonItem.Note("restart-approved", texts.text(PersonMsg.REQUEST_APPROVED, clock.whenAt(request.receivedMs), name))
            if (request.firstFlight == "fallback") items += PersonItem.Note("restart-request-fallback", texts.text(PersonMsg.FALLBACK_NOTE))
        }
        row.pending?.let { items += PersonItem.Note("restart-pending", texts.text(PersonMsg.RESTART_PENDING, name, clock.whenAt(it.sinceMs))) }
        if (row.peerSilent) items += PersonItem.Note("peer-silent", texts.text(PersonMsg.PEER_SILENT, name), PersonTone.ATTENTION)
        items += PersonItem.Strict("strict", texts.text(PersonMsg.STRICT_TITLE),
            texts.text(if (row.strict) PersonMsg.STRICT_ON else PersonMsg.STRICT_OFF, name), row.strict,
            texts.text(if (row.strict) PersonMsg.STRICT_STATE_ON else PersonMsg.STRICT_STATE_OFF))
        // The history, newest first. The node keeps the last 8.
        for (mark in row.restarts.asReversed()) {
            val at = clock.whenAt(mark.atMs)
            val line = if (mark.how == "lost") texts.text(PersonMsg.LOST, at) else texts.text(PersonMsg.RESTARTED, at, name)
            val fallback = if (mark.how != "lost" && mark.firstFlight == "fallback") " " + texts.text(PersonMsg.FALLBACK_NOTE) else ""
            items += PersonItem.Note("restart:${mark.seq}:${mark.atMs}", line + fallback)
        }
        if (row.restarts.any { it.how != "lost" }) items += PersonItem.Note("restart-advice", texts.text(PersonMsg.UNEXPECTED, name))
        return items
    }

    // The list of people.

    sealed interface PeopleItem {
        val key: String
        data class Person(override val key: String, val id: String, val name: String, val text: String?,
                          val description: String, val attention: Boolean = false) : PeopleItem
        data class Heading(override val key: String, val text: String) : PeopleItem
        data class Note(override val key: String, val text: String) : PeopleItem
    }

    /**
     * Everybody the owner added, by name, then the blocked ones, which the Network screen leaves out. A tap on a person
     * opens their page; nothing on the list blocks or unblocks. [problem] is a contact that cannot be used; [sections]
     * is null until something was read, and [failed] says why the last read failed.
     */
    fun people(
        sections: ContactBlocks.Sections?,
        problem: String?,
        texts: PersonTexts,
        failed: String? = null,
        flow: (String?, String?) -> ContactFlowStatus = { _, _ -> ContactFlowStatus() },
    ): List<PeopleItem> {
        val items = mutableListOf<PeopleItem>()
        // A read that failed is said above what was read before, which stays; it is tried again.
        failed?.let { items += PeopleItem.Note("failed", texts.text(PersonMsg.PEOPLE_FAILED, it)) }
        if (sections == null) return items
        problem?.let { items += PeopleItem.Note("problem", it) }
        if (sections.active.isEmpty()) items += PeopleItem.Note("empty", texts.text(
            if (sections.blocked.any { it.key != null }) PersonMsg.PEOPLE_ALL_BLOCKED else PersonMsg.PEOPLE_EMPTY))
        fun badges(status: ContactFlowStatus, savedName: String?): List<String> = buildList {
            if (status.oneSided) add(texts.text(PersonMsg.ONE_SIDED_BADGE))
            if (status.finishing) add(texts.text(PersonMsg.FINISHING_BADGE))
            if (status.waitingForPhone) add(if (savedName != null) texts.text(PersonMsg.WAITING_FOR_PHONE_NAMED,
                FeedText.bidiWrap(savedName)) else texts.text(PersonMsg.WAITING_FOR_PHONE_UNNAMED))
        }
        for (entry in sections.active) {
            val name = name(entry.id, PersonInput.Known(entry.key, entry.name, false))
            val status = flow(entry.key, entry.id)
            val marks = badges(status, entry.name)
            val text = marks.joinToString(" · ").ifEmpty { null }
            items += PeopleItem.Person("person:${entry.id}", entry.id, name, text,
                listOfNotNull(name, text).joinToString(", "), marks.isNotEmpty())
        }
        if (sections.blocked.isNotEmpty()) {
            items += PeopleItem.Heading("blocked", texts.text(PersonMsg.PEOPLE_BLOCKED))
            items += PeopleItem.Note("blocked-note", texts.text(PersonMsg.PEOPLE_BLOCKED_NOTE))
            for (entry in sections.blocked) {
                val name = name(entry.id, PersonInput.Known(entry.key, entry.name, true))
                val marks = if (entry.key != null) badges(flow(entry.key, entry.id), entry.name) else emptyList()
                val notContact = if (entry.key == null) texts.text(PersonMsg.PEOPLE_NOT_CONTACT) + ". " + texts.text(PersonMsg.BLOCKED_MEMBER) else null
                val text = (listOfNotNull(notContact) + marks).joinToString(" · ").ifEmpty { null }
                items += PeopleItem.Person("blocked:${entry.id}", entry.id, name, text,
                    listOfNotNull(texts.text(PersonMsg.PEOPLE_BLOCKED_DESCRIPTION, name), text).joinToString(". "), marks.isNotEmpty())
            }
        }
        return items
    }

    /** "12:29" today, "yesterday", the weekday within a week, then the date. */
    private class PersonClock(private val times: NetworkTimes, private val now: Long, private val texts: PersonTexts) {
        private val clock = DateTimeFormatter.ofPattern(if (times.is24Hour) "H:mm" else "h:mm a", times.locale)
        private val date = DateTimeFormatter.ofLocalizedDate(FormatStyle.MEDIUM).withLocale(times.locale)
        private fun at(ms: Long) = Instant.ofEpochMilli(ms).atZone(times.zone)
        private fun daysAgo(ms: Long) = at(now).toLocalDate().toEpochDay() - at(ms).toLocalDate().toEpochDay()

        fun whenAt(ms: Long): String = when (daysAgo(ms)) {
            in Long.MIN_VALUE..0 -> clock.format(at(ms))
            1L -> texts.text(PersonMsg.YESTERDAY)
            in 2..WEEK_DAYS -> at(ms).dayOfWeek.getDisplayName(TextStyle.FULL, times.locale)
            else -> date.format(at(ms))
        }
    }
}

/**
 * The safety code as every page shows it: its 30 digits in six groups of five. The node sends the groups
 * with spaces between them, so anything but digits is left out before the digits are counted.
 */
internal fun safetyCodeGroups(code: String): List<String> = code.filter { it.isDigit() }.chunked(5)
