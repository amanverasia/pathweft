package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject

/** Message IDs are scoped to the sender for personal text and to a group for group text. */
internal data class ChatKey(val id: String, val group: Boolean) {
    val storageKey: String get() = (if (group) "group:" else "contact:") + id
}

internal object ChatInbox {
    /** The most retained received rows in one personal chat: history 256 plus the live inbox 64 (E-128). */
    const val PERSONAL_READS = 320
    /** A group keeps 256 messages and 256 stubs; its incoming text IDs stay inside that bound. */
    const val GROUP_READS = 256

    /**
     * One conversation. [mine] says the last message is the owner's own; for a personal chat [state] is its delivery
     * state (`queued`, `in_flight`, `unconfirmed`, `delivered`, `expired`, `cancelled`), [left] says the node reported
     * that it left this phone and [confirmed] that its receipt came (D-56 engine fields; absent means not known).
     * [author] is who wrote the last message of a group, when it is a text by someone else. [member] is false for a
     * group the person left or was removed from: it stays, to read, until it is forgotten (E-66).
     */
    data class Row(
        val key: ChatKey, val name: String?, val preview: String, val timeMs: Long, val unread: Int,
        val mine: Boolean = false, val state: String? = null, val left: Boolean = false, val confirmed: Boolean = false,
        val author: String? = null,
        /** Sent, and its lifetime ended without a receipt: nothing sends it again (`gave_up`, D-56). */
        val gaveUp: Boolean = false,
        val member: Boolean = true,
        /** [muted] chats keep their unread count on their row, but the badge totals below leave them out (D-99). */
        val muted: Boolean = false,
        /** When the chat last moved on this phone (arrival or own sending): the Chats order. */
        val sortMs: Long = timeMs,
    )
    /** The app and inviter of a single app group invitation, when Pathweft knows their names (E-141). */
    data class InvitationNames(val app: String?, val inviter: String?)

    data class Snapshot(
        val rows: List<Row>, val contacts: List<String>, val invitations: Int, val incomplete: Boolean,
        val invitationNames: InvitationNames? = null,
    ) {
        /** The badge total on every screen: only unmuted rows count, so muting corrects it everywhere at once. */
        val unread: Int get() = rows.filterNot { it.muted }.sumOf { it.unread }
    }

    /** The IDs in their JSON order, oldest first for a conversation's `incoming` list. */
    fun orderedIds(array: JSONArray?): List<String> = buildList {
        for (index in 0 until (array?.length() ?: 0)) {
            (array?.opt(index) as? String)?.takeIf(String::isNotEmpty)?.let { add(it) }
        }
    }

    fun ids(array: JSONArray?): Set<String> = orderedIds(array).toSet()

    fun readIds(owner: String, storedOwner: String?, encoded: String?): Set<String> {
        if (owner.isEmpty() || owner != storedOwner || encoded == null) return emptySet()
        return ids(runCatching { JSONArray(encoded) }.getOrNull())
    }

    fun readsCap(key: ChatKey): Int = if (key.group) GROUP_READS else PERSONAL_READS

    fun encode(ids: Set<String>): String = JSONArray(ids).toString()

    /** When history rolls over, discard obsolete markers before any ID still in the
     * chat. Reading newest-first means insertion order alone cannot tell us that. */
    fun updatedReads(key: ChatKey, previous: Set<String>, viewed: Set<String>, retained: () -> Set<String>): String {
        val cap = readsCap(key)
        val next = previous + viewed
        if (next.size <= cap) return JSONArray(next).toString()
        // A viewed ID that is not retained is an older message, which is never counted as unread.
        val live = retained()
        return JSONArray(next.sortedBy { if (it in live) 2 else if (it in viewed) 1 else 0 }.takeLast(cap)).toString()
    }

    /** Outcome of [planMark]: the encoded read set (when written) and whether reads changed. */
    data class MarkPlan(
        val reads: String?,
        val changed: Boolean,
    )

