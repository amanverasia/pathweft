package org.estudely.pathweft

import org.json.JSONObject
import java.time.Instant
import java.time.format.DateTimeFormatter
import java.time.format.TextStyle

/*
 * What the Chats place shows (D-56): the personal chats and the groups of the built-in chat, newest first, each with
 * whom it reaches now. Worked out from the inbox (ChatInbox.Snapshot), the node's `network` reply (who has a path,
 * asked without `watching`, so nobody is looked for because this list is open) and its `group_reach` replies (which
 * members of a group are in reach). No Android types: the screen only draws the result, and JVM tests check every state.
 */

/**
 * The node's answer to `{"command":"group_reach","group":…}`: the other members of a group, and whether each is in
 * reach now by the same rule as the Network screen. [total] counts the other members, not this phone.
 */
internal data class GroupReach(
    val total: Int, val inReach: Int, val members: List<Member>,
    /** The node said the group is too large for internet delivery (5E): nobody counts as reached by internet. */
    val internetOverLimit: Boolean = false,
) {
    /**
     * [Member.internet] is the node's word that a member can take copies over internet relays ("reachable") or that
     * their side does not advertise internet groups yet ("needs_update"): their app may be old, or their update may
     * not have reached us. Only a reachable member without a nearby path counts, and only while the group is within
     * the internet size limit.
     */
    data class Member(
        val id: String, val contact: Boolean, val inReach: Boolean, val over: String?, val transport: String? = null,
        val internet: String? = null,
    )

    fun member(id: String): Member? = members.firstOrNull { it.id == id }

    /** How many members are reached by internet relays and not nearby now. */
    val byInternet: Int
        get() = if (internetOverLimit) 0 else members.count { it.internet == "reachable" && !it.inReach }

    companion object {
        /** The `result` of the reply. Null when it says nothing usable, so that no dot is drawn from a guess. */
        fun parse(result: JSONObject?): GroupReach? {
            if (result == null || !(result.has("total") || result.has("members"))) return null
            val rows = result.optJSONArray("members")
            val members = List(rows?.length() ?: 0) { rows?.optJSONObject(it) }.mapNotNull { row ->
                val id = row?.optString("id").orEmpty()
                if (row == null || id.isEmpty()) null
                else Member(id, row.optBoolean("contact"), row.optBoolean("in_reach"),
                    row.optNonEmptyString("over"), row.optNonEmptyString("transport"),
                    row.optNonEmptyString("internet"))
            }
            val total = if (result.has("total")) result.optInt("total") else members.size
            val inReach = if (result.has("in_reach")) result.optInt("in_reach") else members.count { it.inReach }
            if (total < 0 || inReach < 0) return null
            return GroupReach(total, inReach.coerceAtMost(total), members, result.optBoolean("internet_over_limit"))
        }

        /**
         * What a whole reply means for the dots of the Chats list. Only the node's word that the group is gone for this
         * person (left, removed, forgotten) takes the dots away; a busy or starting node, or an answer that cannot be
         * read, keeps what was known, and the group is asked again at the usual time.
         */
        fun answer(reply: JSONObject): ChatsReachAnswer {
            if (reply.optBoolean("ok")) return parse(reply.optJSONObject("result"))?.let { ChatsReachAnswer.Known(it) } ?: ChatsReachAnswer.Unknown
            val error = reply.optString("error")
            return if (GONE.any { it in error }) ChatsReachAnswer.Gone else ChatsReachAnswer.Unknown
        }

        /** The node's own words for a group that this person is not in (any more). */
        private val GONE = listOf("unknown group", "not a member of this group")
    }
}

/** One `group_reach` reply, as the Chats list uses it ([GroupReach.answer]). */
internal sealed interface ChatsReachAnswer {
    /** Who of the other members is in reach now. */
    data class Known(val reach: GroupReach) : ChatsReachAnswer
    /** The group is gone for this person: no dots. */
    object Gone : ChatsReachAnswer
    /** Busy, starting, or not readable: keep the last answer. */
    object Unknown : ChatsReachAnswer
}

