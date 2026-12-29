package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject

/** Message IDs are scoped to the sender for personal text and to a group for group text. */
internal data class ChatKey(val id: String, val group: Boolean) {
    val storageKey: String get() = (if (group) "group:" else "contact:") + id
}

internal object ChatInbox {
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
    )
    data class Snapshot(
        val rows: List<Row>, val contacts: List<String>, val invitations: Int, val incomplete: Boolean,
    ) {
        /** The badge total on every screen: only unmuted rows count, so muting corrects it everywhere at once. */
        val unread: Int get() = rows.filterNot { it.muted }.sumOf { it.unread }
    }

    fun ids(array: JSONArray?): Set<String> = buildSet {
        for (index in 0 until (array?.length() ?: 0)) {
            (array?.opt(index) as? String)?.takeIf(String::isNotEmpty)?.let { add(it) }
        }
    }

    fun readIds(owner: String, storedOwner: String?, encoded: String?): Set<String> {
        if (owner.isEmpty() || owner != storedOwner || encoded == null) return emptySet()
        return ids(runCatching { JSONArray(encoded) }.getOrNull())
    }

    /** When history rolls over, discard obsolete markers before any ID still in the
     * chat. Reading newest-first means insertion order alone cannot tell us that. */
    fun updatedReads(key: ChatKey, previous: Set<String>, viewed: Set<String>, retained: () -> Set<String>): String {
        val cap = if (key.group) 256 else 64
        val next = previous + viewed
        if (next.size <= cap) return JSONArray(next).toString()
        // A viewed ID that is not retained is an older message, which is never counted as unread.
        val live = retained()
        return JSONArray(next.sortedBy { if (it in live) 2 else if (it in viewed) 1 else 0 }.takeLast(cap)).toString()
    }

    fun row(key: ChatKey, name: String?, result: JSONObject, owner: String, seen: Set<String>, member: Boolean = true,
            muted: Boolean = false): Row {
        val last = result.optJSONObject("last")
        val mine = last?.optString("author") == owner
        val preview = when {
            last == null -> "No messages yet"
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
        val time = if (result.has("newest_ms") && !result.isNull("newest_ms")) maxOf(result.optLong("newest_ms"), bottom) else bottom
        return Row(key, name?.let { FeedText.clean(it, GroupsUse.NAME_CAP) }, preview,
            time, ids(result.optJSONArray("incoming")).count { it !in seen },
            mine = mine && last?.optString("kind") == "message",
            state = last?.optString("state")?.takeIf { mine && !key.group && it.isNotEmpty() && it != "null" },
            left = mine && !key.group && present("left"),
            confirmed = mine && !key.group && present("confirmed_ms"),
            gaveUp = mine && !key.group && last?.optBoolean("gave_up") == true,
            author = last?.optString("author")?.takeIf { key.group && !mine && it.isNotEmpty() && last.optString("kind") == "message" &&
                !last.optBoolean("plain_after_secure") && !last.optBoolean("unconfirmed") },
            member = member || !key.group, muted = muted)
    }

    fun sorted(rows: List<Row>) = rows.sortedWith(compareByDescending<Row> { it.timeMs }
        .thenBy { it.name.orEmpty().lowercase() }.thenBy { it.key.storageKey })

    /** Only newly drained receive events can notify. Reconcile with the visible IDs, since
     * membership, blocking, a retraction or a forget can change before the worker runs. */
    data class Arrivals(
        val messages: Map<ChatKey, Set<String>>, val offers: Set<Pair<String, String>>, val changed: Boolean,
        /** Chats whose reply links or reactions changed (0.3.23): they refresh silently — never a notice,
         *  never an unread count, never a new place in Chats. */
        val extras: Set<ChatKey> = emptySet(),
        /** Among [extras]: chats where a reaction of the owner's was dropped unsent. */
        val dropped: Set<ChatKey> = emptySet(),
    )

    fun arrivals(events: JSONArray): Arrivals {
        val messages = mutableMapOf<ChatKey, MutableSet<String>>()
        val offers = mutableSetOf<Pair<String, String>>()
        val extras = mutableSetOf<ChatKey>()
        val dropped = mutableSetOf<ChatKey>()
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
            }
        }
        return Arrivals(messages, offers, changed, extras, dropped)
    }

    fun shouldNotify(ids: Set<String>, retained: Set<String>, seen: Set<String>): Boolean =
        ids.any { it in retained && it !in seen }

    fun readyInvites(result: JSONObject, channel: String, nowMs: Long): Set<Pair<String, String>> =
        GroupsUse.parseInvitations(result.optJSONArray("invitations"))
            .filter { GroupsUse.canAccept(it) && it.channel == channel && it.expiresMs > nowMs }
            .map { it.group to it.offer }.toSet()
}