    /**
     * Pure mark-as-read step for [ChatCenter.mark]. Calls [retained] at most once, and zero times
     * when [retainedIncoming] is already supplied (for example from the newest page reply).
     */
    fun planMark(
        key: ChatKey,
        stored: Set<String>,
        ids: Set<String>,
        sameOwner: Boolean,
        retainedIncoming: List<String>? = null,
        retained: () -> List<String>?,
    ): MarkPlan {
        if (ids.isEmpty()) return MarkPlan(null, changed = false)
        var cached = retainedIncoming
        var fetched = retainedIncoming != null
        fun live(): List<String>? {
            if (!fetched) {
                cached = retained()
                fetched = true
            }
            return cached
        }
        val previous = if (sameOwner) stored else emptySet()
        if (sameOwner && previous.containsAll(ids)) return MarkPlan(null, changed = false)
        val next = updatedReads(key, previous, ids) { live().orEmpty().toSet() }
        return MarkPlan(reads = next, changed = true)
    }

    fun row(key: ChatKey, name: String?, result: JSONObject, owner: String, seen: Set<String>, member: Boolean = true,
            muted: Boolean = false, incoming: Set<String> = ids(result.optJSONArray("incoming"))): Row {
        val last = result.optJSONObject("last")
        val mine = last?.optString("author") == owner
        val preview = when {
            last == null -> "No messages yet"
            last.optString("kind") == "page" -> {
                val title = PageHtml.cleanLine(last.optString("title").ifEmpty { last.optString("caption") }, 80)
                if (title.isEmpty()) "Page" else "Page: $title"
            }
            last.optString("kind") == "retracted" -> "Message retracted"
            last.optString("kind") != "message" -> "Message unavailable"
            last.optBoolean("plain_after_secure") -> SavedMessages.PLAIN_AFTER_SECURE_WARNING
            last.optBoolean("unconfirmed") -> RestartWording.UNCONFIRMED_MARKER
            else -> {
                val text = FeedText.clean(last.optString("text"), 120)
                (if (mine) "You: " else "") + text.ifBlank { "Message" }
            }
        }
        fun present(field: String) = last != null && last.has(field) && !last.isNull(field)
        // A group's late message may stand above its bottom row; the group still moves up (E-77).
        // Never earlier than the bottom row: a row stored before the clock was set has no time yet (0).
        val bottom = last?.optLong("received_at_ms") ?: 0
        val newest = if (result.has("newest_ms") && !result.isNull("newest_ms")) maxOf(result.optLong("newest_ms"), bottom) else bottom
        // The sender's clock is only displayed; the order stays on this phone's arrival or own sending.
        val time = last?.optLong("sent_at_ms")?.takeIf { it > 0 && it <= bottom + 120_000L } ?: newest
        return Row(key, name?.let { FeedText.clean(it, GroupsUse.NAME_CAP) }, preview,
            time, incoming.count { it !in seen },
            mine = mine && last?.optString("kind") == "message",
            state = last?.optString("state")?.takeIf { mine && !key.group && it.isNotEmpty() && it != "null" },
            left = mine && !key.group && present("left"),
            confirmed = mine && !key.group && present("confirmed_ms"),
            gaveUp = mine && !key.group && last?.optBoolean("gave_up") == true,
            author = last?.optString("author")?.takeIf { key.group && !mine && it.isNotEmpty() && last.optString("kind") == "message" &&
                !last.optBoolean("plain_after_secure") && !last.optBoolean("unconfirmed") },
            member = member || !key.group, muted = muted, sortMs = newest)
    }

    fun sorted(rows: List<Row>) = rows.sortedWith(compareByDescending<Row> { it.sortMs }
        .thenBy { it.name.orEmpty().lowercase() }.thenBy { it.key.storageKey })

    /** One arrived item (`item_received`): its row id, its kind (`photo`, later `voice`), writer and caption. */
    data class ItemArrival(
        val id: String, val kind: String, val author: String, val caption: String = "",
        val pageKey: String = "", val label: String = "",
    )

