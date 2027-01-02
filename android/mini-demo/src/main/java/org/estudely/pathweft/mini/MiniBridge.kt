package org.estudely.pathweft.mini

import org.json.JSONArray
import org.json.JSONObject

data class StoredEntry(
    val role: String, val seq: Int, val id: String, val dataJson: String, val at: Long, var acked: Boolean,
)

data class OwnUnackedEntry(
    val contact: String, val pageId: String, val localStarter: Boolean,
    val role: String, val seq: Int, val id: String, val dataJson: String, val at: Long,
) {
    val attemptKey: String get() = "e:$pageId:$contact:$role:$seq"
}

object StorageLimits {
    /** Returns null on success, or a plain reason for the page. */
    fun validateKey(key: String): String? =
        if (!MiniProtocol.isValidStorageKey(key)) "bad key" else null

    fun validate(key: String, value: String, existing: Map<String, String>): String? {
        validateKey(key)?.let { return it }
        val candidate = HashMap(existing)
        candidate[key] = value
        if (MiniProtocol.storageBytes(candidate) > MiniProtocol.MAX_STORAGE_BYTES) return "storage full (16 KB per page)"
        return null
    }
}

/**
 * The page-to-page log and storage behind the JavaScript bridge. Pure Kotlin, persisted as JSON
 * in [Store]. Sequence numbers are unique across the pair: the starter phone uses odd numbers
 * (1, 3, 5…) and the other phone even numbers (2, 4, 6…), so the two logs never collide and
 * repeat deliveries can be dropped by seq alone. Order is fixed on both phones by (at, seq).
 */
class MiniBridge(private val store: Store) {
    private fun logKey(contact: String, pageId: String, localStarter: Boolean): String =
        "bridge:" + MiniProtocol.sha256Hex(MiniProtocol.utf8("$pageId|$contact|${if (localStarter) "s" else "p"}"))

    private fun ownRole(localStarter: Boolean) = if (localStarter) "s" else "p"

    private fun load(contact: String, pageId: String, localStarter: Boolean): MutableList<StoredEntry> {
        val out = ArrayList<StoredEntry>()
        val raw = store.get(logKey(contact, pageId, localStarter)) ?: return out
        try {
            val arr = JSONArray(raw)
            for (i in 0 until arr.length()) {
                val o = arr.optJSONObject(i) ?: continue
                val role = o.optString("r")
                val seq = o.optInt("q", 0)
                val data = o.optString("d")
                val at = o.optLong("a", 0L)
                if (!MiniProtocol.isValidRole(role) || seq < 1) continue
                val id = o.optString("id", "").takeIf { MiniProtocol.isValidEntryId(it) }
                    ?: MiniProtocol.fallbackEntryId(pageId, role, seq)
                out.add(StoredEntry(role, seq, id, data, at, o.optBoolean("ok", false)))
            }
        } catch (_: Exception) {
        }
        return out
    }

    private fun save(contact: String, pageId: String, localStarter: Boolean, entries: List<StoredEntry>, index: Boolean) {
        val arr = JSONArray()
        for (e in entries) {
            arr.put(JSONObject().put("r", e.role).put("q", e.seq).put("id", e.id).put("a", e.at).put("d", e.dataJson).put("ok", e.acked))
        }
        store.put(logKey(contact, pageId, localStarter), arr.toString())
        if (index) addIndex(contact, pageId, localStarter)
    }

    private fun addIndex(contact: String, pageId: String, localStarter: Boolean) {
        val raw = store.get("bridge_index")
        val arr = try { if (raw == null) JSONArray() else JSONArray(raw) } catch (_: Exception) { JSONArray() }
        val token = JSONObject().put("c", contact).put("p", pageId).put("s", localStarter).toString()
        for (i in 0 until arr.length()) if (arr.opt(i)?.toString() == token) return
        arr.put(JSONObject().put("c", contact).put("p", pageId).put("s", localStarter))
        store.put("bridge_index", arr.toString())
    }

    /** Saves a new own entry and returns its unique seq, or null when the input is invalid or the log is full. */
    @Synchronized
    fun post(contact: String, pageId: String, localStarter: Boolean, rawJson: String, now: Long): Int? {
        val dataJson = MiniProtocol.validatePostJson(rawJson) ?: return null
        val role = ownRole(localStarter)
        val entries = load(contact, pageId, localStarter)
        if (entries.size >= MiniProtocol.MAX_LOG_ENTRIES) return null
        val ownCount = entries.count { it.role == role && it.seq % 2 == (if (role == "s") 1 else 0) }
        val seq = if (role == "s") ownCount * 2 + 1 else ownCount * 2 + 2
        if (seq > 1_000_000) return null
        var id: String
        do { id = MiniProtocol.randomHex(8) } while (entries.any { it.id == id })
        entries.add(StoredEntry(role, seq, id, dataJson, now, false))
        // A very unlikely collision from a corrupted file: never double a seq.
        if (entries.count { it.role == role && it.seq == seq } > 1) return null
        save(contact, pageId, localStarter, entries, index = true)
        return seq
    }

