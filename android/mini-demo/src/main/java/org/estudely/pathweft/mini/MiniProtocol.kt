package org.estudely.pathweft.mini

import org.json.JSONArray
import org.json.JSONObject
import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.security.MessageDigest
import java.security.SecureRandom
import java.util.Base64
import java.util.zip.GZIPInputStream
import java.util.zip.GZIPOutputStream
import kotlin.math.max

/**
 * The wire format between two Pathweft Mini phones. Pure Kotlin so every limit, split, join and
 * parse rule is tested on the JVM without Android.
 *
 * A message is one Pathweft app text (1..512 UTF-8 bytes), a compact JSON object:
 *  - page part:   {"k":"p","t":<transfer>,"i":<index>,"n":<count>,"h":<sha256 on part 0>,"p":<page>,"ti":<title>,"c":<colour>,"d":<base64url chunk>}
 *  - ack:         {"k":"a","t":<transfer>,"n":<count>,"r":"0-3,5","f":1 when verified}
 *  - entry:       {"k":"e","p":<page>,"r":"s"|"p","q":<seq>,"a":<at ms>,"d":<JSON object>}
 *  - entry ack:   {"k":"x","p":<page>,"r":"s"|"p","q":<seq>}
 *  - name ask:    {"k":"n","q":1,"n":<name>}
 *  - name answer: {"k":"n","a":1,"n":<name>}
 *
 * A normal transfer id is 8..32 hex chars. A page passed on by a receiver uses a
 * transfer id with a single "p" prefix before 15..31 hex chars: the same 16-char length as a
 * normal transfer id, so part count and chunk sizes do not change, and the receiver can tell
 * that the sender is passing the page on rather than claiming to be its author.
 */
object MiniProtocol {
    const val MAX_MESSAGE_BYTES = 512
    const val MAX_GZIP_BYTES = 24 * 1024
    const val MAX_UNCOMPRESSED_BYTES = 256 * 1024
    const val MAX_POST_BYTES = 380
    const val MAX_STORAGE_BYTES = 16 * 1024
    const val MAX_PAGE_ID_BYTES = 32
    const val MAX_TITLE_BYTES = 80
    const val MAX_NAME_BYTES = 64
    const val MAX_COLOR_BYTES = 24
    const val MAX_KEY_BYTES = 128
    const val MAX_PARTS = 256
    const val MAX_LOG_ENTRIES = 500
    const val LIFETIME_MS = 15_000L
    const val ACK_LIFETIME_MS = 10_000L
    const val RESEND_MS = 8_000L

    private val pageIdRe = Regex("[A-Za-z0-9._-]{1,32}")
    private val colorRe = Regex("#[0-9A-Fa-f]{6}")
    private val tidRe = Regex("[0-9a-f]{8,32}|p[0-9a-f]{15,31}")
    private val entryIdRe = Regex("[A-Za-z0-9_-]{4,48}")
    private val hashRe = Regex("[0-9a-f]{64}")
    private val b64Re = Regex("[A-Za-z0-9_-]+")
    private val rangeRe = Regex("[0-9]+(-[0-9]+)?(,[0-9]+(-[0-9]+)?)*")

    fun utf8(s: String): ByteArray = s.toByteArray(Charsets.UTF_8)
    fun utf8Length(s: String): Int = utf8(s).size

    fun sha256Hex(bytes: ByteArray): String =
        MessageDigest.getInstance("SHA-256").digest(bytes).joinToString("") { "%02x".format(it) }

    fun gzip(bytes: ByteArray): ByteArray {
        val out = ByteArrayOutputStream()
        GZIPOutputStream(out).use { it.write(bytes) }
        return out.toByteArray()
    }

    fun gunzip(bytes: ByteArray, limit: Int = MAX_UNCOMPRESSED_BYTES): ByteArray {
        GZIPInputStream(ByteArrayInputStream(bytes)).use { inp ->
            val out = ByteArrayOutputStream()
            val buf = ByteArray(8192)
            while (true) {
                val n = inp.read(buf)
                if (n < 0) break
                if (out.size() + n > limit) throw IllegalArgumentException("page too large after unzip")
                out.write(buf, 0, n)
            }
            return out.toByteArray()
        }
    }

    fun b64UrlEncode(bytes: ByteArray): String =
        Base64.getUrlEncoder().withoutPadding().encodeToString(bytes)