internal data class ChatsInput(
    /** The node runs. The chats are kept by the running node, so without it there is no list. */
    val running: Boolean,
    /** The inbox; null until it was read, and when the last read failed. */
    val snapshot: ChatInbox.Snapshot?,
    /** A read failed, and the screen tries again. */
    val failed: Boolean = false,
    /** The names the owner gave, by node ID. */
    val names: Map<String, String> = emptyMap(),
    /** Whether each contact has a path now; null without an answer of the node, and a missing contact is not known. */
    val people: Map<String, Boolean>? = null,
    /** The answer of `group_reach` for each group that has one; a group without an answer gets no dots. */
    val reach: Map<String, GroupReach> = emptyMap(),
    /** Unblocked contacts, known also while the network is off; null until they were read. */
    val contacts: List<String>? = null,
    val notificationsOff: Boolean = false,
    val nowMs: Long,
    val times: NetworkTimes,
    /** What a group the person left says on its row (E-66); the Groups page's longer words without it. */
    val notMember: String? = null,
    val internet: ChatsInternet? = null,
    /** The fixed first row of Nearby (0.3.24); null when the row must not show. Its count never joins [ChatsScreen.unread]. */
    val nearby: NearbyRow? = null,
    /** Hide the Nearby row while the search panel is open. */
    val nearbyHidden: Boolean = false,
    /** Waiting incoming Ask-to-chat requests (`asks_waiting`); 0 hides the line. */
    val nearbyAsksWaiting: Int = 0,
    /** Optional follow-up text when no requests wait (e.g. yes_sent / expired yes_sent / unseen agreed). */
    val nearbyAsksNotice: String? = null,
    /** The update cleared old chats and contacts: one line above the empty list until dismissed or someone is added. */
    val freshNotice: Boolean = false,
)

/** The status and the review button supplied by the Chats page. */
internal data class ChatsInternet(val model: InternetModel, val requestText: String, val review: String)

internal enum class ChatAction { REVIEW_INVITATIONS, REVIEW_INTERNET_REQUESTS, REVIEW_NEARBY_ASKS, OPEN_NETWORK, ADD_PERSON, NOTIFICATION_SETTINGS, DISMISS_FRESH_NOTICE }

/** The colour of a short state: none, the path colour, or the attention colour. Never the only sign. */
internal enum class Ink { SOFT, LIVE, WAIT }

/** What is drawn before the name: who this chat reaches now. */
internal sealed interface Dots {
    /** Not known: nothing is drawn, rather than a guess. */
    object None : Dots
    /** One person: filled in reach, an empty ring without a path. */
    data class Person(val inReach: Boolean) : Dots
    /** One dot for each other member of a group, the ones in reach first. */
    data class Members(val inReach: Int, val total: Int) : Dots
    /** Too many members for a dot each: "3 of 12", in [text]. */
    data class Count(val inReach: Int, val total: Int, val text: String) : Dots
}

internal sealed interface ChatsItem {
    val key: String

    /** Something that waits for the owner, at the top: one sentence and one button. */
    data class Need(override val key: String, val text: String, val button: String, val action: ChatAction) : ChatsItem

    data class Chat(
        override val key: String,
        val chat: ChatKey,
        val name: String,
        val preview: String,
        val time: String,
        /** "On its way", "Waiting", …: what became of the owner's own last message, if anything is open. */
        val state: String?,
        val stateInk: Ink,
        /** The unread count as shown in its badge, or null. */
        val unread: String?,
        /** Something is unread: the name and the last message are drawn heavier. A muted chat is never fresh. */
        val fresh: Boolean,
        /** Muted on this phone (D-99): the bell after the name, a grey count, and no bold. */
        val muted: Boolean = false,
        val dots: Dots,
        /** What TalkBack says for the whole row. */
        val description: String,
    ) : ChatsItem

    data class Note(
        override val key: String, val text: String, val button: String? = null, val action: ChatAction? = null,
        val highlighted: Boolean = false,
    ) : ChatsItem

    /** "New group" and "Join a group" below the list. */
    data class Actions(override val key: String) : ChatsItem

