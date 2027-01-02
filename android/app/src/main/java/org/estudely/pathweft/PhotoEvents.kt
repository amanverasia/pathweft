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
        /** For kind "page": the page key and label, so versions from one sender stand as one row ("" when unknown). */
        val pageKey: String = "",
        val label: String = "",
    )

    /** What the node says about one page for the Chats list: whether it is still on this phone, and its title. */
    data class PageFacts(val present: Boolean, val title: String? = null)

    /** A page arrival looked up through item_list: page key, label, title and presence. */
    data class PageArrival(
        val pageKey: String, val label: String, val title: String = "", val present: Boolean = true,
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
                    captions[id], row.optString("page_key"), row.optString("label"))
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
                .put("author", item.author).put("own", item.own).put("time", item.timeMs)
                .put("page_key", item.pageKey).put("label", item.label))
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

    private fun pageGroupKey(entry: Stored): String =
        (if (entry.own) "own" else "other:" + entry.author) + "\u0000" + entry.pageKey + "\u0000" + entry.label

    /**
     * One row per page (page key + label) from one sender: only the newest arrival shows and counts as
     * unseen (a new version counts as new; an older hidden row that was read or not never adds a count).
     * A page whose [pageFacts] says it is no longer on this phone is left out of the Chats list.
     */
    @Synchronized fun summaries(pageFacts: ((String, String) -> PageFacts?)? = null): Map<ChatKey, Summary> {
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
            val excluded = BooleanArray(list.size)
            val newest = HashMap<String, Int>()
            for (index in list.indices) {
                val entry = list[index]
                if (entry.kind == "page" && entry.pageKey.isNotEmpty()) {
                    val facts = pageFacts?.invoke(entry.pageKey, entry.label)
                    if (facts != null && !facts.present) {
                        excluded[index] = true
                        continue
                    }
                    val group = pageGroupKey(entry)
                    val old = newest[group]
                    if (old == null || entry.timeMs >= list[old].timeMs) newest[group] = index
                }
            }
            val visible = ArrayList<Stored>(list.size)
            for (index in list.indices) {
                if (excluded[index]) continue
                val entry = list[index]
                if (entry.kind == "page" && entry.pageKey.isNotEmpty()) {
                    if (newest[pageGroupKey(entry)] != index) continue
                    val title = pageFacts?.invoke(entry.pageKey, entry.label)?.title
                    visible += if (!title.isNullOrEmpty() && entry.caption != title) entry.copy(caption = title) else entry
                } else {
                    visible += entry
                }
            }
            val last = visible.lastOrNull() ?: continue
            val seenHere = seen[storage]?.toSet().orEmpty()
            out[key] = Summary(last, visible.count { !it.own && it.id !in seenHere })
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

    /** A page (or, with no label, every page of that author key) left this phone: drop its arrivals and seen marks. */
    @Synchronized fun removePage(pageKey: String, label: String? = null) {
        val rows = all()
        val doomed = rows.values.flatten()
            .filter { it.kind == "page" && it.pageKey == pageKey && (label == null || it.label == label) }
            .map { it.id }.toSet()
        if (doomed.isEmpty()) return
        for ((_, list) in rows) list.removeAll { it.id in doomed }
        rows.entries.removeAll { it.value.isEmpty() }
        save(rows)
        for (id in doomed) captions.remove(id)
        dropSeen(doomed)
    }

    /** Delete all pages: page previews and unread marks go; photos and voice notes stay. */
    @Synchronized fun clearPages() {
        val rows = all()
        val doomed = rows.values.flatten().filter { it.kind == "page" }.map { it.id }.toSet()
        if (doomed.isEmpty()) return
        for ((_, list) in rows) list.removeAll { it.id in doomed }
        rows.entries.removeAll { it.value.isEmpty() }
        save(rows)
        for (id in doomed) captions.remove(id)
        dropSeen(doomed)
    }

    private fun dropSeen(ids: Set<String>) {
        val seen = seenAll()
        var changed = false
        for (list in seen.values) if (list.removeAll { it in ids }) changed = true
        if (!changed) return
        val root = JSONObject()
        for ((key, list) in seen) root.put(key, JSONArray(list))
        prefs.edit().putString("seen", root.toString()).apply()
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
        if (stored.kind == "page") {
            val title = PageHtml.cleanLine(stored.caption.orEmpty(), 80)
            return if (title.isEmpty()) "Page" else "Page: $title"
        }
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
        pageFacts: ((String, String) -> PhotoArrivalStore.PageFacts?)? = null,
    ): List<ChatInbox.Row> {
        fun preview(last: PhotoArrivalStore.Stored) =
            PhotoEventWords.preview(last, photoWord, voiceWord, you)
        val stored = store.summaries(pageFacts)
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
