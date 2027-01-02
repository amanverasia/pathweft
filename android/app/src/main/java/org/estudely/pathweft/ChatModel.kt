package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject
import java.time.Instant
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.time.format.FormatStyle
import java.time.format.TextStyle
import java.util.Locale

/*
 * What one chat shows (D-56, mine/chat-light.png): the name and the path at the top, the messages, and for an own
 * message what happened to it. Worked out from the node's replies (a page of `personal_messages` or `group_messages`,
 * `network` for the one person of a personal chat, `group_reach` for a group), the names the owner gave and the time.
 * No Android types: GroupChatActivity only draws the result, and ChatModelTest checks every state.
 */

private fun long(from: JSONObject, key: String): Long? = if (from.has(key) && !from.isNull(key)) from.optLong(key) else null

private fun hop(hops: JSONArray?, index: Int): Int? =
    hops?.takeIf { it.length() > index && !it.isNull(index) }?.optInt(index, 0)?.takeIf { it >= 1 }

/** The path to the one person of a personal chat: their row in the node's `network` reply. */
internal data class ChatPersonReach(val path: Path?, val looking: Boolean, val reachedMs: Long?, val format: String? = null) {
    /** [over] is "bluetooth", "lan", "direct_wifi", "other" or "fixed"; [fewest] and [most] are the hops, an estimate. */
    data class Path(val over: String, val fewest: Int?, val most: Int?, val transport: String? = null)

    companion object {
        /**
         * The row of [contact] in a `network` reply. Asked with `contact`, the node sends only that row, and none for
         * somebody blocked or not a contact; an older node sends everybody, and the row is picked out here.
         */
        fun parse(result: JSONObject, contact: String): ChatPersonReach? {
            val people = result.optJSONArray("people") ?: return null
            for (index in 0 until people.length()) {
                val row = people.optJSONObject(index) ?: continue
                if (row.optString("id") != contact) continue
                val path = row.optJSONObject("path")?.let { found ->
                    val hops = found.optJSONArray("hops")
                    val over = found.optNonEmptyString("over") ?: ""
                    val transport = found.optNonEmptyString("transport")
                    Path(over.ifEmpty { "other" }, hop(hops, 0), hop(hops, 1), transport)
                }
                val format = row.optString("format").takeIf { it == "older" || it == "newer" }
                return ChatPersonReach(path, row.optBoolean("looking"), long(row, "reached_ms"), format)
            }
            return null
        }
    }
}

/** How many of the other members of a group are in reach now (`group_reach`), and how many only by internet relay. */
internal data class ChatGroupReach(
    val total: Int, val inReach: Int, val byInternet: Int = 0, val internetOverLimit: Boolean = false,
) {
    companion object {
        fun parse(result: JSONObject): ChatGroupReach? {
            val members = result.optJSONArray("members")
            if (!result.has("total") && members == null) return null
            val listed = List(members?.length() ?: 0) { members!!.optJSONObject(it) }.filterNotNull()
            val total = (if (result.has("total")) result.optInt("total") else listed.size).coerceAtLeast(0)
            val inReach = if (result.has("in_reach")) result.optInt("in_reach") else listed.count { it.optBoolean("in_reach") }
            val overLimit = result.optBoolean("internet_over_limit")
            // A member counts by internet only when the node calls them reachable, they have no nearby path,
            // and the group is not too large for internet delivery (5E).
            val byInternet = if (overLimit) 0 else listed.count {
                it.optString("internet") == "reachable" && !it.optBoolean("in_reach")
            }
            return ChatGroupReach(total, inReach.coerceIn(0, total), byInternet, overLimit)
        }
    }
}

internal class ChatTimes(val zone: ZoneId, val locale: Locale, val is24Hour: Boolean)

/** The time of a message in words, as the chat bubble shows it (the clock words of [ChatTimes]). */
internal fun chatShortTime(ms: Long, times: ChatTimes, nowMs: Long, texts: ChatTexts): String {
    val minutes = DateTimeFormatter.ofPattern(if (times.is24Hour) "H:mm" else "h:mm a", times.locale)
    val at = Instant.ofEpochMilli(ms).atZone(times.zone)
    val now = Instant.ofEpochMilli(nowMs).atZone(times.zone)
    val days = at.toLocalDate().toEpochDay() - now.toLocalDate().toEpochDay()
    if (days <= 0) return minutes.format(at)
    val day = chatDayName(ms, nowMs, times, texts)
    return texts.text(ChatMsg.DAY_TIME, day, minutes.format(at))
}

/** The arrival time when it is not on the same day as sending, otherwise only the clock time. */
internal fun chatArrivalTime(ms: Long, sent: Long, times: ChatTimes, nowMs: Long, texts: ChatTexts): String {
    val minutes = DateTimeFormatter.ofPattern(if (times.is24Hour) "H:mm" else "h:mm a", times.locale)
    val at = Instant.ofEpochMilli(ms).atZone(times.zone)
    val sentAt = Instant.ofEpochMilli(sent).atZone(times.zone)
    if (at.toLocalDate() == sentAt.toLocalDate()) return minutes.format(at)
    return texts.text(ChatMsg.DAY_TIME, chatDayName(ms, nowMs, times, texts), minutes.format(at))
}

private fun chatDayName(ms: Long, nowMs: Long, times: ChatTimes, texts: ChatTexts): String {
    val at = Instant.ofEpochMilli(ms).atZone(times.zone)
    val now = Instant.ofEpochMilli(nowMs).atZone(times.zone)
    val days = at.toLocalDate().toEpochDay() - now.toLocalDate().toEpochDay()
    val day = DateTimeFormatter.ofPattern("d MMM", times.locale)
    val dayAndYear = DateTimeFormatter.ofPattern("d MMM yyyy", times.locale)
    return when (days) {
        in Long.MIN_VALUE..0 -> texts.text(ChatMsg.DAY_TODAY)
        1L -> texts.text(ChatMsg.DAY_YESTERDAY)
        in 2..6 -> at.dayOfWeek.getDisplayName(java.time.format.TextStyle.FULL, times.locale)
        else -> (if (at.year == now.year) day else dayAndYear).format(at)
    }
}

internal data class ChatInput(
    /** The node ID of the person, or the group's ID. */
    val id: String,
    val group: Boolean,
    /** The name the owner gave the person, or the group's name; null when there is none. */
    val name: String?,
    /** The owner's own node ID. */
    val me: String,
    /** The names the owner gave, by node ID: the authors of a group. */
    val names: Map<String, String>,
    /** Null until a page was read, and when it could not be read. */
    val page: GroupChat.Page?,
    /** The node runs. */
    val running: Boolean,
    /** Personal: the person's row; null when it is not known (no answer yet, not a contact). */
    val person: ChatPersonReach? = null,
    /** Group: null when it is not known (no answer yet, or an older node). */
    val members: ChatGroupReach? = null,
    /** The messages whose part "what happened to it" is open. */
    val opened: Set<String> = emptySet(),
    val older: Boolean = false,
    val newer: Boolean = false,
    /** Another page is being read: "Older messages" and "Newer messages" wait for it. */
    val paging: Boolean = false,
    /** A group in which the owner was the only member when it was opened. */
    val alone: Boolean = false,
    val nowMs: Long,
    val times: ChatTimes,
    /** Group (E-72): messages that arrived above messages that were there already and were not on screen yet. */
    val earlier: Int = 0,
    val internet: InternetModel,
    /** E-63: the owner never held a message, so the chat says below the newest one how to copy or report one. */
    val holdHint: Boolean = false,
    /** The photos of this chat from the node (P6); empty until the node answers, which is the common case today. */
    val photos: List<PhotoItem> = emptyList(),
    /**
     * Exclusive upper time border of this page's photos: [GroupChat.photoBorder] of the next newer page, read with
     * this page. [Long.MAX_VALUE] on the newest page, so a photo newer than the last text shows.
     */
    val photoUntilMs: Long = Long.MAX_VALUE,
    /** The pages of this chat from the node (E-142); empty until the node answers. */
    val pages: List<PageItem> = emptyList(),
    /** The message a search led here to (0.3.23): marked briefly; null in an ordinary chat. */
    val highlightedId: String? = null,
    /** Personal (0.3.23): the message being answered above the write box; null when not replying. */
    val replyTarget: ReplyTarget? = null,
)

