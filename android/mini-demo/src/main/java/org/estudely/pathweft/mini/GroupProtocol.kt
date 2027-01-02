package org.estudely.pathweft.mini

import org.json.JSONArray
import org.json.JSONObject

/** Group messages for the Table: small JSON objects, one Pathweft group text (max 512 UTF-8 bytes). */
object GroupProtocol {
    const val MAX_ALIAS_BYTES = 48
    const val MAX_ENTRY_ID_CHARS = 48

    sealed class Wire {
        data class Hello(val alias: String, val peerId: String) : Wire()
        data class Offer(
            val tid: String, val pageId: String, val hash: String, val title: String,
            val color: String, val count: Int, val peerId: String,
        ) : Wire()
        data class Part(val part: MiniProtocol.Wire.Part) : Wire()
        data class Want(
            val tid: String, val pageId: String, val hash: String, val ranges: String,
        ) : Wire()
        data class Entry(
            val pageId: String, val seq: Int, val id: String, val at: Long, val dataJson: String,
            val peerId: String,
        ) : Wire()
        /**
         * Own catch-up: asks peers for entries newer than the per-page highest counters we know.
         * Small logs also send the exact held entry ids (handles equal/lower counters from a phone
         * that posted while away); larger logs send a compact Bloom filter or counter gaps below
         * the max, all within one 512-byte group message.
         */
        data class Ask(
            val pages: Map<String, Int>,
            val peerId: String,
            val held: Map<String, Set<String>> = emptyMap(),
            val gaps: Map<String, List<IntRange>> = emptyMap(),
            val bloom: String? = null,
        ) : Wire()
        /** Own catch-up: a packed batch of entries (other phones' logs, resent as fresh messages). */
        data class Bulk(val peerId: String, val entries: List<Entry>) : Wire()
    }

    data class BulkItem(
        val pageId: String, val seq: Int, val id: String, val at: Long, val dataJson: String, val peerId: String,
    )

    private val peerIdRe = Regex("[A-Za-z0-9_-]{4,32}")
    private val rangeRe = Regex("[0-9]+(-[0-9]+)?(,[0-9]+(-[0-9]+)?)*")

    fun isValidPeerId(s: String): Boolean = peerIdRe.matches(s)

    fun cleanPeerId(raw: String): String? = raw.takeIf { isValidPeerId(it) }

    fun cleanAlias(raw: String): String? {
        val cleaned = raw.replace(Regex("[\\u0000-\\u001f\\u007f]+"), " ").trim().take(24)
        return cleaned.takeIf { it.isNotEmpty() && MiniProtocol.utf8Length(it) <= MAX_ALIAS_BYTES }
    }

    fun pageHash(html: ByteArray): String = MiniProtocol.sha256Hex(MiniProtocol.gzip(html))

    private fun fit(o: JSONObject): String? {
        val msg = o.toString()
        return msg.takeIf { MiniProtocol.utf8Length(it) <= MiniProtocol.MAX_MESSAGE_BYTES }
    }

    fun encodeHello(alias: String, peerId: String): String? {
        val clean = cleanAlias(alias) ?: return null
        if (!isValidPeerId(peerId)) return null
        return fit(JSONObject().put("k", "h").put("a", clean).put("u", peerId))
    }

    fun encodeOffer(tid: String, pageId: String, hash: String, title: String, color: String, count: Int, peerId: String): String? {
        if (!MiniProtocol.isValidTransferId(tid) || !MiniProtocol.isValidPageId(pageId)) return null
        if (!Regex("[0-9a-f]{64}").matches(hash)) return null
        val t = MiniProtocol.cleanTitle(title) ?: return null
        val c = MiniProtocol.cleanColor(color) ?: return null
        if (count !in 1..MiniProtocol.MAX_PARTS || !isValidPeerId(peerId)) return null
        return fit(JSONObject().put("k", "o").put("t", tid).put("p", pageId).put("h", hash)
            .put("ti", t).put("c", c).put("n", count).put("u", peerId))
    }

