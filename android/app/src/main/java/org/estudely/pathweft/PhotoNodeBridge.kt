package org.estudely.pathweft

import android.util.Base64
import org.json.JSONObject
import java.util.concurrent.CountDownLatch
import java.util.concurrent.atomic.AtomicReference
import java.util.concurrent.TimeUnit

/*
 * The real node behind [PhotoNode], built to docs/items-node-contract.md (commit 94381fc6): the app asks the node
 * in owner commands (`item_can_send`, `item_list`, `item_read`, …) and one bridge operation (`item_send`, whose
 * payload the bridge caps at 320 KiB before parsing). Every call runs off the main thread and `item_read` calls are
 * one at a time, because all native calls share one bridge lock (contract). A command the node does not know is
 * refused, and every answer here is then the safe one: no kinds (button hidden), no items, nothing sent.
 * Bytes travel base64 only inside these calls, never in a log. `kind` stays general: voice notes are the second
 * kind and use the same commands.
 */
/** Photo-only builds list just photos; a voice row from another version is skipped, not shown unplayable. */
internal fun isPhotoItemRow(row: JSONObject): Boolean =
    row.optString("kind").ifEmpty { "photo" } == "photo"

internal object PhotoCommands {
    const val CAN_SEND = "item_can_send"
    const val SEND = "item_send"
    const val LIST = "item_list"
    const val RECIPIENTS = "item_recipients"
    const val READ = "item_read"
    const val RETRY = "item_retry"
    const val DELETE = "item_delete"
    const val DELETE_ALL = "item_delete_all"
    const val SPACE = "item_space"
    const val REVISION = "item_revision"
}

internal object PhotoNodeBridge : PhotoNode {
    /** One native call at a time (contract: `item_read` off the main thread, one at a time). */
    private val lock = Any()
    @Volatile private var lastErrorText: String? = null
    /** `canSend` answers with when they were fetched (elapsed realtime); cleared on revision change, node start, and after 30 s (point 7). */
    @Volatile private var canSendCache: Map<String, Pair<ItemCanSend, Long>> = emptyMap()
    @Volatile private var lastRevisionSeen: Long? = null
    @Volatile private var totals: Map<String, Int> = emptyMap()
    // Support probe (point 2): 0 unknown, 1 supported, -1 unsupported; at most one refused call per node start.
    @Volatile private var probeState = 0
    @Volatile private var probeRunning: Boolean? = null
    private val probeBackoff = ProbeBackoff()
    @Volatile private var nextProbeAtMs = 0L

    private fun noteRevision(result: JSONObject) {
        if (!result.has("revision") || result.isNull("revision")) return
        val rev = result.optLong("revision")
        if (lastRevisionSeen != null && lastRevisionSeen != rev) canSendCache = emptyMap()
        lastRevisionSeen = rev
    }

    /** True when the node is known to speak items, probing once per node start; false makes everything a no-op. */
    override fun supported(): Boolean {
        val runningNow = runCatching { NodeController.running }.getOrNull()
        if (probeRunning != runningNow) {
            probeState = 0
            probeRunning = runningNow
            probeBackoff.reset()
            nextProbeAtMs = 0
            canSendCache = emptyMap()
            lastRevisionSeen = null
        }
        if (probeState != 0) return probeState > 0
        val now = runCatching { android.os.SystemClock.elapsedRealtime() }.getOrDefault(0L)
        if (now in 1 until nextProbeAtMs) return false // still in the growing pause after a transient failure
        val answer = callRaw(PhotoCommands.REVISION, JSONObject())
        if (answer != null) {
            probeState = 1
            probeBackoff.reset()
            noteRevision(answer)
            return true
        }
        if (isUnknownItemCommand(lastError())) probeState = -1 // only a refusal turns photos off for good
        else nextProbeAtMs = now + probeBackoff.delayMs()
        return false
    }

    /** Whether a call may go to the node at all (probing first when still unknown). Callers are off the main thread. */
    private fun mayCall(): Boolean = probeState > 0 || supported()

    override fun lastError(): String? = lastErrorText

    private fun chatField(peerId: String, group: Boolean) =
        JSONObject().put(if (group) "group" else "contact", peerId)

    /** An owner command through `request`, waiting off the main thread; null when refused or unknown. */
    private fun call(command: String, payload: JSONObject): JSONObject? = synchronized(lock) {
        lastErrorText = null // cleared per call (small point): a stale error must not speak for this call
        val latch = CountDownLatch(1)
        val replyRef = AtomicReference(JSONObject().put("ok", false))
        try {
            NodeController.ask(command, payload) { answer ->
                replyRef.set(answer)
                latch.countDown()
            }
        } catch (_: Exception) {
            return null
        }
        try {
            if (!latch.await(30, TimeUnit.SECONDS)) lastErrorText = "item_timeout"
        } catch (_: InterruptedException) {
            Thread.currentThread().interrupt()
        }
        val reply = replyRef.get()
        if (!reply.optBoolean("ok")) {
            if (lastErrorText != "item_timeout") lastErrorText = reply.optString("error").takeIf { it.isNotEmpty() }
            return null
        }
        lastErrorText = null
        reply.optJSONObject("result")?.also { noteRevision(it) }
    }