/** The message the owner is answering (0.3.23): it names the original in this chat. */
internal data class ReplyTarget(val to: String, val mine: Boolean, val author: String, val preview: String)

/** What stands above the write box while replying (0.3.23). */
internal data class ReplyBar(val title: String, val preview: String)

/** The six reactions (0.3.23), by their numbers 1–6; 0 is no reaction, or removing the owner's. */
internal val REACTION_EMOJI = listOf("👍", "❤️", "😂", "😮", "😢", "🙏")

internal val REACTION_NAMES = listOf(
    ChatMsg.EMOJI_1, ChatMsg.EMOJI_2, ChatMsg.EMOJI_3, ChatMsg.EMOJI_4, ChatMsg.EMOJI_5, ChatMsg.EMOJI_6,
)

/** Colour means state: the path colour for a message on its way, the attention colour for one that waits. */
internal enum class ChatTone { SOFT, LIVE, ATTENTION }

/** What is drawn in front of the text below the name. */
internal sealed interface ChatHeaderLine {
    /** Nothing is known: nothing is drawn. */
    object None : ChatHeaderLine
    /** No path: one open grey ring. */
    object Away : ChatHeaderLine
    /** This phone and the person, with one ring for each device that every path of this length has to cross. */
    data class Path(val rings: Int) : ChatHeaderLine
    /** One dot per other member, filled when in reach. Empty with too many members to draw. */
    data class Members(val dots: List<Boolean>) : ChatHeaderLine
}

internal data class ChatHeader(val title: String, val line: ChatHeaderLine, val text: String?, val description: String)

/** The dot of one step of what happened to a message. */
internal enum class ChatDot { FILLED, RING_LIVE, RING_WAIT, RING_NONE, NONE }

/** One line of what happened: a dot on the line, maybe a time, the text and a second line. */
internal data class ChatStep(
    val dot: ChatDot, val time: String?, val text: String, val detail: String? = null,
    /** The line comes from the step above and goes on to the step below. */
    val joinAbove: Boolean = false, val joinBelow: Boolean = false,
)

/** What the menu of a held message offers (E-75); OPEN_LINK stands between Copy and Report (design B).
 *  In a one-to-one chat (0.3.23) REPLY stands first, below the row of emoji. */
internal enum class ChatOption { REPLY, COPY, OPEN_LINK, REPORT }

/** The quote above a message's text (0.3.23): [text] is null when the original is not available. [mine]
 *  says the original is this phone's owner's own, which is what a jump asks the node with. */
internal data class ChatQuote(
    val to: String, val mine: Boolean, val author: String, val text: String?,
    /** Shown to TalkBack as the quote's action; null when a tap does nothing (original missing). */
    val tapName: String?,
)

/** One reaction chip under a message (0.3.23): the emoji, how many of the two people chose it, and whose it is. */
internal data class ChatChip(
    val emoji: Int, val count: Int, val mine: Boolean, val waiting: Boolean,
    val label: String, val description: String,
)

internal sealed interface ChatItem {
    val key: String

    /** "Older messages" or "Newer messages"; not [enabled] while another page is being read. */
    data class Page(override val key: String, val label: String, val older: Boolean, val enabled: Boolean = true) : ChatItem
    data class Note(override val key: String, val text: String) : ChatItem
    /** Below the newest message (E-72): earlier messages arrived above it. A tap goes to the first of them. */
    data class Earlier(override val key: String, val text: String) : ChatItem
    data class Say(
        override val key: String,
        val id: String,
        val mine: Boolean,
        /** The author's name above the text: in a group, on the first of their messages in a row. */
        val author: String?,
        val text: String,
        val retracted: Boolean,
        /** The time, and for an own message how far it got. */
        val small: String,
        val tone: ChatTone,
        val warnings: List<String>,
        /** Another author than the message before: a little more room above. */
        val turn: Boolean,
        /** A tap opens what happened to it, and what can be done with it. */
        val opens: Boolean,
        val open: Boolean,
        /** It counts as read once it was seen. */
        val unread: Boolean,
        /** Report in the long-press menu: what the report is about. */
        val report: String?,
        val description: String,
        /** What TalkBack calls the tap. */
        val tapName: String?,
        /** Copy in the long-press menu (E-75): the text of the message alone, without name, time or warnings. */
        val copyText: String? = null,
        /** The whole addresses in the text (design B): empty for a retracted message. */
        val links: List<LinkText.Link> = emptyList(),
        /** The message a search opened this chat at (0.3.23): marked briefly, then unmarked. */
        val highlighted: Boolean = false,
        /** Personal (0.3.23): the original this message answers; null in groups and for ordinary messages. */
        val quote: ChatQuote? = null,
        /** Personal (0.3.23): the reaction chips under the bubble, in emoji order. */
        val chips: List<ChatChip> = emptyList(),
        /** Personal (0.3.23): the owner's own reaction on this message, 0 for none. */
        val ownReaction: Int = 0,
        /** Personal (0.3.23): holding offers the row of emoji (the other phone takes reactions, and this is
         *  not the owner's own message still on its way). */
        val reacts: Boolean = false,
        /** Personal (0.3.23): holding offers Reply (never on a retracted message, or in a group). */
        val canReply: Boolean = false,
    ) : ChatItem {
        /** What holding the message offers, in the order of its menu; nothing to hold when it is empty. */
        val options: List<ChatOption>
            get() = listOfNotNull(
                ChatOption.REPLY.takeIf { canReply },
                ChatOption.COPY.takeIf { copyText != null },
                ChatOption.OPEN_LINK.takeIf { links.isNotEmpty() },
                ChatOption.REPORT.takeIf { report != null },
            )
    }
    /** One photo (P6): the bubble in PhotoView.kt draws it; the author's name stands above it in a group. */
    data class Photo(
        override val key: String, val id: String, val mine: Boolean, val author: String?, val photo: PhotoItem,
    ) : ChatItem {
        val complete: Boolean get() = photo.complete
    }
    /** One page (E-142): the bubble in PageViews.kt draws it and opens the locked viewer. */
    data class SitePage(override val key: String, val item: PageItem) : ChatItem
    /** What happened to a message: below it, when it is open. */
    data class Trace(
        override val key: String, val id: String, val mine: Boolean, val steps: List<ChatStep>, val footer: String,
        val retract: Boolean,
    ) : ChatItem
}

internal data class ChatScreen(
    val header: ChatHeader, val items: List<ChatItem>, val hint: String,
    /** Personal (0.3.23): the bar above the write box while replying; null when not replying. */
    val replyBar: ReplyBar? = null,
)