    /** Only newly drained receive events can notify. Reconcile with the visible IDs, since
     * membership, blocking, a retraction or a forget can change before the worker runs. */
    data class Arrivals(
        val messages: Map<ChatKey, Set<String>>, val offers: Set<Pair<String, String>>, val changed: Boolean,
        /** Chats whose reply links or reactions changed (0.3.23): they refresh silently — never a notice,
         *  never an unread count, never a new place in Chats. */
        val extras: Set<ChatKey> = emptySet(),
        /** Among [extras]: chats where a reaction of the owner's was dropped unsent. */
        val dropped: Set<ChatKey> = emptySet(),
        val items: Map<ChatKey, List<ItemArrival>> = emptyMap(), val itemsChanged: Boolean = false,
    )

    fun arrivals(events: JSONArray): Arrivals {
        val messages = mutableMapOf<ChatKey, MutableSet<String>>()
        val offers = mutableSetOf<Pair<String, String>>()
        val extras = mutableSetOf<ChatKey>()
        val dropped = mutableSetOf<ChatKey>()
        val items = mutableMapOf<ChatKey, MutableList<ItemArrival>>()
        var itemsChanged = false
        var changed = false
        for (index in 0 until events.length()) {
            val event = events.optJSONObject(index) ?: continue
            val type = event.optString("event")
            val details = event.optJSONObject("details") ?: continue
            when (type) {
                "text_received", "group_message_received" -> {
                    changed = true
                    if (details.optBoolean("retract")) continue
                    val group = type == "group_message_received"
                    val id = details.optString(if (group) "group" else "source")
                    val message = details.optString("message_id")
                    if (id.isNotEmpty() && message.isNotEmpty()) {
                        messages.getOrPut(ChatKey(id, group)) { mutableSetOf() }.add(message)
                    }
                }
                "group_invitation_ready" -> {
                    changed = true
                    offers.add(details.optString("group") to details.optString("offer"))
                }
                "group_forgotten", "delivery_confirmed", "group_message_delivered" -> changed = true
                // Reply links and reactions (0.3.23): recorded apart; they change nothing above.
                "chat_extras_changed" -> details.optString("contact").takeIf { it.isNotEmpty() }?.let {
                    extras.add(ChatKey(it, false))
                    if (details.optBoolean("reaction_dropped")) dropped.add(ChatKey(it, false))
                }
                "item_received" -> {
                    // A received photo rings like a text (contract); its content is never in the notice.
                    changed = true
                    itemsChanged = true
                    val contact = details.optString("contact")
                    val groupId = details.optString("group")
                    val key = when {
                        groupId.isNotEmpty() -> ChatKey(groupId, true)
                        contact.isNotEmpty() -> ChatKey(contact, false)
                        else -> null
                    }
                    val id = details.optString("id")
                    if (key != null && id.isNotEmpty()) {
                        val kind = details.optString("kind").ifEmpty { "photo" }
                        val caption = if (kind == "page") details.optString("title").ifEmpty { details.optString("caption") }
                        else details.optString("caption")
                        items.getOrPut(key) { mutableListOf() } += ItemArrival(
                            id, kind, details.optString("author"), caption,
                            details.optString("page_key"), details.optString("label"))
                    }
                }
                "items_changed" -> { changed = true; itemsChanged = true }
                "pages_changed" -> { changed = true; itemsChanged = true }
            }
        }
        return Arrivals(messages, offers, changed, extras, dropped, items, itemsChanged)
    }

    fun shouldNotify(ids: Set<String>, retained: Set<String>, seen: Set<String>): Boolean =
        ids.any { it in retained && it !in seen }

    /**
     * Incoming invitations that are ready to decide now, whatever app keeps the group: the built-in chat and another
     * app's group are both invitations the owner decides in Pathweft (E-141).
     */
    fun readyInvites(result: JSONObject, nowMs: Long): List<GroupsUse.Invitation> =
        GroupsUse.parseInvitations(result.optJSONArray("invitations"))
            .filter { GroupsUse.canAccept(it) && it.expiresMs > nowMs }
}
