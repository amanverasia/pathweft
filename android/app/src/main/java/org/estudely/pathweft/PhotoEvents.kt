package org.estudely.pathweft

import android.content.Context
import android.content.SharedPreferences
import org.json.JSONArray
import org.json.JSONObject

/*
 * What the phone remembers about arrived photos between node polls (review point 4): the last arrival per chat for
 * the chat list's "Photo" preview, and which arrivals are still unseen for its unread count. Only ids, kinds,
 * authors and times are kept — never content. The seen set is the same one texts use (ChatCenter's read marks).
 */
internal class PhotoArrivalStore(private val prefs: SharedPreferences) {
    constructor(context: Context) : this(context.getSharedPreferences("photo_arrivals", 0))

    /** [caption] is null until known (cold start), "" when the photo has none; kept in memory only. */
    data class Stored(
        val id: String, val kind: String, val author: String, val own: Boolean, val timeMs: Long,
        val caption: String? = null,
    )

    /** Captions by item id, in memory only: never written to the preferences file. */
    private val captions = HashMap<String, String>()

    @Synchronized fun rememberCaption(itemId: String, caption: String) {
        captions[itemId] = caption
    }

    private fun all(): MutableMap<String, MutableList<Stored>> {
        val raw = prefs.getString("rows", null) ?: return mutableMapOf()
        val out = mutableMapOf<String, MutableList<Stored>>()
        val root = runCatching { JSONObject(raw) }.getOrNull() ?: return out
        for (key in root.keys()) {
            val list = mutableListOf<Stored>()
            val array = root.optJSONArray(key) ?: continue
            for (i in 0 until array.length()) {
                val row = array.optJSONObject(i) ?: continue
                val id = row.optString("id")
                list += Stored(id, row.optString("kind").ifEmpty { "photo" },
                    row.optString("author"), row.optBoolean("own"), row.optLong("time"),
                    captions[id])
            }
            if (list.isNotEmpty()) out[key] = list
        }
        return out
    }

    private fun save(rows: Map<String, List<Stored>>) {
        val root = JSONObject()
        for ((key, list) in rows) {
            val array = JSONArray()
            for (item in list) array.put(JSONObject().put("id", item.id).put("kind", item.kind)
                .put("author", item.author).put("own", item.own).put("time", item.timeMs))
            root.put(key, array)
        }
        prefs.edit().putString("rows", root.toString()).apply()
    }

    @Synchronized fun record(key: ChatKey, arrival: Stored) {
        arrival.caption?.let { captions[arrival.id] = it }
        val rows = all()
        val list = rows.getOrPut(key.storageKey) { mutableListOf() }
        if (list.none { it.id == arrival.id }) list += arrival
        while (list.size > MAX_PER_CHAT) list.removeAt(0)
        save(rows)
    }

    @Synchronized fun last(key: ChatKey): Stored? = all()[key.storageKey]?.lastOrNull()

    /** Arrivals from the other side this chat has not read yet (never the owner's own items). */
    @Synchronized fun unseen(key: ChatKey, seen: Set<String>): List<Stored> =
        all()[key.storageKey].orEmpty().filter { !it.own && it.id !in seen }

    /** The last stored item and the unseen count for each chat, read in one pass for a whole snapshot. */
    data class Summary(val last: Stored, val unseen: Int)

    @Synchronized fun summaries(): Map<ChatKey, Summary> {
        val rows = all()
        if (rows.isEmpty()) return emptyMap()
        val seen = seenAll()
        val out = HashMap<ChatKey, Summary>(rows.size)
        for ((storage, list) in rows) {
            val key = when {
                storage.startsWith("group:") -> ChatKey(storage.removePrefix("group:"), true)
                storage.startsWith("contact:") -> ChatKey(storage.removePrefix("contact:"), false)
                else -> continue
            }
            val last = list.lastOrNull() ?: continue
            val seenHere = seen[storage]?.toSet().orEmpty()
            out[key] = Summary(last, list.count { !it.own && it.id !in seenHere })
        }
        return out
    }

    /** Opening a chat marks all its received items seen, also one not on the first page. True when anything was new. */
    @Synchronized fun markReceivedSeen(key: ChatKey): Boolean {
        val seen = seenAll()[key.storageKey]?.toSet().orEmpty()
        val ids = all()[key.storageKey].orEmpty().filter { !it.own && it.id !in seen }.map { it.id }.toSet()
        return markSeen(key, ids)
    }

    // Seen photo ids live here, not in the texts' read set (whose trimming drops them first in busy chats).
    private fun seenAll(): MutableMap<String, MutableList<String>> {
        val raw = prefs.getString("seen", null) ?: return mutableMapOf()
        val root = runCatching { JSONObject(raw) }.getOrNull() ?: return mutableMapOf()
        val out = mutableMapOf<String, MutableList<String>>()
        for (key in root.keys()) {
            val array = root.optJSONArray(key) ?: continue
            out[key] = List(array.length()) { array.optString(it) }.filter { it.isNotEmpty() }.toMutableList()
        }
        return out
    }