    fun encodeWant(tid: String, pageId: String, hash: String, ranges: String): String? {
        if (!MiniProtocol.isValidTransferId(tid) || !MiniProtocol.isValidPageId(pageId)) return null
        if (!Regex("[0-9a-f]{64}").matches(hash)) return null
        if (ranges.length > 400 || (ranges.isNotEmpty() && !Regex("[0-9]+(-[0-9]+)?(,[0-9]+(-[0-9]+)?)*").matches(ranges))) return null
        return fit(JSONObject().put("k", "w").put("t", tid).put("p", pageId).put("h", hash).put("r", ranges))
    }

    fun encodeEntry(pageId: String, seq: Int, id: String, at: Long, dataJson: String, peerId: String): String? {
        if (!MiniProtocol.isValidPageId(pageId) || seq < 1) return null
        if (!MiniProtocol.isValidEntryId(id) || id.length > MAX_ENTRY_ID_CHARS || at < 0) return null
        if (!isValidPeerId(peerId)) return null
        if (MiniProtocol.validatePostJson(dataJson) == null) return null
        return try {
            fit(JSONObject().put("k", "e").put("p", pageId).put("q", seq).put("i", id).put("a", at)
                .put("u", peerId).put("d", JSONObject(dataJson)))
        } catch (_: Exception) {
            null
        }
    }

    fun encodeCounterRanges(ranges: List<IntRange>): String {
        val sb = StringBuilder()
        for (r in ranges) {
            if (r.isEmpty() || r.first < 0) continue
            if (sb.isNotEmpty()) sb.append(',')
            if (r.first == r.last) sb.append(r.first)
            else sb.append(r.first).append('-').append(r.last)
        }
        return sb.toString()
    }

    private fun parseCounterRanges(raw: String): List<IntRange>? {
        if (raw.isEmpty()) return emptyList()
        if (raw.length > 240 || !rangeRe.matches(raw)) return null
        val out = ArrayList<IntRange>()
        for (part in raw.split(',')) {
            val dash = part.indexOf('-')
            val a: Int
            val b: Int
            try {
                if (dash < 0) { a = part.toInt(); b = a } else {
                    a = part.substring(0, dash).toInt()
                    b = part.substring(dash + 1).toInt()
                }
            } catch (_: Exception) { return null }
            if (a < 0 || b < a || b > 1_000_000_000) return null
            out.add(a..b)
            if (out.size > 64) return null
        }
        return out
    }

    private const val BLOOM_HASHES = 3

    private fun bloomPositions(pageId: String, id: String, bits: Int): IntArray {
        val h = MiniProtocol.sha256Hex(MiniProtocol.utf8(pageId + "|" + id))
        val out = IntArray(BLOOM_HASHES)
        for (i in 0 until BLOOM_HASHES) {
            val chunk = h.substring(i * 8, i * 8 + 8)
            out[i] = ((chunk.toLongOrNull(16) ?: 0L).toInt() and 0x7fffffff) % bits
        }
        return out
    }

    private fun encodeHeldBloom(held: Map<String, Collection<String>>, bits: Int): String {
        val bytes = ByteArray((bits + 7) / 8)
        for ((pageId, ids) in held) {
            if (!MiniProtocol.isValidPageId(pageId)) continue
            for (id in ids) {
                if (!MiniProtocol.isValidEntryId(id) || id.length > MAX_ENTRY_ID_CHARS) continue
                for (pos in bloomPositions(pageId, id, bits)) {
                    bytes[pos / 8] = (bytes[pos / 8].toInt() or (1 shl (pos % 8))).toByte()
                }
            }
        }
        return MiniProtocol.b64UrlEncode(bytes)
    }

    fun decodeBloom(raw: String): ByteArray? {
        if (raw.isEmpty() || raw.length > 400) return null
        return try {
            MiniProtocol.b64UrlDecode(raw).takeIf { it.isNotEmpty() && it.size <= 384 }
        } catch (_: Exception) { null }
    }

