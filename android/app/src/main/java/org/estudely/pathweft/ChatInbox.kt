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
    /** The old personal read-mark cap, needed once to migrate marks saved by an older app version. */
    const val OLD_PERSONAL_READS = 64
    private const val MIGRATED_PREFIX = "migrated:"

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

    /** Preference key that says this chat's old read marks were already migrated to the larger cap. */
    fun migrationKey(key: ChatKey): String = MIGRATED_PREFIX + key.storageKey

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

    /** Decision of the one-time E-128 personal-chat migration from the old 64-mark cap. */
    data class Migration(
        /** Read marks to use (expanded with IDs older than the oldest saved mark when migrated). */
        val reads: Set<String>,
        /** True when [reads] gained IDs compared to the saved set and should be persisted. */
        val readsChanged: Boolean,
        /** True when [migrationKey] should now be saved as "1". */
        val markMigrated: Boolean,
    )

    /**
     * One-time E-128 migration decision used by snapshot, arrival check, mark, and notice actions:
     * - Groups and already-migrated chats do nothing.
     * - Fewer than 64 saved marks could not have been truncated by the old cap: mark migrated at once
     *   so writing 64+ marks later (even offline) never triggers a false migration.
     * - 64 or more saved marks without [incoming] (e.g. offline notice Mark as read or failed node
     *   read): leave the marker unset so the next online read still migrates older read history.
     * - 64 or more saved marks with [incoming] (oldest first): add every retained incoming ID older
     *   than the oldest saved mark, capped at [PERSONAL_READS], and mark migrated.
     */
    fun migratePersonalReads(
        key: ChatKey,
        previous: Set<String>,
        incoming: List<String>?,
        migrated: Boolean,
    ): Migration {
        if (key.group || migrated) return Migration(previous, readsChanged = false, markMigrated = false)
        if (previous.size < OLD_PERSONAL_READS) {
            return Migration(previous, readsChanged = false, markMigrated = true)
        }
        if (incoming == null) {
            return Migration(previous, readsChanged = false, markMigrated = false)
        }
        val oldest = incoming.indexOfFirst { it in previous }
        if (oldest <= 0) {
            return Migration(previous, readsChanged = false, markMigrated = true)
        }
        val added = incoming.subList(0, oldest).toSet()
        val combined = LinkedHashSet<String>().apply {
            addAll(previous)
            addAll(added)
        }
        val cap = readsCap(key)
        val next = if (combined.size <= cap) {
            combined
        } else {
            val live = incoming.toSet()
            combined.sortedBy { if (it in live) 2 else if (it in added) 1 else 0 }.takeLast(cap).toSet()
        }
        return Migration(next, readsChanged = next != previous, markMigrated = true)
    }

    /** Outcome of [planMark]: the encoded read set (when written), migration marker, and whether reads changed. */
    data class MarkPlan(
        val reads: String?,
        val markMigrated: Boolean,
        val changed: Boolean,
    )

    /**
     * Pure mark-as-read + one-time E-128 migration step for [ChatCenter.mark]. Calls [retained] at
     * most once, and zero times when [retainedIncoming] is already supplied (for example from the
     * newest page reply) or when neither migration nor cap rollover needs it.
     */
    fun planMark(
        key: ChatKey,
        stored: Set<String>,
        ids: Set<String>,
        migrated: Boolean,
        sameOwner: Boolean,
        retainedIncoming: List<String>? = null,
        retained: () -> List<String>?,
    ): MarkPlan {
        if (ids.isEmpty()) return MarkPlan(null, markMigrated = false, changed = false)
        var cached = retainedIncoming
        var fetched = retainedIncoming != null
        fun live(): List<String>? {
            if (!fetched) {
                cached = retained()
                fetched = true
            }
            return cached
        }
        val migration = if (!sameOwner) {
            Migration(emptySet(), readsChanged = false, markMigrated = !key.group)
        } else if (!key.group && !migrated) {
            migratePersonalReads(
                key,
                stored,
                if (stored.size >= OLD_PERSONAL_READS) live() else null,
                migrated = false,
            )
        } else {
            Migration(stored, readsChanged = false, markMigrated = false)
        }
        val previous = migration.reads
        if (sameOwner && previous.containsAll(ids)) {
            return MarkPlan(
                reads = if (migration.readsChanged) encode(previous) else null,
                markMigrated = migration.markMigrated,
                changed = migration.readsChanged,
            )
        }
        val next = updatedReads(key, previous, ids) { live().orEmpty().toSet() }
        return MarkPlan(reads = next, markMigrated = migration.markMigrated, changed = true)
    }

    fun row(key: ChatKey, name: String?, result: JSONObject, owner: String, seen: Set<String>, member: Boolean = true,
            muted: Boolean = false, incoming: Set<String> = ids(result.optJSONArray("incoming"))): Row {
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
            time, incoming.count { it !in seen },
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

    /** One arrived item (`item_received`): its row id, its kind (`photo`, later `voice`) and its writer. */
    data class ItemArrival(val id: String, val kind: String, val author: String)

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
                        items.getOrPut(key) { mutableListOf() } += ItemArrival(
                            id, details.optString("kind").ifEmpty { "photo" }, details.optString("author"))
                    }
                }
                "items_changed" -> { changed = true; itemsChanged = true }
            }
        }
        return Arrivals(messages, offers, changed, extras, dropped, items, itemsChanged)
    }

    fun shouldNotify(ids: Set<String>, retained: Set<String>, seen: Set<String>): Boolean =
        ids.any { it in retained && it !in seen }

    fun readyInvites(result: JSONObject, channel: String, nowMs: Long): Set<Pair<String, String>> =
        GroupsUse.parseInvitations(result.optJSONArray("invitations"))
            .filter { GroupsUse.canAccept(it) && it.channel == channel && it.expiresMs > nowMs }
            .map { it.group to it.offer }.toSet()
}