/** Every text of the chat. The Android side reads them from `res/values/chat_screen.xml` (see ChatText.kt). */
internal enum class ChatMsg {
    INTERNET_INVITE,
    INTERNET_SIZE,
    INTERNET_NONE,
    INTERNET_LEFT,
    STATUS_WAITING_RECIPIENT,
    DESC_INTERNET,
    LINK_INTERNET,
    HEADER_DIRECT, HEADER_HOPS, HEADER_THROUGH_OTHERS, HEADER_IN_REACH, HEADER_FIXED, HEADER_WITH_LINK, HEADER_LOOKING, HEADER_NO_PATH,
    HEADER_LAST_REACHED, HEADER_OFF, HEADER_MEMBERS, HEADER_MEMBERS_INTERNET, HEADER_ALONE, YESTERDAY, FORMAT_OLDER, FORMAT_NEWER,
    DESC_IN_REACH_PATH, DESC_AWAY, DESC_AWAY_LOOKING, DESC_AWAY_REACHED, DESC_OFF, DESC_GROUP, DESC_GROUP_INTERNET, DESC_GROUP_ALONE,
    PATH_DIRECT, PATH_ONE_DEVICE, PATH_OTHER_DEVICES, PATH_THROUGH_OTHERS, PATH_FIXED, PATH_WITH_LINK,
    LINK_BLUETOOTH, LINK_SAME_WIFI, LINK_WIFI_AWARE, LINK_WIFI_DIRECT, LINK_DIRECT_WIFI, LINK_OTHER,
    STATUS_WAITING, STATUS_ON_ITS_WAY, STATUS_DELIVERED, STATUS_DELIVERED_SOME, STATUS_NOT_DELIVERED, STATUS_NOT_CONFIRMED, STATUS_CANCELLED,
    STATUS_SAVED_HERE, TIME_AND_STATUS, DAY_TIME, DAY_TODAY, DAY_YESTERDAY, SENT_ARRIVED,
    SENT, SENT_BLUETOOTH, SENT_WIFI, SENT_OTHER, SENT_FIXED, SENT_MAILBOX, SENT_INTERNET,
    THROUGH_DIRECT, THROUGH_ONE, THROUGH_MANY, THROUGH_OTHERS, THROUGH_UNKNOWN,
    CONFIRMED, NOT_CONFIRMED, WAITS_FOR_PATH, ABOUT_TO_GO_OUT, EXPIRED, GAVE_UP, CANCELLED, STATE_UNKNOWN,
    MEMBER_ON_ITS_WAY, MEMBER_WAITING, MEMBER_WAITING_RECIPIENT, MEMBER_INTERNET_NONE, MEMBER_INTERNET_SIZE,
    MEMBER_EXPIRED, MEMBER_CANCELLED, MEMBER_REMOVED, MEMBER_SKIPPED, MEMBER_UNKNOWN,
    DETAIL_SENT, DETAIL_SENT_AT, DETAIL_MAILBOX, DETAIL_MAILBOX_AT, DETAIL_THROUGH, DETAIL_CONFIRMED,
    OVER_BLUETOOTH, OVER_WIFI, OVER_OTHER, OVER_FIXED, OVER_INTERNET,
    SEALED, SEALED_UNKNOWN, CONFIRMED_AFTER, GOES_OUT_BY_ITSELF, RECEIVED, HISTORY_UNAVAILABLE, SAVED_HERE_ONLY,
    RECEIPTS, RETRACTED, YOU, EMPTY, NO_PEERS, RETURN_GAP, OLDER, NEWER, HINT, HOLD_HINT, HOLD_HINT_REPLY, UNNAMED_PERSON,
    DESC_SAY, TAP_OPEN, TAP_CLOSE, TAP_OPEN_RECEIVED, TAP_CLOSE_RECEIVED, TAP_OPEN_LINK,
    REPLY, REPLYING_TO, CANCEL_REPLY, ORIGINAL_MISSING, GO_TO_ORIGINAL,
    REPLY_DESC, REPLY_DESC_OWN, REACTION_FAILED, REACTIONS, REMOVE_MINE, REACTIONS_DESC, REACTION_YOURS, CHIP_YOURS, WAITING_APPEND,
    WAITING_WORD, EMOJI_1, EMOJI_2, EMOJI_3, EMOJI_4, EMOJI_5, EMOJI_6, EMOJI_SELECTED,
    REACTION_NOT_DELIVERED, MESSAGE_GONE, REPLY_NOT_HERE,
}

/** Texts the chat shares with other screens keep the names they had; every other one is "chat_screen_" + its name. */
internal val CHAT_SHARED_TEXTS: Map<ChatMsg, String> = mapOf(
    ChatMsg.RETRACTED to "group_chat_retracted",
    ChatMsg.RECEIPTS to "chat_receipts",
    ChatMsg.YOU to "group_chat_author",
    ChatMsg.EMPTY to "group_chat_empty",
    ChatMsg.NO_PEERS to "group_chat_no_peers",
    ChatMsg.RETURN_GAP to "group_chat_return_gap",
    ChatMsg.OLDER to "group_chat_older",
    ChatMsg.NEWER to "group_chat_newer",
    ChatMsg.TAP_OPEN_LINK to "link_menu",
)

internal fun chatTextName(id: ChatMsg): String = CHAT_SHARED_TEXTS[id] ?: ("chat_screen_" + id.name.lowercase())
internal fun chatPluralName(id: ChatPlural): String = "chat_screen_" + id.name.lowercase()

/** The texts with a number in them: the form follows the number. */
internal enum class ChatPlural { SECONDS, MINUTES, HOURS, DAYS, EARLIER }

internal interface ChatTexts {
    fun text(id: ChatMsg, vararg args: Any): String
    fun plural(id: ChatPlural, count: Int, vararg args: Any): String
}

/** The title of a chat page, shared by the header and the photo page ("To <name>"). */
internal object ChatTitles {
    /**
     * A direct chat's name: the contact's saved name once loaded, else the name passed when the chat was opened
     * (a Chats or Network row, a person page). Saved names win over a short ID passed by an older row.
     */
    fun direct(names: Map<String, String>, id: String, passed: String?): String? =
        names[id]?.takeIf { it.isNotBlank() } ?: passed?.takeIf { it.isNotBlank() }
}

internal object ChatModel {
    /** So many members are drawn as dots; with more, only the numbers are said. */
    const val MOST_DOTS = 5
    /** So many devices in between are drawn on the line at the top, as on the Network screen. */
    private const val MOST_RINGS = 3

    fun build(input: ChatInput, texts: ChatTexts): ChatScreen {
        val clock = Clock(input.times, input.nowMs, texts)
        val title = title(input)
        return ChatScreen(header(input, title, clock, texts), items(input, title, clock, texts),
            texts.text(ChatMsg.HINT, title), replyBar(input, texts))
    }

    /**
     * The bar above the write box while replying (0.3.23, personal chats only). The author and the first
     * line of the original come from other people: both are direction-isolated where they are put into the
     * words.
     */
    private fun replyBar(input: ChatInput, texts: ChatTexts): ReplyBar? {
        val target = input.replyTarget ?: return null
        if (input.group) return null
        val author = FeedText.bidiWrap(FeedText.clean(target.author, GroupsUse.NAME_CAP))
        val firstLine = FeedText.bidiWrap(target.preview.lineSequence().firstOrNull().orEmpty())
        return ReplyBar(texts.text(ChatMsg.REPLYING_TO, author), firstLine)
    }

    /** The parts of the reaction details of a personal message (0.3.23): "👍 You, ❤️ Ali", the owner's first
     *  within one emoji, in emoji order; a change still on its way says so. Names are direction-isolated. */
    fun reactionDetails(reactions: GroupChat.Reactions?, peerName: String, texts: ChatTexts): String {
        if (reactions == null) return ""
        val you = texts.text(ChatMsg.YOU)
        val peer = FeedText.bidiWrap(FeedText.clean(peerName, GroupsUse.NAME_CAP))
        val parts = (1..6).mapNotNull { emoji ->
            val who = when {
                reactions.own == emoji && reactions.peer == emoji ->
                    "$you, $peer"
                reactions.own == emoji -> you + if (reactions.ownWaiting) " (${texts.text(ChatMsg.WAITING_WORD)})" else ""
                reactions.peer == emoji -> peer
                else -> null
            }
            who?.let { "${REACTION_EMOJI[emoji - 1]} $it" }
        }
        return parts.joinToString(", ")
    }

    /** The name, or the start of the ID when there is none. */
    fun title(input: ChatInput): String = name(input.id, input.name)

    fun name(id: String, name: String?): String =
        name?.let { FeedText.clean(it, GroupsUse.NAME_CAP) }?.takeIf { it.isNotBlank() } ?: SavedMessages.shortId(id)