    fun b64UrlDecode(s: String): ByteArray {
        if (s.isEmpty() || !b64Re.matches(s)) throw IllegalArgumentException("bad base64url")
        if (s.length % 4 == 1) throw IllegalArgumentException("bad base64url length")
        return Base64.getUrlDecoder().decode(s)
    }

    fun randomHex(bytes: Int = 8): String {
        val b = ByteArray(bytes)
        SecureRandom().nextBytes(b)
        return b.joinToString("") { "%02x".format(it) }
    }

    fun isValidPageId(s: String): Boolean =
        pageIdRe.matches(s) && utf8Length(s) <= MAX_PAGE_ID_BYTES

    fun isValidTitle(s: String): Boolean =
        s.isNotBlank() && utf8Length(s) <= MAX_TITLE_BYTES && s.none { it == '\u0000' || (it < ' ' && it != '\n') }

    fun isValidName(s: String): Boolean =
        s.isNotBlank() && utf8Length(s) <= MAX_NAME_BYTES && s.none { it == '\u0000' || it < ' ' || it == '\u007f' }

    fun isValidColor(s: String): Boolean = colorRe.matches(s) && utf8Length(s) <= MAX_COLOR_BYTES

    fun isValidTransferId(s: String): Boolean = tidRe.matches(s)

    /** True for a transfer id carrying the pass-on prefix (see the protocol note above). */
    fun isPassedOnTransfer(tid: String): Boolean = tid.startsWith("p")

    private fun newPassOnTransferId(): String = "p" + randomHex(8).take(15)

    fun isValidRole(s: String): Boolean = s == "s" || s == "p"

    fun isValidEntryId(s: String): Boolean = entryIdRe.matches(s)

    fun fallbackEntryId(pageId: String, role: String, seq: Int): String = "$role-$seq-${sha256Hex(utf8("$pageId|$role|$seq")).take(8)}"

    /** Cleans a title for sending; null when nothing usable is left or it is too long. */
    fun cleanTitle(raw: String): String? {
        val cleaned = raw.replace(Regex("[\\u0000-\\u001f\\u007f]+"), " ").trim()
        return cleaned.takeIf { isValidTitle(it) }
    }

    /** Cleans a received or sent name with the same control-character rule as titles, capped at 64 UTF-8 bytes. */
    fun cleanName(raw: String): String? {
        val cleaned = raw.replace(Regex("[\\u0000-\\u001f\\u007f]+"), " ").trim()
        if (cleaned.isEmpty()) return null
        val sb = StringBuilder()
        var i = 0
        while (i < cleaned.length) {
            val cp = cleaned.codePointAt(i)
            val ch = String(Character.toChars(cp))
            if (utf8Length(sb.toString() + ch) > MAX_NAME_BYTES) break
            sb.append(ch)
            i += Character.charCount(cp)
        }
        val out = sb.toString().trimEnd()
        return out.takeIf { isValidName(it) }
    }

    fun cleanColor(raw: String): String? {
        val trimmed = raw.trim()
        val withHash = if (trimmed.startsWith("#")) trimmed else "#$trimmed"
        return withHash.takeIf { isValidColor(it) }?.lowercase()
    }

    /** Validates and compacts a posted JSON object; null when it is not an object or is over 380 UTF-8 bytes. */
    fun validatePostJson(raw: String): String? {
        return try {
            val obj = JSONObject(raw)
            val compact = obj.toString()
            if (utf8Length(compact) > MAX_POST_BYTES) null else compact
        } catch (_: Exception) {
            null
        }
    }

    fun storageBytes(map: Map<String, String>): Int {
        var total = 0
        for ((k, v) in map) total += utf8Length(k) + utf8Length(v)
        return total
    }

    fun isValidStorageKey(key: String): Boolean =
        key.isNotEmpty() && utf8Length(key) <= MAX_KEY_BYTES && key.none { it == '\u0000' }

    // ---- Page splitting and joining ------------------------------------------------

    data class OutgoingPage(
        val transferId: String,
        val pageId: String,
        val title: String,
        val color: String,
        val hash: String,
        val count: Int,
        val chunkSize: Int,
        val payloadB64: String,
        val messages: List<String>,
        val passedOn: Boolean = false,
    )

    sealed class PrepareResult {
        data class Ok(val page: OutgoingPage) : PrepareResult()
        data class Err(val reason: String) : PrepareResult()
    }