    /** [call] without the support gate, for the probe itself. */
    private fun callRaw(command: String, payload: JSONObject): JSONObject? = call(command, payload)

    /** The `item_send` bridge operation: `submit` sends it as the operation itself, not as a `request` command. */
    private fun callSend(payload: JSONObject): JSONObject? = synchronized(lock) {
        lastErrorText = null
        val reply = try {
            NodeController.submit(PhotoCommands.SEND, payload).get(60, TimeUnit.SECONDS)
        } catch (_: java.util.concurrent.TimeoutException) {
            // The node may still have saved it: the caller reloads the list before offering Send again (point 12).
            lastErrorText = "item_timeout"
            null
        } catch (_: Exception) {
            null
        } ?: return null
        if (!reply.optBoolean("ok")) {
            lastErrorText = reply.optString("error").takeIf { it.isNotEmpty() }
            return null
        }
        lastErrorText = null
        reply.optJSONObject("result")
    }

    override fun canSend(peerId: String, group: Boolean, kind: String): ItemCanSend? {
        if (!mayCall()) return null
        val key = (if (group) "g:" else "p:") + peerId + ":" + kind
        val now = android.os.SystemClock.elapsedRealtime()
        canSendCache[key]?.let { (value, at) ->
            if (now - at < CAN_SEND_TTL_MS) return value
            canSendCache = canSendCache - key
        }
        val payload = chatField(peerId, group).put("kind", kind)
        val answer = call(PhotoCommands.CAN_SEND, payload) ?: return null
        val kindsArray = answer.optJSONArray("kinds")
        val kinds = if (kindsArray == null) emptyList()
            else List(kindsArray.length()) { kindsArray.optString(it) }.filter { it.isNotEmpty() }
        val parsed = ItemCanSend(
            kinds = kinds,
            nodeOk = answer.optBoolean("node_ok", true),
            nodeReason = answer.optString("node_reason").takeIf { it.isNotEmpty() },
            peer = answer.optString("peer").takeIf { it.isNotEmpty() },
            nearby = answer.optBoolean("nearby", false),
            membersYes = answer.optInt("members_yes", 0),
            membersNo = answer.optInt("members_no", 0),
            membersUnknown = answer.optInt("members_unknown", 0),
            membersNearby = answer.optInt("members_nearby", 0),
            group = group,
        )
        canSendCache = canSendCache + (key to (parsed to android.os.SystemClock.elapsedRealtime()))
        return parsed
    }

    override fun nearbyNow(peerId: String, group: Boolean): Boolean =
        canSend(peerId, group)?.let { if (group) it.membersNearby > 0 else it.nearby } == true

    override fun sendPhoto(
        peerId: String, group: Boolean, kind: String, thumbnail: ByteArray, data: ByteArray,
        width: Int, height: Int, durationMs: Long,
    ): String? {
        if (!mayCall()) return null
        if (data.isEmpty() || thumbnail.isEmpty()) return null
        val payload = chatField(peerId, group)
            .put("kind", kind)
            .put("thumbnail", Base64.encodeToString(thumbnail, Base64.NO_WRAP))
            .put("data", Base64.encodeToString(data, Base64.NO_WRAP))
        if (kind == "voice") payload.put("duration_ms", durationMs)
        else payload.put("width", width).put("height", height)
        val answer = callSend(payload) ?: return null
        canSendCache = emptyMap()
        return answer.optString("id").takeIf { it.isNotEmpty() }
    }

    override fun listPhotos(peerId: String, group: Boolean, start: Int, limit: Int): List<PhotoItem>? {
        if (!mayCall()) return null
        val payload = chatField(peerId, group).put("start", start).put("limit", limit.coerceIn(1, 100))
        val answer = call(PhotoCommands.LIST, payload) ?: return null // point 3: failure is null, never an empty list
        if (answer.has("total")) totals = totals + ((if (group) "g:" else "p:") + peerId to answer.optInt("total"))
        val rows = answer.optJSONArray("items") ?: return emptyList()
        val items = mutableListOf<PhotoItem>()
        for (index in 0 until rows.length()) {
            val row = rows.optJSONObject(index) ?: continue
            if (!isPhotoItemRow(row)) continue
            items += parseItem(row, peerId)
        }
        return items.asReversed()
    }

    override fun totalPhotos(peerId: String, group: Boolean): Int =
        totals[(if (group) "g:" else "p:") + peerId] ?: -1