    /** The fixed first row: Nearby. It never sorts among the chats and its count is grey, outside the badge. */
    data class Nearby(
        override val key: String,
        val preview: String,
        val time: String,
        /** "4 new" / "99+ new" in grey, or null. */
        val count: String?,
        val description: String,
    ) : ChatsItem
}

internal data class ChatsScreen(val items: List<ChatsItem>, val unread: Int, val contacts: List<String>)

/** Every text of the place. The Android side reads them from `res/values/chats.xml` ("chats_" and the name in lower case). */
internal enum class ChatsMsg {
    TITLE, NEW_CHAT, NEW_GROUP, JOIN_GROUP, REVIEW, OFF, OPEN_NETWORK, READING, PARTIAL, FRESH, FRESH_DISMISS, NOBODY, ADD_PERSON, EMPTY,
    ALERTS_OFF, OPEN_SETTINGS, ON_ITS_WAY, WAITING, NOT_DELIVERED, NOT_CONFIRMED, CANCELLED, DELIVERED, YESTERDAY, IN_REACH, NO_PATH,
    MEMBERS_COUNT, GROUP, MUTED, ONLY_YOU, NO_MESSAGES, WRITE_TO, NEARBY_TITLE, NEARBY_NEW_MANY,
    // The group pages (GroupPagesModel).
    GROUP_CALLED, INVITATION_FROM, INVITATION_TO, INVITATION_APP, INVITATION_NAMED, INVITATION_IN_APP, INVITATION_FROM_PERSON,
    GROUP_NO_NAME, GROUP_MEMBER, GROUP_NOT_MEMBER, GROUP_ONLY_YOU, GROUP_NOBODY_IN_REACH,
    MEMBER_YOU, MEMBER_ADMIN, MEMBER_THIS_PHONE, MEMBER_BLOCKED, MEMBER_IN_REACH, MEMBER_NO_PATH, MEMBER_INTRODUCED,
    MEMBER_NOT_CONTACT, MEMBER_INTRODUCED_BY_YOU, MEMBER_KEY, MEMBER_NEEDS_UPDATE,
    LINK_BLUETOOTH, LINK_SAME_WIFI, LINK_WIFI_AWARE, LINK_WIFI_DIRECT, LINK_DIRECT_WIFI, LINK_FIXED, LINK_OTHER, LINK_INTERNET,
    APP_UNKNOWN, APP_CHAT, APP_NAMED,
    GROUP_INTERNET_LIMIT, MEMBERS_IN_REACH_INTERNET,
}

internal enum class ChatsPlural { NEED_INVITATIONS, NEED_NEARBY_ASKS, MEMBERS_IN_REACH, MEMBERS_BY_INTERNET, UNREAD, KEY_CHANGES }

internal interface ChatsTexts {
    fun text(id: ChatsMsg, vararg args: Any): String
    fun plural(id: ChatsPlural, count: Int, vararg args: Any): String
}

internal object ChatsModel {
    /** So many members get a dot each; with more, the row says "3 of 12". */
    const val MOST_DOTS = 5
    private const val WEEK_DAYS = 6L
    private const val MOST_UNREAD = 99