    /** Gzips, checks the 24 KB limit, base64url-encodes and splits into <=512-byte messages. */
    fun preparePage(
        pageId: String,
        title: String,
        color: String,
        html: ByteArray,
        transferId: String? = null,
        passedOn: Boolean = false,
    ): PrepareResult {
        if (!isValidPageId(pageId)) return PrepareResult.Err("bad page id")
        val cleanT = cleanTitle(title) ?: return PrepareResult.Err("bad title")
        val cleanC = cleanColor(color) ?: return PrepareResult.Err("bad colour")
        if (transferId != null) {
            if (!isValidTransferId(transferId)) return PrepareResult.Err("bad transfer id")
            if (passedOn && !isPassedOnTransfer(transferId)) return PrepareResult.Err("bad transfer id")
        }
        if (html.isEmpty()) return PrepareResult.Err("empty page")
        val gz = gzip(html)
        if (gz.size > MAX_GZIP_BYTES) return PrepareResult.Err("too large: ${(gz.size + 1023) / 1024} KB gzipped (max 24 KB)")
        return prepareFromGzip(pageId, cleanT, cleanC, gz, transferId, passedOn)
    }

    /**
     * Prepares an already gzipped page (as received from another phone) without compressing it
     * again: the gzip bytes, SHA-256 and page bytes stay exactly the same when passed on.
     */
    fun preparePageGzip(
        pageId: String,
        title: String,
        color: String,
        gz: ByteArray,
        transferId: String? = null,
        passedOn: Boolean = false,
    ): PrepareResult {
        if (!isValidPageId(pageId)) return PrepareResult.Err("bad page id")
        val cleanT = cleanTitle(title) ?: return PrepareResult.Err("bad title")
        val cleanC = cleanColor(color) ?: return PrepareResult.Err("bad colour")
        if (transferId != null) {
            if (!isValidTransferId(transferId)) return PrepareResult.Err("bad transfer id")
            if (passedOn && !isPassedOnTransfer(transferId)) return PrepareResult.Err("bad transfer id")
        }
        if (gz.isEmpty()) return PrepareResult.Err("empty page")
        if (gz.size > MAX_GZIP_BYTES) return PrepareResult.Err("too large: ${(gz.size + 1023) / 1024} KB gzipped (max 24 KB)")
        return prepareFromGzip(pageId, cleanT, cleanC, gz, transferId, passedOn)
    }

    private fun prepareFromGzip(
        pageId: String,
        cleanT: String,
        cleanC: String,
        gz: ByteArray,
        transferId: String?,
        passedOn: Boolean,
    ): PrepareResult {
        val tid = transferId ?: if (passedOn) newPassOnTransferId() else randomHex(8)
        val pass = passedOn || isPassedOnTransfer(tid)
        val hash = sha256Hex(gz)
        val payload = b64UrlEncode(gz)
        if (payload.length > MAX_PARTS * 512) return PrepareResult.Err("too large")
        var chunkSize = 300
        var count = 1
        repeat(8) {
            count = max(1, (payload.length + chunkSize - 1) / chunkSize)
            if (count > MAX_PARTS) return PrepareResult.Err("too large")
            val header = partMessage(tid, count - 1, count, hash, pageId, cleanT, cleanC, "")
            val capacity = MAX_MESSAGE_BYTES - utf8Length(header)
            if (capacity <= 16) return PrepareResult.Err("header too long")
            if (capacity == chunkSize) return@repeat
            chunkSize = capacity
        }
        count = max(1, (payload.length + chunkSize - 1) / chunkSize)
        val messages = ArrayList<String>(count)
        var start = 0
        for (i in 0 until count) {
            val end = minOf(start + chunkSize, payload.length)
            val chunk = payload.substring(start, end)
            val msg = partMessage(tid, i, count, if (i == 0) hash else null, pageId, cleanT, cleanC, chunk)
            if (utf8Length(msg) > MAX_MESSAGE_BYTES) return PrepareResult.Err("message too long")
            messages.add(msg)
            start = end
        }
        if (start != payload.length) return PrepareResult.Err("split failed")
        return PrepareResult.Ok(OutgoingPage(tid, pageId, cleanT, cleanC, hash, count, chunkSize, payload, messages, pass))
    }