    @Synchronized fun seenIds(key: ChatKey): Set<String> = seenAll()[key.storageKey]?.toSet().orEmpty()

    /** Remember [ids] as seen in this chat (at most [MAX_SEEN] kept, eldest dropped). True when anything was new. */
    @Synchronized fun markSeen(key: ChatKey, ids: Set<String>): Boolean {
        if (ids.isEmpty()) return false
        val rows = seenAll()
        val list = rows.getOrPut(key.storageKey) { mutableListOf() }
        var changed = false
        for (id in ids) if (id !in list) { list += id; changed = true }
        if (!changed) return false
        while (list.size > MAX_SEEN) list.removeAt(0)
        val root = JSONObject()
        for ((k, v) in rows) root.put(k, JSONArray(v))
        prefs.edit().putString("seen", root.toString()).apply()
        return true
    }

    @Synchronized fun forget(key: ChatKey) {
        val rows = all()
        rows[key.storageKey]?.forEach { captions.remove(it.id) }
        if (rows.remove(key.storageKey) != null) save(rows)
    }

    /** One photo was deleted from this phone: drop its arrival row and seen mark everywhere. */
    @Synchronized fun forgetItem(itemId: String) {
        val rows = all()
        var changed = false
        for (key in rows.keys.toList()) {
            val list = rows.getValue(key)
            if (list.removeAll { it.id == itemId }) changed = true
            if (list.isEmpty()) rows.remove(key)
        }
        captions.remove(itemId)
        if (changed) save(rows)
        val seen = seenAll()
        var seenChanged = false
        for (list in seen.values) if (list.remove(itemId)) seenChanged = true
        if (seenChanged) {
            val root = JSONObject()
            for ((key, list) in seen) root.put(key, JSONArray(list))
            prefs.edit().putString("seen", root.toString()).apply()
        }
    }

    /** Delete all photos: the chat-list previews and unread photo counts go too. */
    @Synchronized fun clear() {
        captions.clear()
        prefs.edit().remove("rows").remove("seen").apply()
    }

    companion object {
        const val MAX_PER_CHAT = 20
        const val MAX_SEEN = 256
    }
}

internal object PhotoEventWords {
    /** The chat-list preview for an arrived item standing last in its chat (words from resources, point 12). */
    fun preview(stored: PhotoArrivalStore.Stored, photoWord: String, voiceWord: String, you: (String) -> String): String {
        val word = if (stored.kind == "voice") voiceWord else PhotoModel.markedCaption(photoWord, stored.caption)
        return if (stored.own) you(word) else word
    }
}

/**
 * Puts stored photo/voice arrivals into the chat rows of a snapshot: into every row that already exists (text
 * conversation or group) as before, and as a row of its own for a direct contact whose chat has only photos or voice
 * notes and no text yet. A new row is made only for somebody who is still a contact and not blocked, never for a
 * group (its row comes from group_status) and never for a key with no stored item. Pure, so JVM tests cover every
 * case; [ChatCenter.snapshot] supplies the rows, the node's contacts and the blocked IDs.
 */
internal object ChatPhotoArrivals {
    fun merge(
        rows: List<ChatInbox.Row>,
        contacts: Collection<String>,
        blocked: Set<String>,
        muted: Set<ChatKey>,
        store: PhotoArrivalStore,
        photoWord: String,
        voiceWord: String,
        you: (String) -> String,
    ): List<ChatInbox.Row> {
        fun preview(last: PhotoArrivalStore.Stored) =
            PhotoEventWords.preview(last, photoWord, voiceWord, you)
        val stored = store.summaries()
        val known = rows.mapTo(HashSet()) { it.key }
        val merged = ArrayList<ChatInbox.Row>(rows.size + contacts.size)
        for (row in rows) {
            val summary = stored[row.key]
            var next = row.copy(unread = row.unread + (summary?.unseen ?: 0))
            val last = summary?.last
            if (last != null && (last.timeMs > row.sortMs || row.preview == "No messages yet")) {
                next = next.copy(
                    preview = preview(last),
                    timeMs = maxOf(row.timeMs, last.timeMs),
                    sortMs = maxOf(row.sortMs, last.timeMs),
                    mine = last.own,
                    author = last.author.takeIf { row.key.group && !last.own && it.isNotEmpty() } ?: row.author,
                )
            }
            merged += next
        }
        for (id in contacts) {
            if (id in blocked) continue
            val key = ChatKey(id, false)
            if (!known.add(key)) continue
            val summary = stored[key] ?: continue
            val last = summary.last
            merged += ChatInbox.Row(
                key = key, name = null, preview = preview(last), timeMs = last.timeMs,
                unread = summary.unseen,
                mine = last.own, muted = key in muted, sortMs = last.timeMs,
            )
        }
        return merged
    }
}
