package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject
import java.io.ByteArrayOutputStream
import java.io.DataInputStream
import java.io.DataOutputStream
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import java.util.concurrent.LinkedBlockingQueue

/**
 * The far end of every link's local pipe in the link test screen (E-100), in place of the node: no identity, no
 * contacts, no messages. The phones say a random run number and whom they are linked to, send pings directly and
 * through one other phone, and now and then a burst of filler to time it. Of two links to the same phone, the one
 * with the smaller number closes the newer one, as the node does (E-40), unless the older one has gone quiet.
 *
 * A phone counts as linked only while something arrived from it and it answered a ping, both within [ALIVE_MS]. A link
 * that stays open without that is "silent". The test never closes a silent link: seeing them is what it is for.
 *
 * Frames on a link: two bytes of length, one byte of type, the rest. Safe to call from several threads.
 */
internal class LinkTestNode(private val run: Int, private val clock: () -> Long) {
    companion object {
        private const val HELLO = 1
        private const val PING = 2
        private const val PONG = 3
        private const val FILL = 4
        private const val FILL_END = 5
        private const val FILL_ACK = 6
        const val PING_MS = 5_000L
        const val BURST_MS = 60_000L
        private const val FILL_BYTES = 1_000
        /** What one burst really sends, and what its speed is worked out from. */
        const val BURST_BYTES = 32 * FILL_BYTES
        const val ALIVE_MS = 15_000L
        /** How long a closed link may take to send what was queued for it. */
        const val END_MS = 3_000L
        private const val MAX_ENDED = 200
        private const val LOST_MS = 30_000L
        private const val MAX_QUEUED = 256
        private val EOF = ByteArray(0)
    }

    private val links = LinkedHashMap<String, Pipe>()
    /** Whom the link on a slot reached, also after it ended. */
    private val reached = HashMap<String, Int>()
    private var order = 0
    private var sequence = 0
    private val pings = HashMap<Int, Pair<Long, Int>>() // sequence: when it left and over how many links
    private var nextPingMs = 0L
    private val linked = HashSet<Int>()
    private val ended = ArrayList<Pipe>()
    private var silentEnded = 0
    var burstsStarted = 0
        private set
    var burstsFinished = 0
        private set

    /** Round trips in milliseconds, and bytes per second of the bursts, since the start. */
    val direct = ArrayList<Long>()
    val twoHops = ArrayList<Long>()
    val speeds = ArrayList<Long>()
    var lost = 0
        private set
    var secondLinksClosed = 0
        private set
    /** How often a linked phone was left with no link at all. A second link that ends does not count. */
    var phonesLost = 0
        private set

    fun connect(): RawPipeStream = Pipe()

    /** The run numbers of the phones that are linked now: heard from and answering. */
    @Synchronized fun neighbours(): List<Int> {
        val now = clock()
        return links.values.filter { alive(it, now) }.mapNotNull { it.peer }.distinct()
    }

    @Synchronized fun silentLinks(): Int {
        val now = clock()
        return links.values.count { silent(it, now) }
    }

    /** How many links were ever silent, open or not. */
    @Synchronized fun silentLinksSeen(): Int = silentEnded + links.values.count { it.everSilent }

    /** Every link of the run, the ended ones first. Times are whole seconds; [startedMs] is the start of the run. */
    @Synchronized fun linkRecords(startedMs: Long): JSONArray {
        val now = clock()
        val out = JSONArray()
        (ended + links.values).forEach { pipe ->
            val at = pipe.endedMs ?: now
            fun since(then: Long?): Any = if (then == null) JSONObject.NULL else (at - then) / 1000
            val record = JSONObject().put("link", pipe.order).put("peer", pipe.peer ?: JSONObject.NULL)
                .put("open", pipe.endedMs == null).put("opened_s", (pipe.attachedMs - startedMs) / 1000)
                .put("age_s", (at - pipe.attachedMs) / 1000).put("bytes_in", pipe.bytesIn).put("bytes_out", pipe.bytesOut)
                .put("since_byte_s", since(pipe.lastByteMs)).put("since_answer_s", since(pipe.lastAnswerMs))
                .put("silent", pipe.endedMs == null && silent(pipe, now)).put("ever_silent", pipe.everSilent)
            // Right on both ends, unlike the radio's event, which only the dialling end can tell (E-100).
            if (pipe.endedMs != null) record.put("other_link_remained", pipe.otherRemained)
            out.put(record)
        }
        return out
    }

    private fun alive(pipe: Pipe, now: Long) = pipe.peer != null &&
        pipe.lastByteMs?.let { now - it < ALIVE_MS } == true && pipe.lastAnswerMs?.let { now - it < ALIVE_MS } == true

    /** Open for [ALIVE_MS] or longer and not alive. A younger link is still on its way. */
    private fun silent(pipe: Pipe, now: Long) = now - pipe.attachedMs >= ALIVE_MS && !alive(pipe, now)