    /** Rebuilds one message of an already prepared page (after restart or for a resend). */
    fun partMessageFor(
        transferId: String,
        pageId: String,
        title: String,
        color: String,
        hash: String,
        count: Int,
        chunkSize: Int,
        payloadB64: String,
        index: Int,
    ): String? {
        if (index !in 0 until count) return null
        val start = index * chunkSize
        if (start >= payloadB64.length) return null
        val end = minOf(start + chunkSize, payloadB64.length)
        val msg = partMessage(transferId, index, count, if (index == 0) hash else null, pageId, title, color, payloadB64.substring(start, end))
        return msg.takeIf { utf8Length(it) <= MAX_MESSAGE_BYTES }
    }

    private fun partMessage(
        tid: String, index: Int, count: Int, hash: String?, pageId: String, title: String, color: String, chunk: String,
    ): String {
        val o = JSONObject()
        o.put("k", "p")
        o.put("t", tid)
        o.put("i", index)
        o.put("n", count)
        if (hash != null) o.put("h", hash)
        o.put("p", pageId)
        o.put("ti", title)
        o.put("c", color)
        o.put("d", chunk)
        return o.toString()
    }

    /** Joins parts that may arrive in any order, with duplicates; verifies count, base64, SHA-256 and gzip. */
    class PartJoiner {
        var count: Int = -1
            private set
        var hash: String? = null
            private set
        var pageId: String = ""
            private set
        var title: String = ""
            private set
        var color: String = ""
            private set
        private val chunks = HashMap<Int, String>()

        enum class Add { ADDED, DUPLICATE, BAD }

        fun restore(count: Int, hash: String?, pageId: String, title: String, color: String, chunks: Map<Int, String>) {
            this.count = count
            this.hash = hash
            this.pageId = pageId
            this.title = title
            this.color = color
            this.chunks.clear()
            this.chunks.putAll(chunks)
        }

        fun chunks(): Map<Int, String> = HashMap(chunks)

        fun add(part: Wire.Part): Add {
            if (part.index !in 0 until part.count || part.count > MAX_PARTS) return Add.BAD
            if (count == -1) {
                count = part.count
                pageId = part.pageId
                title = part.title
                color = part.color
                hash = part.hash
            } else {
                if (count != part.count || pageId != part.pageId || title != part.title || color != part.color) return Add.BAD
                if (part.index == 0) {
                    if (part.hash == null) return Add.BAD
                    if (hash != null && hash != part.hash) return Add.BAD
                    hash = part.hash
                }
            }
            if (part.index == 0 && part.hash == null) return Add.BAD
            val old = chunks[part.index]
            if (old != null) return if (old == part.chunk) Add.DUPLICATE else Add.BAD
            chunks[part.index] = part.chunk
            return Add.ADDED
        }

        fun receivedCount(): Int = chunks.size
        fun received(): Set<Int> = chunks.keys.toSet()
        fun isComplete(): Boolean = count > 0 && chunks.size == count && hash != null

        /** Concatenates the chunks and checks the SHA-256 of the whole gzip bytes. */
        fun assembleGzip(): ByteArray {
            if (!isComplete()) throw IllegalStateException("missing parts")
            val total = chunks.values.sumOf { it.length }
            val sb = StringBuilder(total)
            for (i in 0 until count) sb.append(chunks[i] ?: throw IllegalStateException("missing part $i"))
            val bytes = b64UrlDecode(sb.toString())
            if (bytes.size > MAX_GZIP_BYTES) throw IllegalArgumentException("too large")
            val actual = sha256Hex(bytes)
            if (actual != hash) throw IllegalArgumentException("wrong hash")
            return bytes
        }

        fun assembleHtml(): ByteArray = gunzip(assembleGzip())
    }

    // ---- Entry messages -----------------------------------------------------------

    fun encodeEntry(pageId: String, role: String, seq: Int, at: Long, dataJson: String, entryId: String): String? {
        if (!isValidPageId(pageId) || !isValidRole(role) || seq < 1 || seq > 1_000_000 || at < 0) return null
        if (!isValidEntryId(entryId)) return null
        if (validatePostJson(dataJson) == null) return null
        return try {
            val o = JSONObject()
            o.put("k", "e")
            o.put("p", pageId)
            o.put("r", role)
            o.put("q", seq)
            o.put("a", at)
            o.put("id", entryId)
            o.put("d", JSONObject(dataJson))
            val msg = o.toString()
            if (utf8Length(msg) > MAX_MESSAGE_BYTES) null else msg
        } catch (_: Exception) {
            null
        }
    }