    fun bloomContains(bloom: ByteArray, pageId: String, id: String): Boolean {
        val bits = bloom.size * 8
        if (bits <= 0) return false
        for (pos in bloomPositions(pageId, id, bits)) {
            if ((bloom[pos / 8].toInt() and (1 shl (pos % 8))) == 0) return false
        }
        return true
    }

    fun encodeAsk(
        peerId: String,
        pages: Map<String, Int>,
        held: Map<String, Collection<String>> = emptyMap(),
        gaps: Map<String, List<IntRange>> = emptyMap(),
    ): String? {
        if (!isValidPeerId(peerId)) return null
        val cleanPages = LinkedHashMap<String, Int>()
        for ((pageId, max) in pages) {
            if (!MiniProtocol.isValidPageId(pageId) || max < 0) continue
            cleanPages[pageId] = max
        }
        fun build(overrides: Map<String, Int> = emptyMap()): JSONObject {
            val p = JSONObject()
            for ((pageId, max) in cleanPages) p.put(pageId, overrides[pageId] ?: max)
            return JSONObject().put("k", "q").put("u", peerId).put("p", p)
        }
        if (held.isNotEmpty()) {
            val i = JSONObject()
            var any = false
            for ((pageId, ids) in held) {
                if (!MiniProtocol.isValidPageId(pageId) || !cleanPages.containsKey(pageId)) continue
                val clean = ids.filter { MiniProtocol.isValidEntryId(it) && it.length <= MAX_ENTRY_ID_CHARS }
                i.put(pageId, clean.joinToString(","))
                any = true
            }
            if (any) {
                val msg = build().put("i", i).toString()
                if (MiniProtocol.utf8Length(msg) <= MiniProtocol.MAX_MESSAGE_BYTES) return msg
            }
            val cleanHeld = LinkedHashMap<String, Collection<String>>()
            for ((pageId, ids) in held) {
                if (!MiniProtocol.isValidPageId(pageId) || !cleanPages.containsKey(pageId)) continue
                cleanHeld[pageId] = ids.filter { MiniProtocol.isValidEntryId(it) && it.length <= MAX_ENTRY_ID_CHARS }
            }
            for (bits in intArrayOf(2048, 1024, 512, 256, 128)) {
                val msg = build().put("f", encodeHeldBloom(cleanHeld, bits)).toString()
                if (MiniProtocol.utf8Length(msg) <= MiniProtocol.MAX_MESSAGE_BYTES) return msg
            }
        }
        if (gaps.isNotEmpty()) {
            val g = JSONObject()
            var any = false
            for ((pageId, ranges) in gaps) {
                if (!MiniProtocol.isValidPageId(pageId) || !cleanPages.containsKey(pageId)) continue
                val enc = encodeCounterRanges(ranges)
                if (enc.isEmpty() || enc.length > 240) continue
                g.put(pageId, enc)
                any = true
            }
            if (any) {
                val msg = build().put("g", g).toString()
                if (MiniProtocol.utf8Length(msg) <= MiniProtocol.MAX_MESSAGE_BYTES) return msg
            }
        }
        val all = HashMap<String, Int>()
        for ((pageId, ranges) in gaps) if (ranges.isNotEmpty() && cleanPages.containsKey(pageId)) all[pageId] = 0
        return fit(build(all))
    }