    /** An older node refuses a field or a request that it does not know; the screen then does without it. */
    fun olderNode(reply: JSONObject): Boolean =
        !reply.optBoolean("ok") && reply.optString("error").let { "unknown field" in it || "unknown variant" in it }

    /** `group_reach` for a group that the owner left, or that is gone: no dots then, only the name. */
    fun groupRefused(reply: JSONObject): Boolean = !reply.optBoolean("ok") &&
        reply.optString("error").lowercase().let { "not a member" in it || "not_a_member" in it || "not_member" in it || "unknown group" in it }

    // The top.

    private fun header(input: ChatInput, title: String, clock: Clock, texts: ChatTexts): ChatHeader {
        val unnamed = !input.group &&
            input.name?.let { FeedText.clean(it, GroupsUse.NAME_CAP) }?.takeIf { it.isNotBlank() } == null
        val shownTitle = if (unnamed) texts.text(ChatMsg.UNNAMED_PERSON) else title
        fun withId(text: String?): String? = if (!unnamed) text else {
            val id = SavedMessages.shortId(input.id)
            if (text.isNullOrEmpty()) id else texts.text(ChatMsg.HEADER_WITH_LINK, id, text)
        }
        if (!input.running) return ChatHeader(shownTitle, ChatHeaderLine.Away, withId(texts.text(ChatMsg.HEADER_OFF)),
            texts.text(ChatMsg.DESC_OFF, shownTitle))
        if (input.group) {
            val reach = input.members ?: return ChatHeader(shownTitle, ChatHeaderLine.None, null, shownTitle)
            if (reach.total == 0) return ChatHeader(shownTitle, ChatHeaderLine.None, texts.text(ChatMsg.HEADER_ALONE),
                texts.text(ChatMsg.DESC_GROUP_ALONE, shownTitle))
            val dots = if (reach.total <= MOST_DOTS) List(reach.total) { it < reach.inReach } else emptyList()
            if (reach.byInternet > 0) return ChatHeader(shownTitle, ChatHeaderLine.Members(dots),
                texts.text(ChatMsg.HEADER_MEMBERS_INTERNET, reach.inReach, reach.total, reach.byInternet),
                texts.text(ChatMsg.DESC_GROUP_INTERNET, shownTitle, reach.inReach, reach.total, reach.byInternet))
            return ChatHeader(shownTitle, ChatHeaderLine.Members(dots), texts.text(ChatMsg.HEADER_MEMBERS, reach.inReach, reach.total),
                texts.text(ChatMsg.DESC_GROUP, shownTitle, reach.inReach, reach.total))
        }
        val person = input.person ?: return ChatHeader(shownTitle, ChatHeaderLine.None, withId(null), shownTitle)
        val path = person.path
        if (path == null) {
            if (input.internet.reaches(input.id)) return ChatHeader(shownTitle, ChatHeaderLine.Away,
                withId(texts.text(ChatMsg.LINK_INTERNET)), texts.text(ChatMsg.DESC_INTERNET, shownTitle))
            val reached = person.reachedMs?.let { clock.whenReached(it) }
            return when {
                person.looking -> ChatHeader(shownTitle, ChatHeaderLine.Away, withId(texts.text(ChatMsg.HEADER_LOOKING)),
                    texts.text(ChatMsg.DESC_AWAY_LOOKING, shownTitle))
                reached != null -> ChatHeader(shownTitle, ChatHeaderLine.Away, withId(texts.text(ChatMsg.HEADER_LAST_REACHED, reached)),
                    texts.text(ChatMsg.DESC_AWAY_REACHED, shownTitle, reached))
                else -> ChatHeader(shownTitle, ChatHeaderLine.Away, withId(texts.text(ChatMsg.HEADER_NO_PATH)),
                    texts.text(ChatMsg.DESC_AWAY, shownTitle))
            }
        }
        return ChatHeader(shownTitle, ChatHeaderLine.Path(rings(path)), withId(pathText(path, texts)),
            texts.text(ChatMsg.DESC_IN_REACH_PATH, shownTitle, pathDescription(path, texts)))
    }

    private fun hops(fewest: Int?, most: Int?): Pair<Int, Int>? {
        val low = fewest?.takeIf { it >= 1 } ?: return null
        return low to maxOf(most ?: low, low)
    }

    private fun linkText(over: String, transport: String?, texts: ChatTexts): String = when (connectionLink(over, transport)) {
        ConnectionLink.BLUETOOTH -> texts.text(ChatMsg.LINK_BLUETOOTH)
        ConnectionLink.SAME_WIFI -> texts.text(ChatMsg.LINK_SAME_WIFI)
        ConnectionLink.WIFI_AWARE -> texts.text(ChatMsg.LINK_WIFI_AWARE)
        ConnectionLink.WIFI_DIRECT -> texts.text(ChatMsg.LINK_WIFI_DIRECT)
        ConnectionLink.DIRECT_WIFI -> texts.text(ChatMsg.LINK_DIRECT_WIFI)
        ConnectionLink.FIXED -> texts.text(ChatMsg.HEADER_FIXED)
        ConnectionLink.OTHER -> texts.text(ChatMsg.LINK_OTHER)
    }

    /** What the hops allow to say (as on the Network screen): nobody proves them, and a relay could lie. */
    private fun pathText(path: ChatPersonReach.Path, texts: ChatTexts): String {
        if (path.over == "fixed") return texts.text(ChatMsg.HEADER_FIXED)
        val link = linkText(path.over, path.transport, texts)
        val (fewest, most) = hops(path.fewest, path.most) ?: return texts.text(ChatMsg.HEADER_WITH_LINK, texts.text(ChatMsg.HEADER_IN_REACH), link)
        val base = when {
            fewest == 1 && most == 1 -> texts.text(ChatMsg.HEADER_DIRECT)
            fewest == most -> texts.text(ChatMsg.HEADER_HOPS, fewest)
            fewest >= 2 -> texts.text(ChatMsg.HEADER_THROUGH_OTHERS)
            else -> texts.text(ChatMsg.HEADER_IN_REACH)
        }
        return texts.text(ChatMsg.HEADER_WITH_LINK, base, link)
    }

    /** The same, in full words for TalkBack. */
    private fun pathDescription(path: ChatPersonReach.Path, texts: ChatTexts): String {
        if (path.over == "fixed") return texts.text(ChatMsg.PATH_FIXED)
        val link = linkText(path.over, path.transport, texts)
        val (fewest, most) = hops(path.fewest, path.most) ?: return link
        val base = when {
            fewest == 1 && most == 1 -> texts.text(ChatMsg.PATH_DIRECT)
            fewest == most -> texts.text(if (fewest == 2) ChatMsg.PATH_ONE_DEVICE else ChatMsg.PATH_OTHER_DEVICES, fewest)
            fewest >= 2 -> texts.text(ChatMsg.PATH_THROUGH_OTHERS)
            else -> null
        }
        return if (base != null) texts.text(ChatMsg.PATH_WITH_LINK, base, link) else link
    }

    /** Only what is certain is drawn: the devices that every path of this length has to cross. */
    private fun rings(path: ChatPersonReach.Path): Int {
        if (path.over == "fixed") return 0
        val (fewest, most) = hops(path.fewest, path.most) ?: return 0
        return if (fewest == 1 && most != 1) 0 else (fewest - 1).coerceIn(0, MOST_RINGS)
    }

    // The messages.