    fun encodeEntryAck(pageId: String, role: String, seq: Int): String? {
        if (!isValidPageId(pageId) || !isValidRole(role) || seq < 1 || seq > 1_000_000) return null
        val msg = JSONObject().put("k", "x").put("p", pageId).put("r", role).put("q", seq).toString()
        return msg.takeIf { utf8Length(it) <= MAX_MESSAGE_BYTES }
    }

    // ---- Name questions -----------------------------------------------------------

    fun encodeNameAsk(name: String): String? {
        val clean = cleanName(name) ?: return null
        val msg = JSONObject().put("k", "n").put("q", 1).put("n", clean).toString()
        return msg.takeIf { utf8Length(it) <= MAX_MESSAGE_BYTES }
    }

    fun encodeNameAnswer(name: String): String? {
        val clean = cleanName(name) ?: return null
        val msg = JSONObject().put("k", "n").put("a", 1).put("n", clean).toString()
        return msg.takeIf { utf8Length(it) <= MAX_MESSAGE_BYTES }
    }

    // ---- Acks ---------------------------------------------------------------------

    fun encodeRanges(indices: Set<Int>): String {
        if (indices.isEmpty()) return ""
        val sorted = indices.sorted()
        val sb = StringBuilder()
        var i = 0
        while (i < sorted.size) {
            var j = i
            while (j + 1 < sorted.size && sorted[j + 1] == sorted[j] + 1) j++
            if (sb.isNotEmpty()) sb.append(',')
            if (i == j) sb.append(sorted[i]) else sb.append(sorted[i]).append('-').append(sorted[j])
            i = j + 1
        }
        return sb.toString()
    }

    fun parseRanges(text: String, count: Int): Set<Int> {
        if (count !in 1..MAX_PARTS) throw IllegalArgumentException("bad count")
        if (text.isEmpty()) return emptySet()
        if (text.length > 500 || !rangeRe.matches(text)) throw IllegalArgumentException("bad ranges")
        val out = HashSet<Int>()
        for (part in text.split(',')) {
            val dash = part.indexOf('-')
            val a: Int
            val b: Int
            if (dash < 0) {
                a = part.toInt(); b = a
            } else {
                a = part.substring(0, dash).toInt(); b = part.substring(dash + 1).toInt()
            }
            if (a < 0 || b < a || b >= count) throw IllegalArgumentException("range out of bounds")
            for (x in a..b) if (!out.add(x)) throw IllegalArgumentException("duplicate range")
        }
        return out
    }

    fun encodeAck(tid: String, count: Int, ranges: Set<Int>, done: Boolean): String? {
        if (!isValidTransferId(tid) || count !in 1..MAX_PARTS) return null
        val o = JSONObject()
        o.put("k", "a")
        o.put("t", tid)
        o.put("n", count)
        o.put("r", encodeRanges(ranges))
        if (done) o.put("f", 1)
        val msg = o.toString()
        return msg.takeIf { utf8Length(it) <= MAX_MESSAGE_BYTES }
    }

    /** Splits a sparse partial ack into messages that each fit 512 bytes. */
    fun encodeAcks(tid: String, count: Int, ranges: Set<Int>, done: Boolean): List<String> {
        val all = encodeAck(tid, count, ranges, done)
        if (all != null) return listOf(all)
        if (done) throw IllegalArgumentException("ack too long")
        val sorted = ranges.sorted()
        val out = ArrayList<String>()
        var current = LinkedHashSet<Int>()
        for (x in sorted) {
            current.add(x)
            if (encodeAck(tid, count, current, false) == null) {
                current.remove(x)
                if (current.isEmpty()) throw IllegalArgumentException("range too long")
                out.add(encodeAck(tid, count, current, false)!!)
                current = LinkedHashSet()
                current.add(x)
                if (encodeAck(tid, count, current, false) == null) throw IllegalArgumentException("range too long")
            }
        }
        if (current.isNotEmpty()) out.add(encodeAck(tid, count, current, false)!!)
        return out
    }

    // ---- Parsing ------------------------------------------------------------------

