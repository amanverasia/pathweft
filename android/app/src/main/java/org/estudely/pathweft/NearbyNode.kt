package org.estudely.pathweft

import android.app.Activity
import android.content.Context
import org.json.JSONArray
import org.json.JSONObject

/*
 * The one small interface between the Nearby screens and the node (docs/nearby-node-contract.md).
 * The real implementation calls NodeController like the other owner commands; the fake below is for
 * tests and for trying the screens. Callbacks run wherever the implementation calls them (the real
 * one on the NodeController worker): the screens hop to their own thread.
 */

internal sealed interface NearbyAnswer<out T> {
    data class Ok<T>(val value: T) : NearbyAnswer<T>
    /**
     * [error] is the node's exact error text, classified. [definitive] is true only when the failure says
     * Nearby itself is absent: `nearby_off`, or an unknown-command reply. A busy worker, "Start the network
     * first" or a timeout is short-lived and keeps the last answer.
     */
    data class Failed(val error: NearbyError, val raw: String = "") : NearbyAnswer<Nothing> {
        val definitive: Boolean
            get() = error == NearbyError.OFF || raw.contains("unknown variant")
    }
}

internal interface NearbyNode {
    fun status(done: (NearbyAnswer<NearbyStatus>) -> Unit)
    fun read(after: Long?, limit: Int, done: (NearbyAnswer<Pair<List<NearbyMessage>, Long>>) -> Unit)
    fun markRead(seq: Long, done: (NearbyAnswer<Unit>) -> Unit)
    fun setName(name: String, done: (NearbyAnswer<Pair<String, String>>) -> Unit)
    fun seenNewDay(done: (NearbyAnswer<Unit>) -> Unit)
    fun send(text: String, done: (NearbyAnswer<Pair<String, Long>>) -> Unit)
    fun block(author: String, done: (NearbyAnswer<Unit>) -> Unit)
    fun unblock(author: String, done: (NearbyAnswer<Unit>) -> Unit)
    fun blocked(done: (NearbyAnswer<List<NearbyBlocked>>) -> Unit)
    fun reportText(id: String, done: (NearbyAnswer<NearbyReport>) -> Unit)
}

/** The real node side, through NodeController's owner requests. An older node is a Failed answer, never a crash. */
internal class NodeNearbyNode : NearbyNode {
    private fun ask(command: String, payload: JSONObject = JSONObject(), done: (JSONObject) -> Unit) {
        NodeController.ask(command, payload, done)
    }

    private fun <T> reply(reply: JSONObject, parse: (JSONObject?) -> T?, done: (NearbyAnswer<T>) -> Unit) {
        if (reply.optBoolean("ok")) {
            val value = runCatching { parse(reply.optJSONObject("result")) }.getOrNull()
            if (value != null) done(NearbyAnswer.Ok(value))
            else done(NearbyAnswer.Failed(NearbyError.OTHER, reply.optString("error")))
        } else done(NearbyAnswer.Failed(NearbyError.of(reply.optString("error")), reply.optString("error")))
    }

    override fun status(done: (NearbyAnswer<NearbyStatus>) -> Unit) =
        ask("nearby_status") { reply(it, NearbyStatus::parse, done) }

    override fun read(after: Long?, limit: Int, done: (NearbyAnswer<Pair<List<NearbyMessage>, Long>>) -> Unit) {
        val payload = JSONObject().put("limit", limit.coerceIn(1, 200))
        if (after == null) payload.put("after", JSONObject.NULL) else payload.put("after", after)
        ask("nearby_read", payload) { reply(it, NearbyMessage::parsePage, done) }
    }

    override fun markRead(seq: Long, done: (NearbyAnswer<Unit>) -> Unit) =
        ask("nearby_mark_read", JSONObject().put("seq", seq)) { reply(it, { Unit }, done) }

    override fun setName(name: String, done: (NearbyAnswer<Pair<String, String>>) -> Unit) =
        ask("nearby_set_name", JSONObject().put("name", name)) { reply ->
            reply(reply, { result ->
                result?.let { NearbySafe.name(it.optString("name"), "") to NearbySafe.signs(it.optString("signs")) }
            }, done)
        }

    override fun seenNewDay(done: (NearbyAnswer<Unit>) -> Unit) =
        ask("nearby_seen_new_day") { reply(it, { Unit }, done) }

    override fun send(text: String, done: (NearbyAnswer<Pair<String, Long>>) -> Unit) =
        ask("nearby_send", JSONObject().put("text", text)) { reply ->
            reply(reply, { result -> result?.let { it.optString("id") to it.optLong("seq") } }, done)
        }