    fun build(input: ChatsInput, texts: ChatsTexts): ChatsScreen {
        val items = mutableListOf<ChatsItem>()
        val snapshot = input.snapshot.takeIf { input.running }
        // An incomplete inbox may have failed to read the contacts too: then its empty list is no answer.
        val contacts = snapshot?.takeIf { !it.incomplete }?.contacts ?: input.contacts.orEmpty()
        snapshot?.invitations?.takeIf { it > 0 }?.let { count ->
            val names = snapshot.invitationNames
            val line = if (count == 1 && names != null) invitationLine(names, texts)
                else texts.plural(ChatsPlural.NEED_INVITATIONS, count, count)
            items += ChatsItem.Need("invitations", line, texts.text(ChatsMsg.REVIEW), ChatAction.REVIEW_INVITATIONS)
        }
        // Stopped, the service has no live count: the last one would only be old news.
        input.internet?.takeIf { input.running }?.let {
            if (it.model.enabled && it.model.requests > 0)
                items += ChatsItem.Need("internet-requests", it.requestText, it.review, ChatAction.REVIEW_INTERNET_REQUESTS)
        }
        if (!input.nearbyHidden) {
            if (input.nearbyAsksWaiting > 0) {
                items += ChatsItem.Need("nearby-asks",
                    texts.plural(ChatsPlural.NEED_NEARBY_ASKS, input.nearbyAsksWaiting, input.nearbyAsksWaiting),
                    texts.text(ChatsMsg.REVIEW), ChatAction.REVIEW_NEARBY_ASKS)
            } else if (!input.nearbyAsksNotice.isNullOrEmpty()) {
                items += ChatsItem.Need("nearby-asks", input.nearbyAsksNotice,
                    texts.text(ChatsMsg.REVIEW), ChatAction.REVIEW_NEARBY_ASKS)
            }
        }
        if (!input.running) {
            input.nearby?.takeIf { it.visible && !input.nearbyHidden }?.let { items.add(0, nearbyItem(it, null, texts)) }
            items += ChatsItem.Note("off", texts.text(ChatsMsg.OFF), texts.text(ChatsMsg.OPEN_NETWORK), ChatAction.OPEN_NETWORK)
            return ChatsScreen(items, 0, contacts)
        }
        when {
            // A failed read keeps the last list it had, and says that it is trying again.
            input.failed || snapshot?.incomplete == true -> items += ChatsItem.Note("partial", texts.text(ChatsMsg.PARTIAL))
            snapshot == null -> items += ChatsItem.Note("reading", texts.text(ChatsMsg.READING))
        }
        val clock = ListClock(input.times, input.nowMs, texts)
        // The fixed first row (section F): above every chat, and its unread count stays out of the badge.
        input.nearby?.takeIf { it.visible && !input.nearbyHidden }?.let { items.add(0, nearbyItem(it, clock, texts)) }
        snapshot?.rows?.forEach { items += chat(it, input, clock, texts) }
        if (snapshot != null && snapshot.rows.isEmpty() && !snapshot.incomplete) {
            if (input.freshNotice && contacts.isEmpty())
                items += ChatsItem.Note("fresh", texts.text(ChatsMsg.FRESH), texts.text(ChatsMsg.FRESH_DISMISS),
                    ChatAction.DISMISS_FRESH_NOTICE)
            items += if (contacts.isEmpty()) ChatsItem.Note("nobody", texts.text(ChatsMsg.NOBODY), texts.text(ChatsMsg.ADD_PERSON),
                ChatAction.ADD_PERSON, highlighted = true)
            else ChatsItem.Note("empty", texts.text(ChatsMsg.EMPTY), texts.text(ChatsMsg.ADD_PERSON), ChatAction.ADD_PERSON)
        }
        items += ChatsItem.Actions("actions")
        if (input.notificationsOff) {
            items += ChatsItem.Note("alerts-off", texts.text(ChatsMsg.ALERTS_OFF), texts.text(ChatsMsg.OPEN_SETTINGS),
                ChatAction.NOTIFICATION_SETTINGS)
        }
        return ChatsScreen(items, snapshot?.unread ?: 0, contacts)
    }

    /** The single app group invitation row: the app's name and the inviter's name where both are known (E-141). */
    private fun invitationLine(names: ChatInbox.InvitationNames, texts: ChatsTexts): String = when {
        names.app != null && names.inviter != null -> texts.text(ChatsMsg.INVITATION_NAMED, names.inviter, names.app)
        names.app != null -> texts.text(ChatsMsg.INVITATION_IN_APP, names.app)
        names.inviter != null -> texts.text(ChatsMsg.INVITATION_FROM_PERSON, names.inviter)
        else -> texts.plural(ChatsPlural.NEED_INVITATIONS, 1, 1)
    }