    sealed class Wire {
        data class Part(
            val tid: String, val index: Int, val count: Int, val hash: String?,
            val pageId: String, val title: String, val color: String, val chunk: String,
        ) : Wire()

        data class Ack(val tid: String, val count: Int, val ranges: Set<Int>, val done: Boolean) : Wire()

        data class Entry(
            val pageId: String, val role: String, val seq: Int, val at: Long, val dataJson: String, val entryId: String,
        ) : Wire()

        data class EntryAck(val pageId: String, val role: String, val seq: Int) : Wire()

        data class NameAsk(val name: String) : Wire()

        data class NameAnswer(val name: String) : Wire()
    }

    /** Parses one received message; null for anything unknown, malformed or over 512 UTF-8 bytes. */
    fun parse(text: String): Wire? {
        if (text.isEmpty() || utf8Length(text) > MAX_MESSAGE_BYTES) return null
        val o = try { JSONObject(text) } catch (_: Exception) { return null }
        return try {
            when (o.optString("k")) {
                "p" -> {
                    val tid = o.getString("t")
                    val index = o.getInt("i")
                    val count = o.getInt("n")
                    if (!isValidTransferId(tid) || count !in 1..MAX_PARTS || index !in 0 until count) return null
                    val pageId = o.getString("p")
                    val title = o.getString("ti")
                    val color = o.getString("c")
                    val chunk = o.getString("d")
                    if (!isValidPageId(pageId) || !isValidTitle(title) || !isValidColor(color) || chunk.isEmpty() || !b64Re.matches(chunk)) return null
                    val hash = if (index == 0) {
                        o.optString("h", "").takeIf { hashRe.matches(it) } ?: return null
                    } else {
                        if (o.has("h") && !o.isNull("h")) {
                            val h = o.optString("h")
                            if (!hashRe.matches(h)) return null
                        }
                        null
                    }
                    Wire.Part(tid, index, count, hash, pageId, title, color, chunk)
                }
                "a" -> {
                    val tid = o.getString("t")
                    val count = o.getInt("n")
                    if (!isValidTransferId(tid) || count !in 1..MAX_PARTS) return null
                    val ranges = parseRanges(o.optString("r", ""), count)
                    val done = o.optInt("f", 0) == 1
                    if (done && ranges.size != count) return null
                    Wire.Ack(tid, count, ranges, done)
                }
                "e" -> {
                    val pageId = o.getString("p")
                    val role = o.getString("r")
                    val seq = o.getInt("q")
                    val at = o.getLong("a")
                    val data = o.getJSONObject("d")
                    val dataJson = data.toString()
                    val rawId = o.optString("id", "")
                    val entryId = if (rawId.isEmpty()) fallbackEntryId(pageId, role, seq) else rawId
                    if (!isValidPageId(pageId) || !isValidRole(role) || seq !in 1..1_000_000 || at < 0) return null
                    if (!isValidEntryId(entryId)) return null
                    if (utf8Length(dataJson) > MAX_POST_BYTES) return null
                    Wire.Entry(pageId, role, seq, at, dataJson, entryId)
                }
                "x" -> {
                    val pageId = o.getString("p")
                    val role = o.getString("r")
                    val seq = o.getInt("q")
                    if (!isValidPageId(pageId) || !isValidRole(role) || seq !in 1..1_000_000) return null
                    Wire.EntryAck(pageId, role, seq)
                }
                "n" -> {
                    val name = cleanName(o.getString("n")) ?: return null
                    val q = o.optInt("q", 0)
                    val a = o.optInt("a", 0)
                    when {
                        q == 1 && a == 0 -> Wire.NameAsk(name)
                        a == 1 && q == 0 -> Wire.NameAnswer(name)
                        else -> null
                    }
                }
                else -> null
            }
        } catch (_: Exception) {
            null
        }
    }

    fun entriesToJson(entries: List<BridgeEntryView>): String {
        val arr = JSONArray()
        for (e in entries) {
            val o = JSONObject()
            o.put("seq", e.seq)
            o.put("id", e.id)
            o.put("mine", e.mine)
            o.put("data", JSONObject(e.dataJson))
            o.put("at", e.at)
            arr.put(o)
        }
        return arr.toString()
    }
}

/** One entry of a page's shared log, as the bridge returns it. */
data class BridgeEntryView(
    val seq: Int, val id: String, val role: String, val mine: Boolean, val dataJson: String, val at: Long,
)