    /** Packs entries into as few <=512-byte messages as fit; one oversized item is skipped. */
    fun encodeBulkChunks(senderPeerId: String, items: List<BulkItem>): List<String> {
        if (!isValidPeerId(senderPeerId)) return emptyList()
        val out = ArrayList<String>()
        val current = ArrayList<JSONObject>()
        fun build(list: List<JSONObject>): String {
            val arr = JSONArray()
            for (o in list) arr.put(o)
            return JSONObject().put("k", "b").put("u", senderPeerId).put("e", arr).toString()
        }
        fun flush() {
            if (current.isEmpty()) return
            val msg = build(current)
            if (MiniProtocol.utf8Length(msg) <= MiniProtocol.MAX_MESSAGE_BYTES) out.add(msg)
            current.clear()
        }
        for (it in items) {
            if (!MiniProtocol.isValidPageId(it.pageId) || it.seq < 1) continue
            if (!MiniProtocol.isValidEntryId(it.id) || it.id.length > MAX_ENTRY_ID_CHARS || it.at < 0) continue
            if (!isValidPeerId(it.peerId)) continue
            if (MiniProtocol.validatePostJson(it.dataJson) == null) continue
            val item = try {
                JSONObject().put("p", it.pageId).put("q", it.seq).put("i", it.id).put("a", it.at)
                    .put("u", it.peerId).put("d", JSONObject(it.dataJson))
            } catch (_: Exception) { continue }
            val trial = ArrayList<JSONObject>(current)
            trial.add(item)
            if (MiniProtocol.utf8Length(build(trial)) > MiniProtocol.MAX_MESSAGE_BYTES) {
                flush()
            }
            val single = build(listOf(item))
            if (MiniProtocol.utf8Length(single) <= MiniProtocol.MAX_MESSAGE_BYTES) current.add(item)
        }
        flush()
        return out
    }

    /** New entry id: 16 hex chars from 8 random bytes; unique everywhere with high probability. */
    fun newEntryId(): String = MiniProtocol.randomHex(8)

    /** Numeric seq derived from the entry id (30 bits, positive): unique per entry, fits Int and JS. */
    fun seqForEntryId(id: String): Int {
        val hex = id.filter { it in '0'..'9' || it in 'a'..'f' || it in 'A'..'F' }.padEnd(8, '0')
        val n = (hex.substring(0, 8).toLongOrNull(16) ?: 1L) and 0x3fffffffL
        return if (n <= 0L) 1 else n.toInt()
    }