    private fun parseItem(row: JSONObject, peerId: String): PhotoItem {
        val own = row.optBoolean("own", false)
        val author = row.optString("author")
        return PhotoItem(
            id = row.optString("id"),
            mine = own,
            peerName = if (own) peerId else author,
            status = PhotoModel.statusFor(own, row.optString("state"), row.optString("reason").takeIf { it.isNotEmpty() }),
            percent = row.optInt("progress", 0),
            width = row.optInt("width", 0),
            height = row.optInt("height", 0),
            durationMs = row.optLong("duration_ms", 0),
            bytesVersion = row.optLong("size", 0) * 31 + row.optLong("thumbnail_size", 0),
            kind = row.optString("kind").ifEmpty { "photo" },
            authorId = author,
            retryFromNode = row.optBoolean("retry", false),
            sentCount = row.optInt("recipients_sent", 0),
            recipientsTotal = row.optInt("recipients_total", 0),
            createdMs = row.optLong("created_ms", 0),
            thumbnailReady = row.optBoolean("thumbnail_ready", false),
        )
    }

    override fun recipients(itemId: String): List<PhotoMember> {
        if (!mayCall()) return emptyList()
        val answer = call(PhotoCommands.RECIPIENTS, JSONObject().put("id", itemId)) ?: return emptyList()
        val rows = answer.optJSONArray("recipients") ?: return emptyList()
        return List(rows.length()) { index ->
            val row = rows.optJSONObject(index)
            if (row == null) PhotoMember(rows.optString(index), "", null)
            else PhotoMember(
                row.optString("member"), row.optString("state"),
                row.optString("reason").takeIf { it.isNotEmpty() }, row.optInt("progress", 0),
            )
        }
    }

    /**
     * One part of one item, looping while `more` (contract): the default `max` brings a whole photo in one call,
     * but a bigger kind may not, so the loop is the rule, not the exception. One call at a time, off the main thread.
     */
    override fun readPhotoBytes(itemId: String, thumbnail: Boolean): ByteArray? {
        if (!mayCall()) return null
        return synchronized(lock) { readLoop(itemId, thumbnail) }
    }

    private fun readLoop(itemId: String, thumbnail: Boolean): ByteArray? {
        val out = java.io.ByteArrayOutputStream()
        var offset = 0
        var guard = 0
        while (guard++ < 64) {
            val payload = JSONObject().put("id", itemId)
                .put("part", if (thumbnail) "thumbnail" else "data")
                .put("offset", offset)
            val answer = callLocked(PhotoCommands.READ, payload) ?: return null
            val chunk = try {
                Base64.decode(answer.optString("bytes"), Base64.DEFAULT)
            } catch (_: Exception) {
                return null
            }
            out.write(chunk)
            offset = answer.optInt("offset", offset) + chunk.size
            if (!answer.optBoolean("more", false)) break
            if (chunk.isEmpty()) break
        }
        return out.toByteArray().takeIf { it.isNotEmpty() }
    }

    /** [call] without re-taking [lock] (for the `item_read` loop, which already holds it). */
    private fun callLocked(command: String, payload: JSONObject): JSONObject? {
        lastErrorText = null
        val latch = CountDownLatch(1)
        val replyRef = AtomicReference(JSONObject().put("ok", false))
        try {
            NodeController.ask(command, payload) { answer ->
                replyRef.set(answer)
                latch.countDown()
            }
        } catch (_: Exception) {
            return null
        }
        try {
            latch.await(30, TimeUnit.SECONDS)
        } catch (_: InterruptedException) {
            Thread.currentThread().interrupt()
        }
        val reply = replyRef.get()
        if (!reply.optBoolean("ok")) {
            lastErrorText = reply.optString("error").takeIf { it.isNotEmpty() }
            return null
        }
        lastErrorText = null
        return reply.optJSONObject("result")
    }

    override fun deletePhoto(itemId: String): Boolean {
        if (!mayCall()) return false
        val ok = call(PhotoCommands.DELETE, JSONObject().put("id", itemId)) != null
        if (ok) {
            canSendCache = emptyMap(); PhotoBitmaps.evict(itemId)
            NodeController.photoDeleted(itemId)
        }
        return ok
    }

    override fun deleteAllPhotos(): Boolean {
        if (!mayCall()) return false
        val ok = call(PhotoCommands.DELETE_ALL, JSONObject()) != null
        if (ok) {
            canSendCache = emptyMap(); PhotoBitmaps.evictAll()
            NodeController.photosDeleted()
        }
        return ok
    }

    override fun photoSpaceBytes(): Long =
        if (!mayCall()) 0L else call(PhotoCommands.SPACE, JSONObject())?.optLong("used", 0) ?: 0L

    override fun retryPhoto(itemId: String): Boolean {
        if (!mayCall()) return false
        val ok = call(PhotoCommands.RETRY, JSONObject().put("id", itemId)) != null
        if (ok) canSendCache = emptyMap()
        return ok
    }

    override fun revision(): Long? {
        if (!mayCall()) return null
        val answer = call(PhotoCommands.REVISION, JSONObject()) ?: return null
        return if (answer.has("revision")) answer.optLong("revision") else null
    }

    private const val CAN_SEND_TTL_MS = 30_000L
}