    private fun nearbyItem(row: NearbyRow, clock: ListClock?, texts: ChatsTexts): ChatsItem.Nearby {
        val title = texts.text(ChatsMsg.NEARBY_TITLE)
        val time = if (row.timeMs > 0) clock?.time(row.timeMs).orEmpty() else ""
        val count = row.countText(texts.text(ChatsMsg.NEARBY_NEW_MANY))
        return ChatsItem.Nearby("nearby", row.preview, time, count,
            sentences(title, row.preview, listOfNotNull(time.takeIf { it.isNotEmpty() }, count).joinToString(", ")))
    }

    /** The name of a person or group as the list shows it: the owner's name for a person, else the short ID. */
    fun name(row: ChatInbox.Row, names: Map<String, String>): String {
        val given = if (row.key.group) row.name else names[row.key.id]?.let { FeedText.clean(it, GroupsUse.NAME_CAP) }
        return given?.takeIf { it.isNotBlank() } ?: SavedMessages.shortId(row.key.id)
    }

    private fun chat(row: ChatInbox.Row, input: ChatsInput, clock: ListClock, texts: ChatsTexts): ChatsItem.Chat {
        val name = name(row, input.names)
        // A group the person left or was removed from (E-66): nobody is counted in reach, and the row says why.
        val (dots, reachText) = when {
            row.key.group && !row.member -> Dots.None to null
            row.key.group -> groupDots(input.reach[row.key.id], texts)
            else -> personDot(input.people?.get(row.key.id), texts)
        }
        val (state, ink) = if (row.key.group && !row.member) (input.notMember ?: texts.text(ChatsMsg.GROUP_NOT_MEMBER)) to Ink.SOFT
            else state(row, input.people?.get(row.key.id), texts)
        val time = if (row.timeMs > 0) clock.time(row.timeMs) else ""
        val unread = row.unread.takeIf { it > 0 }
        // In a group the last message says who wrote it, when the owner gave that person a name (design: "Ravi: …").
        val author = row.author?.let { input.names[it] }?.let { FeedText.clean(it, GroupsUse.NAME_CAP) }?.takeIf { it.isNotBlank() }
        val preview = row.preview.ifBlank { texts.text(ChatsMsg.NO_MESSAGES) }.let { if (author != null) "$author: $it" else it }
        val description = sentences(
            listOfNotNull(name, texts.text(ChatsMsg.MUTED).takeIf { row.muted },
                texts.text(ChatsMsg.GROUP).takeIf { row.key.group }, reachText).joinToString(", "),
            preview,
            listOfNotNull(time.takeIf { it.isNotEmpty() }, state?.lowercase() ?: texts.text(ChatsMsg.DELIVERED).takeIf { delivered(row) })
                .joinToString(", "),
            unread?.let { texts.plural(ChatsPlural.UNREAD, it, it) },
        )
        return ChatsItem.Chat("chat:" + row.key.storageKey, row.key, name, preview, time, state, ink,
            unread?.let { if (it > MOST_UNREAD) "$MOST_UNREAD+" else it.toString() },
            unread != null && !row.muted, row.muted, dots, description)
    }

    /** Of a chat row's width, the most that the time and the state on its right may take, so that the name keeps room. */
    const val SIDE_SHARE = 0.4f
    /** A word on the right of a row is made at most this much smaller to fit; beyond that it breaks. */
    private const val SMALLEST_WORD = 0.5f

    /**
     * The text size for the right of a chat row: the [wanted] size, unless its widest word ([widest] wide at that size)
     * does not fit into [room]; then just small enough to fit, so that a word is never broken inside.
     */
    fun sideTextSize(wanted: Float, widest: Float, room: Int): Float =
        if (widest <= room || widest <= 0f || room <= 0) wanted else maxOf(wanted * room / widest, wanted * SMALLEST_WORD)

    /** The parts as sentences, each ending with one full stop, whatever the last message ended with. */
    fun sentences(vararg parts: String?): String = parts.filterNot { it.isNullOrBlank() }.joinToString(" ") { part ->
        val text = part!!.trim()
        if (text.last() in ".!?…") text else "$text."
    }