    /** Notes silent links, lost and found phones, and tells the neighbours when the linked phones changed. */
    private fun update() {
        val now = clock()
        links.values.forEach { if (silent(it, now)) it.everSilent = true }
        val alive = neighbours().toSet()
        // Not lost while a young link to it is still on its way.
        val gone = linked.filter { peer ->
            peer !in alive && links.values.none { it.peer == peer && !silent(it, now) }
        }
        phonesLost += gone.size
        linked.removeAll(gone.toSet())
        if (linked.addAll(alive) || gone.isNotEmpty()) hello()
    }

    @Synchronized fun delays(): Pair<List<Long>, List<Long>> = direct.toList() to twoHops.toList()

    /** Call about once a second. */
    @Synchronized fun tick() {
        val now = clock()
        pings.entries.removeAll { (_, sent) -> (now - sent.first > LOST_MS).also { if (it) lost++ } }
        // A closed link whose queue nothing takes is ended here.
        links.values.filter { pipe -> pipe.endingMs?.let { now - it >= END_MS } == true }.forEach {
            it.queue.clear()
            it.close()
        }
        update()
        for (pipe in links.values) {
            if (pipe.peer == null) continue
            if (pipe.burst == null && now >= pipe.nextBurstMs) burst(pipe, now)
            if (pipe.burst?.let { now - it.second > LOST_MS * 4 } == true) pipe.burst = null
        }
        if (now < nextPingMs) return
        nextPingMs = now + PING_MS
        // Each link is pinged, also a second one to the same phone: each must answer for itself.
        val near = HashSet<Int>()
        for (pipe in links.values) pipe.peer?.let { near.add(it); ping(pipe, it, 1, now) }
        val far = HashMap<Int, Pipe>()
        for (pipe in links.values) {
            if (!alive(pipe, now)) continue
            for (other in pipe.heard) if (other != run && other !in near) far.putIfAbsent(other, pipe)
        }
        for ((peer, via) in far) ping(via, peer, 2, now)
    }

    private fun ping(pipe: Pipe, to: Int, hops: Int, now: Long) {
        val id = ++sequence
        pings[id] = now to hops
        pipe.send(PING) { writeInt(id); writeInt(run); writeInt(to); writeByte(1) }
    }

    private fun burst(pipe: Pipe, now: Long) {
        val id = ++sequence
        pipe.burst = id to now
        burstsStarted++
        pipe.nextBurstMs = now + BURST_MS
        repeat(BURST_BYTES / FILL_BYTES) { pipe.send(FILL) { write(ByteArray(FILL_BYTES)) } }
        pipe.send(FILL_END) { writeInt(id) }
    }

    private fun attach(pipe: Pipe, header: JSONObject) {
        if (header.has("ended")) {
            val slot = header.getString("ended")
            val peer = reached[slot]
            val other = links.entries.firstOrNull { it.key != slot && peer != null && it.value.peer == peer }?.key
            val body = JSONObject().put("also_on", other ?: JSONObject.NULL).toString().toByteArray()
            val answer = ByteArrayOutputStream()
            DataOutputStream(answer).apply { writeInt(body.size); write(body) }
            pipe.queue.put(answer.toByteArray())
            return
        }
        val slot = header.getString("slot")
        pipe.slot = slot
        pipe.order = ++order
        pipe.attachedMs = clock()
        pipe.nextBurstMs = clock() + 10_000 + (order % 8) * 3_000L // not all at once
        reached.remove(slot)
        links[slot] = pipe
        hello()
    }

    private fun hello() {
        val near = neighbours().take(32)
        links.values.forEach { pipe ->
            pipe.send(HELLO) { writeInt(run); writeByte(near.size); near.forEach { writeInt(it) } }
        }
    }

    private fun receive(pipe: Pipe, type: Int, body: DataInputStream) {
        when (type) {
            HELLO -> {
                val peer = body.readInt()
                if (peer == run) return
                val heard = List(body.readUnsignedByte()) { body.readInt() }
                val news = pipe.peer != peer
                pipe.peer = peer
                pipe.heard = heard
                pipe.slot?.let { reached[it] = peer }
                if (!news) return
                val same = links.values.filter { it.peer == peer }.sortedBy { it.order }
                if (same.size > 1 && run < peer && !silent(same.first(), clock())) same.drop(1).forEach {
                    secondLinksClosed++
                    end(it)
                }
                ping(pipe, peer, 1, clock()) // at once, so that the phone counts without waiting for the next round
            }
            PING -> {
                val id = body.readInt(); val from = body.readInt(); val to = body.readInt()
                val more = body.readUnsignedByte()
                if (to == run) pipe.send(PONG) { writeInt(id); writeInt(from); writeInt(to) }
                else if (more > 0) links.values.firstOrNull { it.peer == to }
                    ?.send(PING) { writeInt(id); writeInt(from); writeInt(to); writeByte(more - 1) }
            }
            PONG -> {
                val id = body.readInt(); val from = body.readInt(); val to = body.readInt()
                if (from != run) {
                    links.values.firstOrNull { it.peer == from }?.send(PONG) { writeInt(id); writeInt(from); writeInt(to) }
                    return
                }
                val (sent, hops) = pings.remove(id) ?: return
                (if (hops == 1) direct else twoHops).add(clock() - sent)
                if (hops == 1 && pipe.peer == to) {
                    pipe.lastAnswerMs = clock()
                    update()
                }
            }
            FILL_END -> { val id = body.readInt(); pipe.send(FILL_ACK) { writeInt(id) } }
            FILL_ACK -> {
                val burst = pipe.burst ?: return
                if (body.readInt() != burst.first) return
                pipe.burst = null
                burstsFinished++
                speeds.add(BURST_BYTES * 1000L / maxOf(1L, clock() - burst.second))
            }
        }
    }