    private fun items(input: ChatInput, title: String, clock: Clock, texts: ChatTexts): List<ChatItem> {
        val page = input.page ?: return emptyList()
        val items = mutableListOf<ChatItem>()
        if (!input.group) {
            val format = page.format ?: input.person?.format
            if (format != null) {
                val text = when (format) {
                    "older" -> texts.text(ChatMsg.FORMAT_OLDER, FeedText.bidiWrap(title))
                    else -> texts.text(ChatMsg.FORMAT_NEWER, FeedText.bidiWrap(title))
                }
                items += ChatItem.Note("format", text)
            }
        }
        if (input.older) items += ChatItem.Page("older", texts.text(ChatMsg.OLDER), older = true, enabled = !input.paging)
        // Photos stand among the texts by their created_ms, and every photo belongs to exactly one page:
        // [this page's photo border, photoUntilMs) here, no lower bound on the oldest page, no upper bound on the
        // newest, and the border time belongs to the newer page (both pages use the same border).
        // A row without a time (an older node) stands on the newest page only, at the end, as photos did before.
        val lowMs = if (input.older) GroupChat.photoBorder(page) ?: Long.MIN_VALUE else Long.MIN_VALUE
        val span = input.photos.filter { photo ->
            if (photo.createdMs == 0L) !input.newer
            else photo.createdMs >= lowMs && photo.createdMs < input.photoUntilMs
        }
        val pageSpan = input.pages.filter { item ->
            if (item.createdMs == 0L) !input.newer
            else item.createdMs >= lowMs && item.createdMs < input.photoUntilMs
        }
        data class Pending(val ms: Long, val order: Int, val photo: PhotoItem? = null, val page: PageItem? = null)
        val pending = mutableListOf<Pending>()
        for (photo in span) pending += Pending(if (photo.createdMs == 0L) Long.MAX_VALUE else photo.createdMs, 0, photo = photo)
        for (item in pageSpan) pending += Pending(if (item.createdMs == 0L) Long.MAX_VALUE else item.createdMs, 1, page = item)
        pending.sortWith(compareBy({ it.ms }, { it.order }))
        fun emitPhoto(photo: PhotoItem) {
            items += ChatItem.Photo(
                "photo:${photo.id}", photo.id, photo.mine,
                author = if (input.group && !photo.mine) photo.peerName.takeIf { it.isNotBlank() } else null,
                photo = photo,
            )
        }
        fun emitPage(item: PageItem) {
            val peer = if (item.mine && input.group) "" else if (input.group) ChatModel.name(item.authorId, input.names[item.authorId])
                else ChatModel.name(input.id, input.name)
            val claimed = if (item.claim == "contact") item.claimContact?.let { contact ->
                if (contact == input.me) texts.text(ChatMsg.YOU)
                else PageModel.savedContactName(contact, input.names)
            } else null
            val named = item.copy(peerName = peer, claimName = claimed)
            items += ChatItem.SitePage(named.key, named)
        }
        fun emitNext(item: Pending) {
            if (item.photo != null) emitPhoto(item.photo) else emitPage(item.page!!)
        }
        if (page.messages.isEmpty() && pending.isEmpty()) items += ChatItem.Note("empty", texts.text(if (input.alone) ChatMsg.NO_PEERS else ChatMsg.EMPTY))
        val seen = HashMap<String, Int>()
        var before: String? = null
        val gaps = if (input.group) page.returnGaps.groupingBy { it }.eachCount() else emptyMap()
        // Keyed by the message below the divider, so a new arrival does not rebuild it (E-83 L6).
        fun showGaps(index: Int) {
            val below = page.messages.getOrNull(index)?.let { "${it.author}:${it.id}" } ?: "end"
            repeat(gaps[index] ?: 0) { number ->
                items += ChatItem.Note("gap:$below:$number", texts.text(ChatMsg.RETURN_GAP))
                before = null
            }
        }
        for ((index, message) in page.messages.withIndex()) {
            showGaps(index)
            while (pending.isNotEmpty() && pending.first().ms in 1..message.timeMs) {
                emitNext(pending.removeAt(0))
            }
            val base = "${message.author}:${message.id}"
            val copy = seen.merge(base, 1, Int::plus)!!
            val key = if (copy == 1) base else "$base:$copy"
            items += say(input, message, key, before, title, clock, texts)
            if (message.id in input.opened) trace(input, message, key, title, clock, texts)?.let { items += it }
            before = message.author
        }
        showGaps(page.messages.size)
        for (item in pending) emitNext(item)
        // Only below the newest message, where the person reads and where every one of them is above (E-72).
        if (input.group && input.earlier > 0 && !input.newer && page.messages.isNotEmpty()) {
            items += ChatItem.Earlier("earlier", texts.plural(ChatPlural.EARLIER, input.earlier, input.earlier))
        }
        // E-63: until the owner first holds a message, the way to report one is said where they read, once there is a
        // message to report on the newest page.
        if (input.holdHint && !input.newer && items.any { it is ChatItem.Say && ChatOption.REPORT in it.options }) {
            // The hint names what holding offers (0.3.23): Reply and the emoji row, Reply alone (the other
            // phone takes no reactions, or is not known to), or neither (an older node, a group).
            val said = items.filterIsInstance<ChatItem.Say>()
            val hint = if (!input.group && said.any { it.canReply }) ChatMsg.HOLD_HINT_REPLY else ChatMsg.HOLD_HINT
            items += ChatItem.Note("hold", texts.text(hint))
        }
        if (input.newer) items += ChatItem.Page("newer", texts.text(ChatMsg.NEWER), older = false, enabled = !input.paging)
        return items
    }

    private fun mine(input: ChatInput, message: GroupChat.Message) = message.author == input.me

    /** A name for a member or the author of a message: the name the owner gave, or the start of the ID. */
    private fun member(id: String, input: ChatInput): String = name(id, input.names[id])

    private fun opens(input: ChatInput, message: GroupChat.Message): Boolean =
        message.text != null && (mine(input, message) || (input.group && message.canRetract))

    private fun say(
        input: ChatInput, message: GroupChat.Message, key: String, before: String?, title: String, clock: Clock, texts: ChatTexts,
    ): ChatItem.Say {
        val mine = mine(input, message)
        val retracted = message.text == null
        val text = message.text ?: texts.text(ChatMsg.RETRACTED)
        val sent = message.sentAtMs?.takeIf { it > 0 }
        val shownAt = sent ?: message.timeMs
        val time = if (shownAt > 0) clock.short(shownAt) else ""
        val arrived = if (sent != null && message.timeMs - sent >= 300_000L)
            texts.text(ChatMsg.SENT_ARRIVED, time, clock.arrival(message.timeMs, sent))
            else time
        val detail = input.internet.detail(message.id, message.state, input.id, noPath(input))
        val (status, tone) = if (!mine || retracted) null to ChatTone.SOFT
            else if (input.group) groupStatus(message.deliveries, texts, input.internet, message.id)
            else if (detail == ChatMsg.INTERNET_LEFT) texts.text(ChatMsg.STATUS_WAITING_RECIPIENT) to ChatTone.LIVE
            else if (detail != null) texts.text(ChatMsg.STATUS_WAITING) to ChatTone.ATTENTION
            else personalStatus(message.state, texts, message.gaveUp || (message.state == "expired" && message.left != null), noPath(input))
        val small = when {
            status == null -> arrived
            arrived.isEmpty() -> status
            else -> texts.text(ChatMsg.TIME_AND_STATUS, arrived, status)
        }
        val name = if (mine) texts.text(ChatMsg.YOU) else if (input.group) member(message.author, input) else title
        val opens = opens(input, message)
        val open = opens && message.id in input.opened
        // Replies and reactions (0.3.23) are personal only.
        val undeliveredOwn = mine && message.state != "delivered"
        val canReply = !input.group && !retracted
        val reacts = !input.group && !retracted && !undeliveredOwn
        val quote = if (input.group) null else message.reply?.let { found ->
            val author = if (found.authorOwn) texts.text(ChatMsg.YOU) else title
            ChatQuote(found.to, found.authorOwn, author, found.text,
                if (found.state == "present" && found.text != null) texts.text(ChatMsg.GO_TO_ORIGINAL) else null)
        }
        val reactions = if (input.group) null else message.reactions
        val chips = reactions?.let { chipsOf(it, texts) }.orEmpty()
        // The quote is spoken before the message's own text, and only here: the quote box itself carries
        // no second copy of it for TalkBack (its tap action is named instead).
        val spoken = listOfNotNull(
            quote?.let { quoteSpoken(it, texts) },
            texts.text(ChatMsg.DESC_SAY, name, text),
            reactionsSpoken(reactions, chips, texts),
            small.takeIf { it.isNotEmpty() },
        ) + message.warnings
        val foundLinks = if (retracted) emptyList() else LinkText.find(message.text.orEmpty())
        return ChatItem.Say(
            key = key, id = message.id, mine = mine,
            author = if (input.group && !mine && before != message.author) member(message.author, input) else null,
            text = text, retracted = retracted, small = small, tone = tone, warnings = message.warnings,
            turn = before != null && before != message.author,
            opens = opens, open = open,
            unread = !mine && !retracted,
            report = if (mine || retracted) null else "person ${message.author}" + if (input.group) " in group ${input.id}" else "",
            copyText = message.text?.takeIf { it.isNotBlank() },
            links = foundLinks,
            highlighted = !retracted && message.id == input.highlightedId,
            quote = quote,
            chips = chips,
            ownReaction = reactions?.own ?: 0,
            reacts = reacts,
            canReply = canReply,
            description = sentences(spoken),
            tapName = when {
                // A bubble that opens nothing else: its double tap is named Open link (design B).
                !opens && foundLinks.isNotEmpty() -> texts.text(ChatMsg.TAP_OPEN_LINK)
                !opens -> null
                mine -> texts.text(if (open) ChatMsg.TAP_CLOSE else ChatMsg.TAP_OPEN)
                else -> texts.text(if (open) ChatMsg.TAP_CLOSE_RECEIVED else ChatMsg.TAP_OPEN_RECEIVED)
            },
        )
    }