    override fun block(author: String, done: (NearbyAnswer<Unit>) -> Unit) =
        ask("nearby_block", JSONObject().put("author", author)) { reply(it, { Unit }, done) }

    override fun unblock(author: String, done: (NearbyAnswer<Unit>) -> Unit) =
        ask("nearby_unblock", JSONObject().put("author", author)) { reply(it, { Unit }, done) }

    override fun blocked(done: (NearbyAnswer<List<NearbyBlocked>>) -> Unit) =
        ask("nearby_blocked") { reply(it, NearbyBlocked::parseList, done) }

    override fun reportText(id: String, done: (NearbyAnswer<NearbyReport>) -> Unit) =
        ask("nearby_report_text", JSONObject().put("id", id)) { reply ->
            reply(reply, { result -> NearbyReport.parse(result, id) }, done)
        }
}

/** Where the screens get their node: the real one, or the fake a test or a trial puts here. */
internal object NearbyNodes {
    @Volatile var override: NearbyNode? = null
    fun get(): NearbyNode = override ?: NodeNearbyNode()
}

/**
 * An in-memory Nearby node for JVM tests, the on-screen test and trying the screens by hand.
 * Its messages are made up by whoever sets it up; nothing here talks to a real node or a network.
 */
internal class FakeNearbyNode(
    var status: NearbyStatus = NearbyStatus(
        name = "Kite", signs = "K7QD", nameDayChanged = false, devices = 3, oldDevices = 0,
        unread = 0, clockOk = true, busy = false, nextSendWaitMs = 0, latest = null,
    ),
    val messages: MutableList<NearbyMessage> = mutableListOf(),
    /** When set, every command fails with this error (an older node, or Nearby off in the node). */
    var failWith: NearbyError? = null,
    var failRaw: String = "",
    /** When set, only sending fails with this error (a wrong clock, a bad text). */
    var failSendWith: NearbyError? = null,
    /** When set, sending answers only after this delay (double-tap and pause tests). */
    var sendDelayMs: Long = 0,
    /** When set, status answers only after this delay (settings loading test). */
    var statusDelayMs: Long = 0,
) : NearbyNode {
    val blockedAuthors = mutableListOf<String>()
    /** When set, a block takes hold and then answers with this error (not saved). */
    var failBlockWith: NearbyError? = null
    var markedReadSeq: Long? = null
    var seenNewDayCalls = 0
    var nextSeq: Long = (messages.maxOfOrNull { it.seq } ?: 0) + 1
    private var ownCounter = 0

    private fun <T> failed(done: (NearbyAnswer<T>) -> Unit) {
        val error = failWith
        if (error == null) return
        done(NearbyAnswer.Failed(error, failRaw.ifEmpty { error.name.lowercase() }))
    }

    private var statusStampMs = 0L

    /** The monotonic clock on a phone; the JVM tests run without one. */
    private fun elapsedMs(): Long = try {
        android.os.SystemClock.elapsedRealtime()
    } catch (_: Throwable) {
        System.nanoTime() / 1_000_000
    }

    override fun status(done: (NearbyAnswer<NearbyStatus>) -> Unit) {
        if (statusDelayMs > 0) {
            android.os.Handler(android.os.Looper.getMainLooper()).postDelayed({ statusNow(done) }, statusDelayMs)
            return
        }
        statusNow(done)
    }

    private fun statusNow(done: (NearbyAnswer<NearbyStatus>) -> Unit) {
        if (failWith != null) return failed(done)
        val now = elapsedMs()
        val waited = if (statusStampMs > 0) now - statusStampMs else 0
        statusStampMs = now
        val remaining = (status.nextSendWaitMs - waited).coerceAtLeast(0)
        status = status.copy(nextSendWaitMs = remaining)
        val latest = messages.filterNot { it.author in blockedAuthors }.lastOrNull()
            ?.let { NearbyLatest(it.name, it.text) }
        done(NearbyAnswer.Ok(status.copy(nextSendWaitMs = remaining, latest = latest ?: status.latest)))
    }

    override fun read(after: Long?, limit: Int, done: (NearbyAnswer<Pair<List<NearbyMessage>, Long>>) -> Unit) {
        if (failWith != null) return failed(done)
        // Like the node: the page goes by arrival, and what is on it stands in the order it was written.
        val page = messages.filter { it.author !in blockedAuthors && (after == null || it.seq > after) }
            .sortedBy { it.seq }.take(limit.coerceIn(1, 200))
        val visible = messages.filter { it in page }
        done(NearbyAnswer.Ok(visible to (messages.maxOfOrNull { it.seq } ?: 0)))
    }

    override fun markRead(seq: Long, done: (NearbyAnswer<Unit>) -> Unit) {
        if (failWith != null) return failed(done)
        markedReadSeq = seq
        status = status.copy(unread = 0)
        done(NearbyAnswer.Ok(Unit))
    }

    override fun setName(name: String, done: (NearbyAnswer<Pair<String, String>>) -> Unit) {
        if (failWith != null) return failed(done)
        val clean = name.trim()
        done(when {
            clean.length !in 2..20 -> NearbyAnswer.Failed(NearbyError.BAD_NAME, "nearby_bad_name")
            clean.equals("Pathweft", true) || clean.equals("You", true) ||
                clean.equals("Admin", true) || clean.equals("Support", true) ->
                NearbyAnswer.Failed(NearbyError.RESERVED_NAME, "nearby_reserved_name")
            else -> {
                status = status.copy(name = clean)
                NearbyAnswer.Ok(clean to status.signs)
            }
        })
    }

    override fun seenNewDay(done: (NearbyAnswer<Unit>) -> Unit) {
        if (failWith != null) return failed(done)
        seenNewDayCalls++
        status = status.copy(nameDayChanged = false)
        done(NearbyAnswer.Ok(Unit))
    }

    override fun send(text: String, done: (NearbyAnswer<Pair<String, Long>>) -> Unit) {
        if (sendDelayMs > 0) {
            android.os.Handler(android.os.Looper.getMainLooper()).postDelayed({ sendNow(text, done) }, sendDelayMs)
            return
        }
        sendNow(text, done)
    }

    private fun sendNow(text: String, done: (NearbyAnswer<Pair<String, Long>>) -> Unit) {
        if (failWith != null) return failed(done)
        failSendWith?.let {
            if (it == NearbyError.CLOCK) status = status.copy(clockOk = false)
            done(NearbyAnswer.Failed(it, "nearby_" + it.name.lowercase())); return
        }
        val waited = elapsedMs() - statusStampMs
        if (status.nextSendWaitMs > waited && statusStampMs > 0) {
            done(NearbyAnswer.Failed(NearbyError.TOO_FAST, "nearby_too_fast")); return
        }
        if (status.name.isNullOrEmpty()) {
            done(NearbyAnswer.Failed(NearbyError.NO_NAME, "nearby_no_name")); return
        }
        ownCounter++
        val seq = nextSeq++
        val message = NearbyMessage(
            id = "own-$ownCounter", seq = seq, author = "own-author", name = status.name.orEmpty(),
            signs = status.signs, text = NearbySafe.text(text), writtenAtMs = System.currentTimeMillis(),
            ageMs = 0, own = true, state = "waiting", sameNameBeforeMs = null,
        )
        messages += message
        done(NearbyAnswer.Ok(message.id to seq))
    }

    override fun block(author: String, done: (NearbyAnswer<Unit>) -> Unit) {
        if (failWith != null) return failed(done)
        if (author !in blockedAuthors) blockedAuthors += author
        failBlockWith?.let { return done(NearbyAnswer.Failed(it, "nearby_not_saved")) }
        done(NearbyAnswer.Ok(Unit))
    }

    override fun unblock(author: String, done: (NearbyAnswer<Unit>) -> Unit) {
        if (failWith != null) return failed(done)
        blockedAuthors.remove(author)
        done(NearbyAnswer.Ok(Unit))
    }

    override fun blocked(done: (NearbyAnswer<List<NearbyBlocked>>) -> Unit) {
        if (failWith != null) return failed(done)
        done(NearbyAnswer.Ok(blockedAuthors.mapNotNull { author ->
            messages.lastOrNull { it.author == author }?.let { NearbyBlocked(author, it.name, it.signs) }
                ?: NearbyBlocked(author, "", "")
        }))
    }

    override fun reportText(id: String, done: (NearbyAnswer<NearbyReport>) -> Unit) {
        if (failWith != null) return failed(done)
        val message = messages.firstOrNull { it.id == id } ?: run {
            done(NearbyAnswer.Failed(NearbyError.UNKNOWN_MESSAGE, "nearby_unknown")); return
        }
        done(NearbyAnswer.Ok(NearbyReport(message.id, message.name, message.signs, message.text, message.writtenAtMs)))
    }
}
