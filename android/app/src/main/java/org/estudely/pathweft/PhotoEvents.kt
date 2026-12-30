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

    data class Stored(val id: String, val kind: String, val author: String, val own: Boolean, val timeMs: Long)

    private fun all(): MutableMap<String, MutableList<Stored>> {
        val raw = prefs.getString("rows", null) ?: return mutableMapOf()
        val out = mutableMapOf<String, MutableList<Stored>>()
        val root = runCatching { JSONObject(raw) }.getOrNull() ?: return out
        for (key in root.keys()) {
            val list = mutableListOf<Stored>()
            val array = root.optJSONArray(key) ?: continue
            for (i in 0 until array.length()) {
                val row = array.optJSONObject(i) ?: continue
                list += Stored(row.optString("id"), row.optString("kind").ifEmpty { "photo" },
                    row.optString("author"), row.optBoolean("own"), row.optLong("time"))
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
        val rows = all()
        val list = rows.getOrPut(key.storageKey) { mutableListOf() }
        if (list.none { it.id == arrival.id }) list += arrival
        while (list.size > MAX_PER_CHAT) list.removeAt(0)
        save(rows)
    }

    @Synchronized fun last(key: ChatKey): Stored? = all()[key.storageKey]?.lastOrNull()

    /** Arrivals of this chat the owner has not read yet (not in [seen]). */
    @Synchronized fun unseen(key: ChatKey, seen: Set<String>): List<Stored> =
        all()[key.storageKey].orEmpty().filter { it.id !in seen }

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
        prefs.edit().remove("rows").remove("seen").apply()
    }

    companion object {
        const val MAX_PER_CHAT = 20
        const val MAX_SEEN = 256
    }
}

internal object PhotoEventWords {
    /** The chat-list preview for an arrived item standing last in its chat (words from resources, point 12). */
    fun preview(stored: PhotoArrivalStore.Stored, photoWord: String, voiceWord: String, youPrefix: String): String =
        (if (stored.own) youPrefix else "") + if (stored.kind == "voice") voiceWord else photoWord
}