    /** What TalkBack says for a quote (0.3.23): who wrote the original and its start, or that it is gone. */
    private fun quoteSpoken(quote: ChatQuote, texts: ChatTexts): String {
        val text = quote.text ?: return texts.text(ChatMsg.ORIGINAL_MISSING)
        val start = FeedText.bidiWrap(text.lineSequence().firstOrNull().orEmpty())
        return if (quote.mine) texts.text(ChatMsg.REPLY_DESC_OWN, start)
            else texts.text(ChatMsg.REPLY_DESC, FeedText.bidiWrap(quote.author), start)
    }

    /** The chips under a bubble (0.3.23), in emoji order: one per emoji either person chose. */
    private fun chipsOf(reactions: GroupChat.Reactions, texts: ChatTexts): List<ChatChip> =
        (1..6).mapNotNull { emoji ->
            val own = reactions.own == emoji
            val count = (if (own) 1 else 0) + (if (reactions.peer == emoji) 1 else 0)
            if (count == 0) null else {
                val name = texts.text(REACTION_NAMES[emoji - 1])
                val description = buildString {
                    append(name)
                    append(", ")
                    append(count)
                    if (own) append(texts.text(ChatMsg.CHIP_YOURS))
                    if (own && reactions.ownWaiting) append(texts.text(ChatMsg.WAITING_APPEND))
                }
                ChatChip(emoji, count, own, own && reactions.ownWaiting,
                    "${REACTION_EMOJI[emoji - 1]} $count", description)
            }
        }

    /** "Reactions: thumbs up 2, heart 1, yours thumbs up" (0.3.23); null when there are no reactions. */
    private fun reactionsSpoken(reactions: GroupChat.Reactions?, chips: List<ChatChip>, texts: ChatTexts): String? {
        if (reactions == null || chips.isEmpty()) return null
        val parts = chips.joinToString(", ") { chip ->
            "${texts.text(REACTION_NAMES[chip.emoji - 1]).lowercase()} ${chip.count}"
        }
        val yours = reactions.own.takeIf { it in 1..6 }?.let { own ->
            buildString {
                append(texts.text(ChatMsg.REACTION_YOURS, texts.text(REACTION_NAMES[own - 1]).lowercase()))
                if (reactions.ownWaiting) append(texts.text(ChatMsg.WAITING_APPEND))
            }
        }
        return texts.text(ChatMsg.REACTIONS_DESC, listOfNotNull(parts, yours).joinToString(", "))
    }

    /** The plain words for a refused reaction change (0.3.23), by the error's first name; null shows the node's own words. */
    fun reactionError(error: String): ChatMsg? = when {
        error.startsWith("reaction_not_delivered") -> ChatMsg.REACTION_NOT_DELIVERED
        error.startsWith("message_gone") -> ChatMsg.MESSAGE_GONE
        error.startsWith("reply_bad_target") -> ChatMsg.REPLY_NOT_HERE
        else -> null
    }

    /** [reactionError] in words; the node's own words when there is no plain version. Used for
     *  reaction refusals and for a reply the node refuses. */
    fun reactionErrorText(error: String, texts: ChatTexts): String? {
        val kind = reactionError(error) ?: return null
        return texts.text(kind)
    }

    /** The message a row's own buttons act on. */
    fun rowMessage(page: GroupChat.Page?, id: String, mine: Boolean, me: String): GroupChat.Message? =
        page?.messages?.firstOrNull { it.id == id && (it.author == me) == mine }

    /** What is said when a reaction change is refused. */
    fun reactionRefused(error: String, texts: ChatTexts): String =
        reactionErrorText(error, texts) ?: texts.text(ChatMsg.REACTION_FAILED)

    /** The person is known to have no path now: the node said so. Not known (no answer yet) is not "no path". */
    private fun noPath(input: ChatInput) = !input.group && input.person != null && input.person.path == null

    /**
     * "On its way" in the path colour, "waiting" in the attention colour. A text waits (on this phone, for a path) only
     * while the person has no path: one that is about to leave, in a pause between tries or sealed again after a new
     * session is queued as well, and it is on its way.
     */
    fun personalStatus(state: String?, texts: ChatTexts, gaveUp: Boolean = false, noPath: Boolean = false): Pair<String?, ChatTone> = when {
        // Sent, but no receipt came in its lifetime, and nothing sends it again: it may still have arrived.
        gaveUp -> texts.text(ChatMsg.STATUS_NOT_CONFIRMED) to ChatTone.ATTENTION
        else -> personalState(state, texts, noPath)
    }

    private fun personalState(state: String?, texts: ChatTexts, noPath: Boolean): Pair<String?, ChatTone> = when (state) {
        "queued" -> if (noPath) texts.text(ChatMsg.STATUS_WAITING) to ChatTone.ATTENTION else texts.text(ChatMsg.STATUS_ON_ITS_WAY) to ChatTone.LIVE
        "in_flight", "unconfirmed" -> texts.text(ChatMsg.STATUS_ON_ITS_WAY) to ChatTone.LIVE
        "delivered" -> texts.text(ChatMsg.STATUS_DELIVERED) to ChatTone.SOFT
        "expired" -> texts.text(ChatMsg.STATUS_NOT_DELIVERED) to ChatTone.ATTENTION
        "cancelled" -> texts.text(ChatMsg.STATUS_CANCELLED) to ChatTone.SOFT
        else -> null to ChatTone.SOFT
    }