    @Synchronized
    fun list(contact: String, pageId: String, localStarter: Boolean): List<BridgeEntryView> {
        val role = ownRole(localStarter)
        return load(contact, pageId, localStarter)
            .map { BridgeEntryView(it.seq, it.id, it.role, it.role == role, it.dataJson, it.at) }
            .sortedWith(compareBy({ it.at }, { it.seq }))
    }

    @Synchronized
    fun ownEntry(contact: String, pageId: String, localStarter: Boolean, seq: Int): BridgeEntryView? {
        val role = ownRole(localStarter)
        return load(contact, pageId, localStarter)
            .firstOrNull { it.role == role && it.seq == seq }
            ?.let { BridgeEntryView(it.seq, it.id, it.role, true, it.dataJson, it.at) }
    }

    data class ReceiveResult(val isNew: Boolean, val entry: BridgeEntryView, val localStarter: Boolean)

    /**
     * Stores a received entry (or notices a duplicate). Routing uses the sender's role: an entry
     * from role "s" belongs to the log where this phone is the peer (starter=false).
     */
    @Synchronized
    fun receiveEntry(
        contact: String, pageId: String, senderRole: String, seq: Int, at: Long, dataJson: String,
        entryId: String = MiniProtocol.fallbackEntryId(pageId, senderRole, seq),
    ): ReceiveResult? {
        if (!MiniProtocol.isValidPageId(pageId) || !MiniProtocol.isValidRole(senderRole)) return null
        if (seq < 1 || seq > 1_000_000 || at < 0) return null
        if (!MiniProtocol.isValidEntryId(entryId)) return null
        if (MiniProtocol.validatePostJson(dataJson) == null) return null
        val localStarter = senderRole == "p"
        val role = ownRole(localStarter)
        if (senderRole == role) return null
        val entries = load(contact, pageId, localStarter)
        val existing = entries.firstOrNull { it.role == senderRole && it.seq == seq }
        val view = BridgeEntryView(seq, entryId, senderRole, false, dataJson, at)
        if (existing != null) {
            return ReceiveResult(false, BridgeEntryView(existing.seq, existing.id, existing.role, false, existing.dataJson, existing.at), localStarter)
        }
        if (entries.size >= MiniProtocol.MAX_LOG_ENTRIES) return null
        entries.add(StoredEntry(senderRole, seq, entryId, dataJson, at, true))
        save(contact, pageId, localStarter, entries, index = true)
        return ReceiveResult(true, view, localStarter)
    }

    /** Marks an own entry confirmed when the peer's ack arrives. */
    @Synchronized
    fun ackOwnEntry(contact: String, pageId: String, ackRole: String, seq: Int): Boolean {
        if (!MiniProtocol.isValidRole(ackRole) || seq < 1) return false
        val localStarter = ackRole == "s"
        val entries = load(contact, pageId, localStarter)
        val entry = entries.firstOrNull { it.role == ackRole && it.seq == seq } ?: return false
        if (entry.acked) return false
        entry.acked = true
        save(contact, pageId, localStarter, entries, index = false)
        return true
    }

    @Synchronized
    fun allOwnUnacked(): List<OwnUnackedEntry> {
        val out = ArrayList<OwnUnackedEntry>()
        val raw = store.get("bridge_index") ?: return out
        val arr = try { JSONArray(raw) } catch (_: Exception) { return out }
        for (i in 0 until arr.length()) {
            val o = arr.optJSONObject(i) ?: continue
            val contact = o.optString("c")
            val pageId = o.optString("p")
            val localStarter = o.optBoolean("s")
            val role = ownRole(localStarter)
            for (e in load(contact, pageId, localStarter)) {
                if (e.role == role && !e.acked) {
                    out.add(OwnUnackedEntry(contact, pageId, localStarter, role, e.seq, e.id, e.dataJson, e.at))
                }
            }
        }
        return out.sortedWith(compareBy({ it.contact }, { it.pageId }, { it.seq }))
    }

    @Synchronized
    fun unackedCount(contact: String, pageId: String, localStarter: Boolean): Int {
        val role = ownRole(localStarter)
        return load(contact, pageId, localStarter).count { it.role == role && !it.acked }
    }

    private fun storageKey(contact: String, pageId: String): String =
        "storage:" + MiniProtocol.sha256Hex(MiniProtocol.utf8("$pageId|$contact"))

    private fun loadStorage(contact: String, pageId: String): MutableMap<String, String> {
        val out = LinkedHashMap<String, String>()
        val raw = store.get(storageKey(contact, pageId)) ?: return out
        try {
            val o = JSONObject(raw)
            for (k in o.keys()) out[k] = o.optString(k, "")
        } catch (_: Exception) {
        }
        return out
    }

    @Synchronized
    fun storageGet(contact: String, pageId: String, key: String): String? {
        if (StorageLimits.validateKey(key) != null) return null
        return loadStorage(contact, pageId)[key]
    }

    /** Returns null on success or a short error. */
    @Synchronized
    fun storageSet(contact: String, pageId: String, key: String, value: String): String? {
        if (!MiniProtocol.isValidStorageKey(key)) return "bad key"
        val map = loadStorage(contact, pageId)
        StorageLimits.validate(key, value, map)?.let { return it }
        map[key] = value
        val o = JSONObject()
        for ((k, v) in map) o.put(k, v)
        store.put(storageKey(contact, pageId), o.toString())
        return null
    }
}