    private fun personDot(inReach: Boolean?, texts: ChatsTexts): Pair<Dots, String?> = when (inReach) {
        null -> Dots.None to null
        true -> Dots.Person(true) to texts.text(ChatsMsg.IN_REACH)
        false -> Dots.Person(false) to texts.text(ChatsMsg.NO_PATH)
    }

    private fun groupDots(reach: GroupReach?, texts: ChatsTexts): Pair<Dots, String?> = when {
        reach == null -> Dots.None to null
        reach.total == 0 -> Dots.None to texts.text(ChatsMsg.ONLY_YOU)
        reach.total <= MOST_DOTS -> Dots.Members(reach.inReach, reach.total) to
            texts.plural(ChatsPlural.MEMBERS_IN_REACH, reach.total, reach.inReach, reach.total)
        else -> Dots.Count(reach.inReach, reach.total, texts.text(ChatsMsg.MEMBERS_COUNT, reach.inReach, reach.total)) to
            texts.plural(ChatsPlural.MEMBERS_IN_REACH, reach.total, reach.inReach, reach.total)
    }

    private fun delivered(row: ChatInbox.Row) = row.mine && !row.key.group && (row.state == "delivered" || row.confirmed)

    /**
     * What became of the owner's own last message in a personal chat. Only what is still open is shown: it waits on
     * this phone ("Waiting", no path), it goes out or went out and is not confirmed yet ("On its way"), or it never
     * arrived. A confirmed message shows nothing, and the group list has no such state.
     */
    private fun state(row: ChatInbox.Row, inReach: Boolean?, texts: ChatsTexts): Pair<String?, Ink> {
        if (!row.mine || row.key.group || delivered(row)) return null to Ink.SOFT
        // Sent, but no receipt came in its lifetime, and nothing sends it again: it may still have arrived.
        if (row.gaveUp) return texts.text(ChatsMsg.NOT_CONFIRMED) to Ink.WAIT
        return when (row.state) {
            // A message that left this phone (D-56 engine field) is on its way even without a path now: it may be
            // at a mailbox or on another device. Without that field only the path says whether it can go out.
            "queued", "in_flight", "unconfirmed" ->
                if (row.left || inReach == true) texts.text(ChatsMsg.ON_ITS_WAY) to Ink.LIVE else texts.text(ChatsMsg.WAITING) to Ink.WAIT
            // A text that left and was sealed again before it expired may have arrived: only "not confirmed" is true.
            "expired" -> texts.text(if (row.left) ChatsMsg.NOT_CONFIRMED else ChatsMsg.NOT_DELIVERED) to Ink.WAIT
            "cancelled" -> texts.text(ChatsMsg.CANCELLED) to Ink.SOFT
            else -> null to Ink.SOFT
        }
    }

    /** Who has a path now, from the `result` of a `network` reply: a row with a path is in reach, one without is not. */
    fun people(result: JSONObject?): Map<String, Boolean>? =
        result?.let { NetworkReply.parse(it).people.associate { person -> person.id to (person.path != null) } }

    /** The time of the last message: the time today, then "Yesterday", the weekday within a week, then the date. */
    private class ListClock(times: NetworkTimes, private val now: Long, private val texts: ChatsTexts) {
        private val zone = times.zone
        private val clock = DateTimeFormatter.ofPattern(if (times.is24Hour) "H:mm" else "h:mm a", times.locale)
        private val date = DateTimeFormatter.ofPattern("d MMM", times.locale)
        private val dateWithYear = DateTimeFormatter.ofPattern("d MMM yyyy", times.locale)
        private val locale = times.locale
        private fun at(ms: Long) = Instant.ofEpochMilli(ms).atZone(zone)

        fun time(ms: Long): String {
            val days = at(now).toLocalDate().toEpochDay() - at(ms).toLocalDate().toEpochDay()
            return when {
                days <= 0 -> clock.format(at(ms))
                days == 1L -> texts.text(ChatsMsg.YESTERDAY)
                days <= WEEK_DAYS -> at(ms).dayOfWeek.getDisplayName(TextStyle.SHORT, locale)
                at(ms).year == at(now).year -> date.format(at(ms))
                else -> dateWithYear.format(at(ms))
            }
        }
    }
}