    /**
     * The same for a group, over the copies of all members. Only confirmed copies count as delivered. When nobody has
     * it yet and every copy still out is at an internet relay (5E, `group_deliveries`), it says that instead.
     */
    fun groupStatus(
        copies: List<GroupChat.Copy>?, texts: ChatTexts, internet: InternetModel? = null, message: String? = null,
    ): Pair<String?, ChatTone> {
        if (copies == null) return null to ChatTone.SOFT
        if (copies.isEmpty()) return texts.text(ChatMsg.STATUS_SAVED_HERE) to ChatTone.SOFT
        val delivered = copies.count { it.state == "delivered" }
        val moving = copies.any { it.state == "in_flight" || it.state == "unconfirmed" }
        val waiting = copies.any { it.state == "queued" }
        // Every copy still out waits for its recipient at a relay: only an internet status says so, and a copy that
        // the group outbox calls delivered, expired, cancelled or skipped keeps its own text (5E). A copy handed to a
        // relay is "unconfirmed", so it counts too; an in_flight copy never does, and keeps "On its way".
        val relayModel = internet
        val atRelays = message != null && relayModel != null && copies.all { it.state == "delivered" ||
            (it.state in setOf("queued", "unconfirmed") &&
                relayModel.groupDelivery(message, it.member) == "waiting_for_recipient") }
        return when {
            delivered == copies.size -> texts.text(ChatMsg.STATUS_DELIVERED) to ChatTone.SOFT
            delivered == 0 && atRelays -> texts.text(ChatMsg.STATUS_WAITING_RECIPIENT) to ChatTone.LIVE
            delivered == 0 && moving -> texts.text(ChatMsg.STATUS_ON_ITS_WAY) to ChatTone.LIVE
            delivered == 0 && waiting -> texts.text(ChatMsg.STATUS_WAITING) to ChatTone.ATTENTION
            delivered == 0 -> texts.text(ChatMsg.STATUS_NOT_DELIVERED) to ChatTone.ATTENTION
            else -> texts.text(ChatMsg.STATUS_DELIVERED_SOME, delivered, copies.size) to
                if (moving) ChatTone.LIVE else if (waiting) ChatTone.ATTENTION else ChatTone.SOFT
        }
    }

    // What happened to a message.

    private fun trace(input: ChatInput, message: GroupChat.Message, key: String, title: String, clock: Clock, texts: ChatTexts): ChatItem.Trace? {
        if (!opens(input, message)) return null
        val sealed = (message.sentAtMs?.takeIf { it > 0 } ?: message.timeMs).takeIf { it > 0 }
        val retract = input.group && message.canRetract
        if (!mine(input, message)) {
            val arrived = message.timeMs.takeIf { it > 0 }
            val footer = sentences(listOfNotNull(arrived?.let { texts.text(ChatMsg.RECEIVED, clock.precise(it)) }))
            return ChatItem.Trace("trace:$key", message.id, false, emptyList(), footer, retract)
        }
        val sealedText = sealed?.let { texts.text(ChatMsg.SEALED, clock.precise(it)) } ?: texts.text(ChatMsg.SEALED_UNKNOWN)
        if (!input.group) {
            val detail = input.internet.detail(message.id, message.state, input.id, noPath(input))
            if (detail != null) return ChatItem.Trace("trace:$key", message.id, true,
                listOf(ChatStep(ChatDot.RING_WAIT, null, texts.text(detail))), sealedText, false)
            val waits = message.state == "queued" && noPath(input)
            val steps = personalSteps(message, title, sealed, waits, clock, texts)
            val after = message.left?.atMs?.let { left -> message.confirmedMs?.takeIf { message.state == "delivered" && it >= left }?.let { it - left } }
            val footer = sentences(listOfNotNull(sealedText,
                after?.let { texts.text(ChatMsg.CONFIRMED_AFTER, duration(it, texts)) },
                texts.text(ChatMsg.GOES_OUT_BY_ITSELF).takeIf { waits }))
            return ChatItem.Trace("trace:$key", message.id, true, steps, footer, false)
        }
        val copies = message.deliveries
        val steps = copies.orEmpty().sortedWith(compareBy({ member(it.member, input).lowercase() }, { it.member }))
            .map { memberStep(it, member(it.member, input), sealed, clock, texts, input.internet, message.id) }
        val footer = sentences(listOfNotNull(sealedText,
            when {
                copies == null -> texts.text(ChatMsg.HISTORY_UNAVAILABLE)
                copies.isEmpty() -> texts.text(ChatMsg.SAVED_HERE_ONLY)
                else -> texts.text(ChatMsg.RECEIPTS)
            }))
        return ChatItem.Trace("trace:$key", message.id, true, steps, footer, retract)
    }

    private fun personalSteps(
        message: GroupChat.Message, name: String, sealed: Long?, waits: Boolean, clock: Clock, texts: ChatTexts,
    ): List<ChatStep> {
        val steps = mutableListOf<ChatStep>()
        message.left?.let { left ->
            steps += ChatStep(ChatDot.FILLED, left.atMs?.let { clock.precise(it, sealed) }, sentText(left.over, texts))
            through(left, texts)?.let { (rings, text) -> steps += ChatStep(if (rings) ChatDot.RING_LIVE else ChatDot.NONE, null, text) }
        }
        steps += when (message.state) {
            "delivered" -> ChatStep(ChatDot.FILLED, message.confirmedMs?.let { clock.precise(it, sealed) }, texts.text(ChatMsg.CONFIRMED, name))
            "in_flight", "unconfirmed" ->
                if (message.gaveUp) ChatStep(ChatDot.RING_NONE, null, texts.text(ChatMsg.GAVE_UP))
                else ChatStep(ChatDot.RING_LIVE, null, texts.text(ChatMsg.NOT_CONFIRMED))
            // Queued with a path: about to leave, or between tries; then it went out before and only waits for its receipt.
            "queued" -> when {
                waits -> ChatStep(ChatDot.RING_WAIT, null, texts.text(ChatMsg.WAITS_FOR_PATH, name))
                message.left != null -> ChatStep(ChatDot.RING_LIVE, null, texts.text(ChatMsg.NOT_CONFIRMED))
                else -> ChatStep(ChatDot.RING_LIVE, null, texts.text(ChatMsg.ABOUT_TO_GO_OUT))
            }
            // A text that left and was sealed again before it expired may have arrived: only "not confirmed" is true.
            "expired" -> ChatStep(ChatDot.RING_NONE, null, texts.text(if (message.left != null) ChatMsg.GAVE_UP else ChatMsg.EXPIRED))
            "cancelled" -> ChatStep(ChatDot.RING_NONE, null, texts.text(ChatMsg.CANCELLED))
            else -> ChatStep(ChatDot.RING_NONE, null, texts.text(ChatMsg.STATE_UNKNOWN))
        }
        return steps.mapIndexed { index, step -> step.copy(joinAbove = index > 0, joinBelow = index < steps.lastIndex) }
    }

    private fun sentText(over: String?, texts: ChatTexts): String = texts.text(when (over) {
        "bluetooth" -> ChatMsg.SENT_BLUETOOTH
        "lan", "direct_wifi" -> ChatMsg.SENT_WIFI
        "other" -> ChatMsg.SENT_OTHER
        "fixed" -> ChatMsg.SENT_FIXED
        "mailbox" -> ChatMsg.SENT_MAILBOX
        "internet" -> ChatMsg.SENT_INTERNET
        else -> ChatMsg.SENT
    })

    /**
     * What lay between when it was first sent, with the same care as the Network screen: "Direct" only when one link is
     * the only length that fits, a number only when one number fits, and never whose device it was. It is an estimate,
     * and the copy that arrived may have gone another way. The first is true when a ring is drawn. Nothing for a fixed
     * route and a mailbox, which say no hops.
     */
    private fun through(left: GroupChat.Left, texts: ChatTexts): Pair<Boolean, String>? {
        if (left.over == "fixed" || left.over == "mailbox" || left.over == "internet") return null
        val (fewest, most) = hops(left.fewest, left.most) ?: return false to texts.text(ChatMsg.THROUGH_UNKNOWN)
        return when {
            fewest == 1 && most == 1 -> false to texts.text(ChatMsg.THROUGH_DIRECT)
            fewest == most && fewest == 2 -> true to texts.text(ChatMsg.THROUGH_ONE)
            fewest == most -> true to texts.text(ChatMsg.THROUGH_MANY, fewest - 1)
            fewest >= 2 -> true to texts.text(ChatMsg.THROUGH_OTHERS)
            else -> false to texts.text(ChatMsg.THROUGH_UNKNOWN)
        }
    }