    /** Parses one group text; null when unknown, malformed or over 512 bytes. */
    fun parse(text: String): Wire? {
        if (text.isEmpty() || MiniProtocol.utf8Length(text) > MiniProtocol.MAX_MESSAGE_BYTES) return null
        val o = try { JSONObject(text) } catch (_: Exception) { return null }
        return try {
            when (o.optString("k")) {
                "h" -> {
                    val alias = cleanAlias(o.getString("a")) ?: return null
                    val peerId = cleanPeerId(o.optString("u", "")) ?: return null
                    Wire.Hello(alias, peerId)
                }
                "o" -> {
                    val tid = o.getString("t")
                    val pageId = o.getString("p")
                    val hash = o.getString("h")
                    val title = o.getString("ti")
                    val color = o.getString("c")
                    val count = o.getInt("n")
                    if (!MiniProtocol.isValidTransferId(tid) || !MiniProtocol.isValidPageId(pageId)) return null
                    if (!Regex("[0-9a-f]{64}").matches(hash)) return null
                    if (!MiniProtocol.isValidTitle(title) || !MiniProtocol.isValidColor(color)) return null
                    if (count !in 1..MiniProtocol.MAX_PARTS) return null
                    val peerId = cleanPeerId(o.optString("u", "")) ?: return null
                    Wire.Offer(tid, pageId, hash, title, color, count, peerId)
                }
                "p" -> {
                    val parsed = MiniProtocol.parse(text) as? MiniProtocol.Wire.Part ?: return null
                    Wire.Part(parsed)
                }
                "w" -> {
                    val tid = o.getString("t")
                    val pageId = o.getString("p")
                    val hash = o.getString("h")
                    val ranges = o.optString("r", "")
                    if (!MiniProtocol.isValidTransferId(tid) || !MiniProtocol.isValidPageId(pageId)) return null
                    if (!Regex("[0-9a-f]{64}").matches(hash)) return null
                    if (ranges.length > 400 || (ranges.isNotEmpty() && !Regex("[0-9]+(-[0-9]+)?(,[0-9]+(-[0-9]+)?)*").matches(ranges))) return null
                    Wire.Want(tid, pageId, hash, ranges)
                }
                "e" -> {
                    val pageId = o.getString("p")
                    val seq = o.getInt("q")
                    val id = o.getString("i")
                    val at = o.getLong("a")
                    val data = o.getJSONObject("d")
                    val dataJson = data.toString()
                    if (!MiniProtocol.isValidPageId(pageId) || seq < 1) return null
                    if (!MiniProtocol.isValidEntryId(id) || id.length > MAX_ENTRY_ID_CHARS || at < 0) return null
                    if (MiniProtocol.utf8Length(dataJson) > MiniProtocol.MAX_POST_BYTES) return null
                    val peerId = cleanPeerId(o.optString("u", "")).orEmpty()
                    Wire.Entry(pageId, seq, id, at, dataJson, peerId)
                }
                "q" -> {
                    val peerId = cleanPeerId(o.optString("u", "")) ?: return null
                    val p = o.getJSONObject("p")
                    if (p.length() > 32) return null
                    val pages = LinkedHashMap<String, Int>()
                    for (key in p.keys()) {
                        if (!MiniProtocol.isValidPageId(key)) return null
                        val max = p.optInt(key, -1)
                        if (max < 0) return null
                        pages[key] = max
                    }
                    val held = LinkedHashMap<String, Set<String>>()
                    o.optJSONObject("i")?.let { im ->
                        if (im.length() > 32) return null
                        for (key in im.keys()) {
                            if (!MiniProtocol.isValidPageId(key)) return null
                            val raw = im.optString(key, "")
                            if (raw.isEmpty()) { held[key] = emptySet(); continue }
                            if (raw.length > 400) return null
                            val set = HashSet<String>()
                            for (id in raw.split(',')) {
                                if (!MiniProtocol.isValidEntryId(id) || id.length > MAX_ENTRY_ID_CHARS) return null
                                set.add(id)
                            }
                            held[key] = set
                        }
                    }
                    val gaps = LinkedHashMap<String, List<IntRange>>()
                    o.optJSONObject("g")?.let { gm ->
                        if (gm.length() > 32) return null
                        for (key in gm.keys()) {
                            if (!MiniProtocol.isValidPageId(key)) return null
                            val ranges = parseCounterRanges(gm.optString(key, "")) ?: return null
                            gaps[key] = ranges
                        }
                    }
                    val bloom = o.optString("f", "").takeIf { it.isNotEmpty() }
                    if (bloom != null && decodeBloom(bloom) == null) return null
                    Wire.Ask(pages, peerId, held, gaps, bloom)
                }
                "b" -> {
                    val sender = cleanPeerId(o.optString("u", "")) ?: return null
                    val arr = o.getJSONArray("e")
                    if (arr.length() == 0 || arr.length() > 32) return null
                    val list = ArrayList<Wire.Entry>()
                    for (i in 0 until arr.length()) {
                        val e = arr.optJSONObject(i) ?: return null
                        val pageId = e.getString("p")
                        val seq = e.getInt("q")
                        val id = e.getString("i")
                        val at = e.getLong("a")
                        val data = e.getJSONObject("d")
                        val dataJson = data.toString()
                        if (!MiniProtocol.isValidPageId(pageId) || seq < 1) return null
                        if (!MiniProtocol.isValidEntryId(id) || id.length > MAX_ENTRY_ID_CHARS || at < 0) return null
                        if (MiniProtocol.utf8Length(dataJson) > MiniProtocol.MAX_POST_BYTES) return null
                        val peerId = cleanPeerId(e.optString("u", "")).orEmpty()
                        list.add(Wire.Entry(pageId, seq, id, at, dataJson, peerId))
                    }
                    Wire.Bulk(sender, list)
                }
                else -> null
            }
        } catch (_: Exception) {
            null
        }
    }
}