    /** Close [pipe] after what is queued for it: the other end may not have heard the hello yet. */
    private fun end(pipe: Pipe) {
        if (pipe.endingMs != null) return
        pipe.endingMs = clock()
        pipe.queue.put(EOF)
    }

    private fun gone(pipe: Pipe) {
        val slot = pipe.slot ?: return
        if (links[slot] !== pipe) return
        val now = clock()
        if (silent(pipe, now)) pipe.everSilent = true
        links.remove(slot)
        pipe.endedMs = now
        pipe.otherRemained = pipe.peer != null && links.values.any { it.peer == pipe.peer }
        pipe.queue.clear()
        pipe.queue.put(EOF)
        ended.add(pipe)
        if (ended.size > MAX_ENDED && ended.removeAt(0).everSilent) silentEnded++
        update()
    }

    private inner class Pipe : RawPipeStream {
        var slot: String? = null
        var peer: Int? = null
        var heard: List<Int> = emptyList()
        var order = 0
        var burst: Pair<Int, Long>? = null
        var nextBurstMs = 0L
        var attachedMs = 0L
        var endedMs: Long? = null
        var lastByteMs: Long? = null
        var lastAnswerMs: Long? = null
        var everSilent = false
        /** When this node closed the link; nothing more is queued for it. */
        var endingMs: Long? = null
        var otherRemained = false
        /** What came over the radio, and what was handed to the bridge to send. */
        var bytesIn = 0L
        @Volatile var bytesOut = 0L
        val queue = LinkedBlockingQueue<ByteArray>()
        private var buffer = ByteArray(0)
        private var attached = false
        @Volatile private var closed = false

        fun send(type: Int, write: DataOutputStream.() -> Unit) {
            if (closed || endingMs != null || queue.size >= MAX_QUEUED) return
            val bytes = ByteArrayOutputStream()
            DataOutputStream(bytes).write()
            val frame = ByteArrayOutputStream(bytes.size() + 3)
            DataOutputStream(frame).apply { writeShort(bytes.size() + 1); writeByte(type); bytes.writeTo(this) }
            queue.put(frame.toByteArray())
        }

        /** Everything that the bridge writes: first the attach header, then what came over the radio. */
        private fun take(bytes: ByteArray) = synchronized(this@LinkTestNode) {
            if (attached) {
                bytesIn += bytes.size
                lastByteMs = clock()
            }
            buffer += bytes
            var at = 0
            while (!closed) {
                val prefix = if (attached) 2 else 4
                if (buffer.size - at < prefix) break
                var length = 0
                for (i in 0 until prefix) length = (length shl 8) or (buffer[at + i].toInt() and 255)
                if (length < 1 || length > 4096) throw IOException("not a link test frame")
                if (buffer.size - at - prefix < length) break
                val frame = buffer.copyOfRange(at + prefix, at + prefix + length)
                at += prefix + length
                if (!attached) {
                    attached = true
                    attach(this, JSONObject(String(frame)))
                } else {
                    receive(this, frame[0].toInt(), DataInputStream(frame.inputStream(1, frame.size - 1)))
                }
            }
            buffer = buffer.copyOfRange(at, buffer.size)
        }

        override val outputStream = object : OutputStream() {
            override fun write(b: Int) = take(byteArrayOf(b.toByte()))
            override fun write(b: ByteArray, off: Int, len: Int) = take(b.copyOfRange(off, off + len))
        }

        override val inputStream = object : InputStream() {
            private var current = EOF
            private var used = 0
            override fun read(): Int {
                val one = ByteArray(1)
                return if (read(one, 0, 1) < 1) -1 else one[0].toInt() and 255
            }

            override fun read(b: ByteArray, off: Int, len: Int): Int {
                if (used == current.size) {
                    if (closed && queue.isEmpty()) return -1
                    current = queue.take()
                    used = 0
                    if (current.isEmpty()) return -1
                }
                val count = minOf(len, current.size - used)
                current.copyInto(b, off, used, used + count)
                used += count
                bytesOut += count
                return count
            }
        }

        override fun close() {
            synchronized(this@LinkTestNode) {
                if (closed) return
                closed = true
                queue.put(EOF)
                gone(this)
            }
        }
    }
}