    private fun memberStep(
        copy: GroupChat.Copy, name: String, sealed: Long?, clock: Clock, texts: ChatTexts,
        internet: InternetModel? = null, message: String? = null,
    ): ChatStep {
        // What the internet says about this member's copy (5E). The group outbox wins: a copy it calls delivered,
        // expired or cancelled keeps its own text, and a nearby exchange in flight is "on its way". A copy handed to a
        // relay is "unconfirmed" (the core's `internet_started`), so "waiting for recipient" covers that too;
        // "no_relay" and "size_failure" are said only while the copy is still queued.
        val relayed = if (message == null) null else internet?.groupDelivery(message, copy.member)
        val internetLine = relayed?.let {
            when {
                it == "waiting_for_recipient" && copy.state in setOf("queued", "unconfirmed") ->
                    texts.text(ChatMsg.MEMBER_WAITING_RECIPIENT, name)
                it == "no_relay" && copy.state == "queued" -> texts.text(ChatMsg.MEMBER_INTERNET_NONE, name)
                it == "size_failure" && copy.state == "queued" -> texts.text(ChatMsg.MEMBER_INTERNET_SIZE, name)
                else -> null
            }
        }
        val (dot, line) = if (internetLine != null) ChatDot.RING_WAIT to internetLine else when (copy.state) {
            "delivered" -> ChatDot.FILLED to texts.text(ChatMsg.CONFIRMED, name)
            "in_flight", "unconfirmed" -> ChatDot.RING_LIVE to texts.text(ChatMsg.MEMBER_ON_ITS_WAY, name)
            "queued" -> ChatDot.RING_WAIT to texts.text(ChatMsg.MEMBER_WAITING, name)
            "expired" -> ChatDot.RING_NONE to texts.text(ChatMsg.MEMBER_EXPIRED, name)
            "cancelled" -> ChatDot.RING_NONE to texts.text(ChatMsg.MEMBER_CANCELLED, name)
            "cancelled_removed" -> ChatDot.RING_NONE to texts.text(ChatMsg.MEMBER_REMOVED, name)
            "skipped" -> ChatDot.RING_NONE to texts.text(ChatMsg.MEMBER_SKIPPED, name)
            else -> ChatDot.RING_NONE to texts.text(ChatMsg.MEMBER_UNKNOWN, name)
        }
        val sent = copy.left?.let { left ->
            val at = left.atMs?.let { clock.precise(it, sealed) }
            val base = if (left.over == "mailbox") {
                if (at == null) texts.text(ChatMsg.DETAIL_MAILBOX) else texts.text(ChatMsg.DETAIL_MAILBOX_AT, at)
            } else {
                val over = when (left.over) {
                    "bluetooth" -> texts.text(ChatMsg.OVER_BLUETOOTH)
                    "lan", "direct_wifi" -> texts.text(ChatMsg.OVER_WIFI)
                    "other" -> texts.text(ChatMsg.OVER_OTHER)
                    "fixed" -> texts.text(ChatMsg.OVER_FIXED)
                    "internet" -> texts.text(ChatMsg.OVER_INTERNET)
                    else -> null
                }
                listOfNotNull(if (at == null) texts.text(ChatMsg.DETAIL_SENT) else texts.text(ChatMsg.DETAIL_SENT_AT, at), over).joinToString(" ")
            }
            listOfNotNull(base, through(left, texts)?.second?.let { texts.text(ChatMsg.DETAIL_THROUGH, it.lowercase()) }).joinToString("")
        }
        val confirmed = copy.confirmedMs?.takeIf { copy.state == "delivered" }?.let { texts.text(ChatMsg.DETAIL_CONFIRMED, clock.precise(it, sealed)) }
        val relayDetail = if (internetLine != null && relayed == "waiting_for_recipient") texts.text(ChatMsg.INTERNET_LEFT) else null
        val detail = if (relayDetail != null) relayDetail
            else listOfNotNull(sent, confirmed).takeIf { it.isNotEmpty() }?.let { sentences(it) }
        return ChatStep(dot, null, line, detail)
    }

    private fun duration(ms: Long, texts: ChatTexts): String {
        val seconds = (ms / 1000).coerceAtLeast(1)
        return when {
            seconds < 60 -> texts.plural(ChatPlural.SECONDS, seconds.toInt(), seconds)
            seconds < 3600 -> (seconds / 60).toInt().let { texts.plural(ChatPlural.MINUTES, it, it) }
            seconds < 86_400 -> (seconds / 3600).toInt().let { texts.plural(ChatPlural.HOURS, it, it) }
            else -> (seconds / 86_400).toInt().let { texts.plural(ChatPlural.DAYS, it, it) }
        }
    }

    /** Parts that end in a full stop each, without a second one after "?" or "!". */
    private fun sentences(parts: List<String>): String = parts.filter { it.isNotBlank() }.joinToString(" ") { part ->
        val trimmed = part.trim()
        if (trimmed.last() in ".?!…") trimmed else "$trimmed."
    }

    private class Clock(private val times: ChatTimes, private val now: Long, private val texts: ChatTexts) {
        private val minutes = DateTimeFormatter.ofPattern(if (times.is24Hour) "H:mm" else "h:mm a", times.locale)
        private val seconds = DateTimeFormatter.ofPattern(if (times.is24Hour) "H:mm:ss" else "h:mm:ss a", times.locale)
        private val day = DateTimeFormatter.ofPattern("d MMM", times.locale)
        private val dayAndYear = DateTimeFormatter.ofPattern("d MMM yyyy", times.locale)
        private val date = DateTimeFormatter.ofLocalizedDate(FormatStyle.MEDIUM).withLocale(times.locale)
        private fun at(ms: Long) = Instant.ofEpochMilli(ms).atZone(times.zone)
        private fun days(from: Long, to: Long) = at(to).toLocalDate().toEpochDay() - at(from).toLocalDate().toEpochDay()

        /** The day of [ms] in a few words: "Today", "Yesterday", a weekday within the week, then the date. */
        private fun dayName(ms: Long): String = when (days(ms, now)) {
            in Long.MIN_VALUE..0 -> texts.text(ChatMsg.DAY_TODAY)
            1L -> texts.text(ChatMsg.DAY_YESTERDAY)
            in 2..6 -> at(ms).dayOfWeek.getDisplayName(TextStyle.FULL, times.locale)
            else -> (if (at(ms).year == at(now).year) day else dayAndYear).format(at(ms))
        }

        /** The time of a message: the time today, otherwise with its day. */
        fun short(ms: Long): String =
            if (days(ms, now) <= 0) minutes.format(at(ms)) else texts.text(ChatMsg.DAY_TIME, dayName(ms), minutes.format(at(ms)))

        /** The arrival time: the clock time on the same day as sending, otherwise with its day. */
        fun arrival(ms: Long, sent: Long): String =
            if (days(ms, sent) == 0L) minutes.format(at(ms))
            else texts.text(ChatMsg.DAY_TIME, dayName(ms), minutes.format(at(ms)))

        /**
         * With seconds, for what happened to a message. The day is said when it is not the day of [reference]: the
         * footer says on which day the message was sealed, and a step only when it happened on another day.
         */
        fun precise(ms: Long, reference: Long? = now): String =
            if (days(ms, reference ?: now) == 0L) seconds.format(at(ms))
            else texts.text(ChatMsg.DAY_TIME, dayName(ms), seconds.format(at(ms)))

        /** "9:40" today, "yesterday", the weekday within a week, then the date: as on the Network screen. */
        fun whenReached(ms: Long): String = when (days(ms, now)) {
            in Long.MIN_VALUE..0 -> minutes.format(at(ms))
            1L -> texts.text(ChatMsg.YESTERDAY)
            in 2..6 -> at(ms).dayOfWeek.getDisplayName(TextStyle.FULL, times.locale)
            else -> date.format(at(ms))
        }
    }
}
