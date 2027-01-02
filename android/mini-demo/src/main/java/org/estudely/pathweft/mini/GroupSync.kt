package org.estudely.pathweft.mini

import org.estudely.pathweft.client.GroupMessagesPage
import org.estudely.pathweft.client.GroupOutboxPage
import org.estudely.pathweft.client.GroupSendResult
import org.estudely.pathweft.client.GroupStatusPage
import org.estudely.pathweft.client.PathweftError
import org.estudely.pathweft.client.PathweftResult
import org.json.JSONArray
import org.json.JSONObject

/** One record of a table group. */
data class TableInfo(val group: String, val name: String, val alias: String, val createdAt: Long)

/** A built-in page shipped in the app's assets. */
data class BuiltinPage(val id: String, val title: String, val color: String, val html: ByteArray) {
    val hash: String by lazy { GroupProtocol.pageHash(html) }
}

data class PageItem(
    val group: String,
    val pageId: String,
    val title: String,
    val color: String,
    val hash: String,
    val tid: String,
    val count: Int,
    val starterId: String,
    val localStarter: Boolean,
    val available: Boolean,
    val builtin: Boolean,
    val receivedParts: Int,
    val starterAlias: String,
    val startedAt: Long = 0L,
)

/** What the table engine needs from Pathweft; the Android adapter wraps PathweftClient, tests fake it. */
interface GroupLink {
    fun status(start: Long? = null): PathweftResult<GroupStatusPage>
    fun create(name: String): PathweftResult<String>
    fun add(group: String, contact: String): PathweftResult<Boolean>
    fun send(group: String, text: String, lifetimeMs: Long): PathweftResult<GroupSendResult>
    fun messages(group: String, start: Long? = null): PathweftResult<GroupMessagesPage>
    fun outbox(group: String, start: Long? = null): PathweftResult<GroupOutboxPage>
    fun outboxForget(group: String, messageId: String): PathweftResult<Boolean>
    fun outboxCancel(group: String, messageId: String): PathweftResult<Int> = PathweftResult.Ok(0)
    fun forget(group: String, messageId: String): PathweftResult<Boolean>
    fun contacts(): PathweftResult<List<String>>
}

data class GroupEvent(val kind: String, val group: String, val pageId: String = "")

/**
 * The Table engine: table groups, peer names (hellos), page offers with on-demand parts, the
 * shared entry log, and paced group sends. Pure Kotlin over [Store] and [GroupLink], so the
 * same logic runs on Android and in JVM tests.
 *
 * Safe send rate: one group message per phone every 700 ms plus 130 ms for each peer heard
 * (2 phones 830 ms, 6 phones 1350 ms), with an 8 s lifetime so an away phone's undelivered
 * rows expire well before the 16-record group outbox cap (at most ~10-12 rows).
 */
class GroupSync(
    private val store: Store,
    private val link: GroupLink,
    private val builtins: List<BuiltinPage>,
    private val clock: () -> Long = { System.currentTimeMillis() },
    private val newId: () -> String = { MiniProtocol.randomHex(8) },
) {
    companion object {
        const val LIFETIME_MS = 8_000L
        const val BASE_INTERVAL_MS = 700L
        const val PER_PEER_INTERVAL_MS = 130L
        const val WANT_DELAY_MS = 1_200L
        const val WANT_RETRY_MS = 3_000L
        const val MAX_WANT_TRIES = 60
        const val OUTBOX_CLEAN_MS = 4_000L
        const val OUTBOX_GRACE_MS = 1_500L
        const val MAX_PAGES_PER_TICK = 12
        const val MAX_LOG_ENTRIES = 600
        const val SYNC_ASK_MIN_MS = 2_500L
        const val CATCH_UP_WINDOW_MS = 15_000L
        const val STALE_PEER_MS = 10_000L
        const val ASK_REPLY_MIN_MS = 2_000L
        const val IDLE_ASK_MS = 10_000L
        const val HOLDER_ACTIVE_MS = 20_000L
        const val ASK_REPLY_DELAY_MIN_MS = 120L
        const val ASK_REPLY_DELAY_SPREAD_MS = 330L
        private const val TABLES_KEY = "g_tables"

        private val TERMINAL = setOf("delivered", "expired", "cancelled", "cancelled_removed")
    }

    private val builtinById = builtins.associateBy { it.id }
    private val hosts = HashMap<String, PageHostListener?>()
    @Volatile var listener: ((GroupEvent) -> Unit)? = null
    private val lastSendAt = HashMap<String, Long>()
    private val lastOutboxClean = HashMap<String, Long>()
    private val lastStateJson = HashMap<String, String>()
    private val lastWantAt = HashMap<String, Long>()
    private val linkDown = HashMap<String, Boolean>()
    private val lastSyncAskAt = HashMap<String, Long>()
    private val catchUpUntil = HashMap<String, Long>()
    private val lastAskReplyAt = HashMap<String, Long>()
    private val askedOnce = HashSet<String>()
    private val pendingBulk = ArrayList<PendingBulk>()
    @Volatile private var roomOpen: String? = null

    private data class PendingBulk(val group: String, val dueAt: Long, val msg: String)

    // ---- small storage helpers ----------------------------------------------------

    private fun gkey(group: String, suffix: String): String =
        "g:" + MiniProtocol.sha256Hex(MiniProtocol.utf8(group)).take(20) + ":" + suffix

    private fun deviceId(): String {
        store.get("g_device")?.takeIf { GroupProtocol.isValidPeerId(it) }?.let { return it }
        val id = "u" + newId().take(16)
        store.put("g_device", id)
        return id
    }

    private fun builtinMatch(pageId: String, hash: String): BuiltinPage? =
        builtinById[pageId]?.takeIf { it.hash == hash }

    @Synchronized
    fun tables(): List<TableInfo> {
        val out = ArrayList<TableInfo>()
        val raw = store.get(TABLES_KEY) ?: return out
        try {
            val arr = JSONArray(raw)
            for (i in 0 until arr.length()) {
                val o = arr.optJSONObject(i) ?: continue
                val g = o.optString("g")
                if (g.length != 64) continue
                out.add(TableInfo(g, o.optString("n", "Table"), o.optString("a", "You"), o.optLong("c", 0L)))
            }
        } catch (_: Exception) {
        }
        return out
    }

    private fun saveTables(list: List<TableInfo>) {
        val arr = JSONArray()
        for (t in list) arr.put(JSONObject().put("g", t.group).put("n", t.name).put("a", t.alias).put("c", t.createdAt))
        store.put(TABLES_KEY, arr.toString())
    }

    fun table(group: String): TableInfo? = tables().firstOrNull { it.group == group }

    /** Groups Pathweft knows for this app, for the table list. */
    fun liveGroups(): List<Pair<String, String>> {
        val out = ArrayList<Pair<String, String>>()
        var start: Long? = null
        var guard = 0
        while (guard++ < 30) {
            val page = link.status(start)
            if (page !is PathweftResult.Ok) break
            for (g in page.value.groups) out.add(g.group to g.name)
            start = page.value.nextStart ?: break
        }
        return out
    }

    /** Starts a new table: creates the group, invites the ticked contacts, posts our typed name once. */
    @Synchronized
    fun startTable(name: String, alias: String, contacts: List<String>): Pair<TableInfo?, String?> {
        val cleanName = name.trim().take(60)
        if (cleanName.isEmpty()) return null to "Type a table name"
        val cleanAlias = GroupProtocol.cleanAlias(alias) ?: return null to "Type your name"
        val created = link.create(cleanName)
        if (created !is PathweftResult.Ok) return null to errorText(created)
        val group = created.value
        var failed = 0
        val pending = ArrayList<String>()
        for (c in contacts) {
            val r = link.add(group, c)
            if (r is PathweftResult.Err) {
                val msg = r.error.message.lowercase()
                if (msg.contains("outstanding invitation") || msg.contains("open invitations") || msg.contains("25 places") || msg.contains("group invitation")) {
                    pending.add(c)
                } else failed++
            }
        }
        val now = clock()
        val t = TableInfo(group, cleanName, cleanAlias, now)
        synchronized(this) {
            saveTables(tables().filter { it.group != group } + t)
            saveMeta(group, cleanName, cleanAlias, pending, now)
        }
        enqueueHello(group)
        val warning = when {
            pending.isNotEmpty() -> "${pending.size} invitation(s) wait until an earlier one is accepted (Pathweft allows 4 open at once)"
            failed > 0 -> "$failed invitation(s) could not be sent"
            else -> null
        }
        return t to warning
    }

    private fun errorText(r: PathweftResult<*>): String = when (r) {
        is PathweftResult.Err -> r.error.message
        else -> "unknown error"
    }

    private fun loadMeta(group: String): JSONObject {
        val raw = store.get(gkey(group, "meta")) ?: return JSONObject()
        return try { JSONObject(raw) } catch (_: Exception) { JSONObject() }
    }

    private fun saveMeta(group: String, name: String, alias: String, pending: List<String>? = null, lastTry: Long? = null) {
        val old = loadMeta(group)
        val o = JSONObject().put("g", group).put("n", name).put("a", alias)
        val p = JSONArray()
        if (pending != null) {
            for (c in pending) p.put(c)
        } else old.optJSONArray("pending")?.let { arr -> for (i in 0 until arr.length()) p.put(arr.optString(i)) }
        o.put("pending", p)
        o.put("lastTry", lastTry ?: old.optLong("lastTry", 0L))
        store.put(gkey(group, "meta"), o.toString())
    }

    /** Retries contacts that could not be invited because Pathweft had 4 open invitations. */
    private fun retryInvites(group: String, now: Long) {
        val meta = loadMeta(group)
        val arr = meta.optJSONArray("pending") ?: return
        if (arr.length() == 0) return
        if (now - meta.optLong("lastTry", 0L) < 5_000L) return
        val still = ArrayList<String>()
        var stopped = false
        for (i in 0 until arr.length()) {
            val contact = arr.optString(i)
            if (contact.isEmpty()) continue
            if (stopped) { still.add(contact); continue }
            val r = link.add(group, contact)
            if (r is PathweftResult.Ok) continue
            val msg = (r as PathweftResult.Err).error.message.lowercase()
            if (msg.contains("outstanding invitation") || msg.contains("open invitations") || msg.contains("25 places") || msg.contains("group invitation")) {
                still.add(contact)
                // A full slot usually means the same for the rest; try again in 5 s.
                stopped = true
            }
            // Any other refusal (contact gone from grant, blocked, left) drops the waiting invitation.
        }
        saveMeta(group, meta.optString("n", "Table"), meta.optString("a", aliasOf(group)), still, now)
    }

    private fun aliasOf(group: String): String = table(group)?.alias ?: "You"

    /** Enters a table whose invitation was accepted in Pathweft: stores the typed name and posts it once. */
    @Synchronized
    fun enterTable(group: String, name: String, alias: String): String? {
        val cleanAlias = GroupProtocol.cleanAlias(alias) ?: return "Type your name"
        val cleanName = name.trim().take(60).ifEmpty { "Table" }
        val now = clock()
        synchronized(this) {
            val existing = table(group)
            if (existing == null) saveTables(tables() + TableInfo(group, cleanName, cleanAlias, now))
            else if (existing.alias != cleanAlias) saveTables(tables().map { if (it.group == group) it.copy(alias = cleanAlias) else it })
            saveMeta(group, cleanName, cleanAlias)
            val msgs = loadMsgs(group)
            // A different typed name is a new hello so peers see it; same name is not posted twice.
            val lastHello = msgs.optString("lastHello", "")
            if (lastHello != cleanAlias) enqueueHello(group)
            requestSync(group)
        }
        return null
    }

    private fun loadMsgs(group: String): JSONObject {
        val raw = store.get(gkey(group, "msgs")) ?: return JSONObject()
        return try { JSONObject(raw) } catch (_: Exception) { JSONObject() }
    }

    private fun saveMsgs(group: String, o: JSONObject) {
        store.put(gkey(group, "msgs"), o.toString())
    }

    private fun loadPeers(group: String): JSONObject {
        val raw = store.get(gkey(group, "peers")) ?: return JSONObject()
        return try { JSONObject(raw) } catch (_: Exception) { JSONObject() }
    }

    private fun savePeers(group: String, peers: JSONObject) {
        store.put(gkey(group, "peers"), peers.toString())
    }

    fun peers(group: String): Map<String, String> {
        val out = LinkedHashMap<String, String>()
        val o = loadPeers(group)
        for (k in o.keys()) out[k] = o.optString(k, "")
        return out
    }

    private fun ownId(group: String): String {
        val me = loadMsgs(group).optString("me", "")
        return me.ifEmpty { deviceId() }
    }

    private fun loadPages(group: String): JSONArray {
        val raw = store.get(gkey(group, "pages")) ?: return JSONArray()
        return try { JSONArray(raw) } catch (_: Exception) { JSONArray() }
    }

    private fun savePages(group: String, arr: JSONArray) {
        store.put(gkey(group, "pages"), arr.toString())
    }

    private fun findPage(arr: JSONArray, pageId: String): JSONObject? {
        for (i in 0 until arr.length()) {
            val o = arr.optJSONObject(i) ?: continue
            if (o.optString("p") == pageId) return o
        }
        return null
    }

    private fun upsertPage(group: String, page: JSONObject) {
        val arr = loadPages(group)
        val out = JSONArray()
        var placed = false
        for (i in 0 until arr.length()) {
            val o = arr.optJSONObject(i) ?: continue
            if (o.optString("p") == page.optString("p")) {
                if (!placed) { out.put(page); placed = true }
            } else out.put(o)
        }
        if (!placed) out.put(page)
        savePages(group, out)
    }

    private fun pageDataKey(group: String, pageId: String) = gkey(group, "pg:$pageId")

    private fun loadPageData(group: String, pageId: String): JSONObject? {
        val raw = store.get(pageDataKey(group, pageId)) ?: return null
        return try { JSONObject(raw) } catch (_: Exception) { null }
    }

    private fun availableIds(group: String): Set<String> {
        val out = HashSet<String>()
        val arr = loadPages(group)
        for (i in 0 until arr.length()) {
            val o = arr.optJSONObject(i) ?: continue
            val p = o.optString("p")
            val h = o.optString("h")
            if (builtinMatch(p, h) != null) { out.add(p); continue }
            val d = loadPageData(group, p)
            if (d != null && d.optString("h") == h) out.add(p)
        }
        return out
    }

    @Synchronized
    fun pages(group: String): List<PageItem> {
        val out = ArrayList<PageItem>()
        val arr = loadPages(group)
        val avail = availableIds(group)
        val peersMap = peers(group)
        for (i in 0 until arr.length()) {
            val o = arr.optJSONObject(i) ?: continue
            val pageId = o.optString("p")
            val hash = o.optString("h")
            val tr = loadTransfer(group, pageId)
            val starter = o.optString("st", "")
            val alias = if (o.optBoolean("ls", false)) table(group)?.alias ?: "You"
                else peersMap[starter]?.takeIf { it.isNotEmpty() } ?: "Guest"
            out.add(PageItem(
                group = group, pageId = pageId, title = o.optString("ti"), color = o.optString("c", "#254f43"),
                hash = hash, tid = o.optString("t"), count = o.optInt("n", 1),
                starterId = starter, localStarter = o.optBoolean("ls", false),
                available = pageId in avail, builtin = builtinMatch(pageId, hash) != null,
                receivedParts = tr?.optJSONObject("chunks")?.length() ?: 0,
                starterAlias = alias,
                startedAt = o.optLong("at", 0L),
            ))
        }
        return out.sortedWith(
            compareByDescending<PageItem> { it.startedAt }.thenBy { it.title.lowercase() },
        )
    }

    /** Lists the pages a table has been offered, including the built-ins already in the app. */
    fun builtinCatalog(): List<BuiltinPage> = builtins

    /** Starts a page in the table: posts its id, hash and title; peers that lack it ask for parts. */
    @Synchronized
    fun startPage(group: String, pageId: String, title: String, color: String, html: ByteArray): String? {
        val table = table(group) ?: return "Table not found"
        val prepared = MiniProtocol.preparePage(pageId, title, color, html)
        if (prepared !is MiniProtocol.PrepareResult.Ok) return (prepared as MiniProtocol.PrepareResult.Err).reason
        val out = prepared.page
        val isBuiltin = builtinMatch(pageId, out.hash) != null
        if (!isBuiltin) {
            store.put(pageDataKey(group, pageId), JSONObject().put("h", out.hash).put("ti", out.title)
                .put("c", out.color).put("tid", out.transferId).put("payload", out.payloadB64).toString())
        }
        val page = JSONObject().put("p", pageId).put("ti", out.title).put("c", out.color).put("h", out.hash)
            .put("t", out.transferId).put("n", out.count).put("st", deviceId()).put("ls", true).put("at", clock())
        synchronized(this) {
            upsertPage(group, page)
            val offer = GroupProtocol.encodeOffer(out.transferId, pageId, out.hash, out.title, out.color, out.count, deviceId())
            if (offer != null) enqueue(group, offer, "offer", pageId)
        }
        notifyPage(group, pageId)
        notifyEvent(GroupEvent("pages", group, pageId))
        return null
    }

    /** HTML of an available page (built-in or received), or null. */
    fun pageHtml(group: String, pageId: String): ByteArray? {
        val arr = loadPages(group)
        val o = findPage(arr, pageId) ?: return null
        val hash = o.optString("h")
        builtinMatch(pageId, hash)?.let { return it.html }
        val d = loadPageData(group, pageId) ?: return null
        if (d.optString("h") != hash) return null
        return try {
            MiniProtocol.gunzip(MiniProtocol.b64UrlDecode(d.getString("payload")))
        } catch (_: Exception) {
            null
        }
    }

    fun pageTitle(group: String, pageId: String): String =
        findPage(loadPages(group), pageId)?.optString("ti") ?: "Page"

    // ---- transfers ---------------------------------------------------------------

    private fun transferKey(group: String, pageId: String) = gkey(group, "tr:$pageId")

    private fun loadTransfer(group: String, pageId: String): JSONObject? {
        val raw = store.get(transferKey(group, pageId)) ?: return null
        return try { JSONObject(raw) } catch (_: Exception) { null }
    }

    private fun saveTransfer(group: String, pageId: String, tr: JSONObject) {
        store.put(transferKey(group, pageId), tr.toString())
    }

    // ---- entries -----------------------------------------------------------------

    private fun logKey(group: String, pageId: String) = gkey(group, "e:$pageId")

    private fun loadLog(group: String, pageId: String): JSONArray {
        val raw = store.get(logKey(group, pageId)) ?: return JSONArray()
        return try { JSONArray(raw) } catch (_: Exception) { JSONArray() }
    }

    private fun saveLog(group: String, pageId: String, arr: JSONArray) {
        store.put(logKey(group, pageId), arr.toString())
    }

    /** Adds a local entry and queues it for the group; returns its seq, or null when invalid/full. */
    @Synchronized
    fun postEntry(group: String, pageId: String, data: JSONObject): Int? {
        val table = table(group) ?: return null
        val compact = MiniProtocol.validatePostJson(data.toString()) ?: return null
        val log = loadLog(group, pageId)
        if (log.length() >= MAX_LOG_ENTRIES) return null
        var id: String
        do { id = GroupProtocol.newEntryId() } while ((0 until log.length()).any { log.getJSONObject(it).optString("id") == id })
        val seq = GroupProtocol.seqForEntryId(id)
        val at = clock()
        val wire = GroupProtocol.encodeEntry(pageId, seq, id, at, compact, deviceId()) ?: return null
        val row = JSONObject().put("q", seq).put("id", id).put("f", deviceId()).put("fa", table.alias)
            .put("d", compact).put("at", at)
        log.put(row)
        saveLog(group, pageId, log)
        if (!enqueue(group, wire, "entry", pageId, id)) {
            // Queueing failed (should not happen after encodeEntry): undo the local row so the
            // caller is told plainly instead of seeing a post that will never be sent.
            val rolled = loadLog(group, pageId)
            val out = JSONArray()
            for (i in 0 until rolled.length()) {
                val r = rolled.optJSONObject(i) ?: continue
                if (r.optString("id") != id) out.put(r)
            }
            saveLog(group, pageId, out)
            return null
        }
        notifyPage(group, pageId)
        hosts[hostKey(group, pageId)]?.onPost()
        return seq
    }

    fun listEntries(group: String, pageId: String): JSONArray {
        val raw = loadLog(group, pageId)
        val table = table(group)
        val peersMap = peers(group)
        val meId = deviceId()
        val sorted = ArrayList<JSONObject>()
        for (i in 0 until raw.length()) raw.optJSONObject(i)?.let { sorted.add(it) }
        sorted.sortWith(compareBy({ it.optLong("at", 0L) }, { it.optInt("q", 0) }))
        val out = JSONArray()
        for (e in sorted) {
            val id = e.optString("id")
            val seq = e.optInt("q")
            val fromId = e.optString("f")
            val mine = fromId == meId
            val alias = if (mine) table?.alias ?: "You" else peersMap[fromId]?.takeIf { it.isNotEmpty() } ?: e.optString("fa", "").ifEmpty { "Guest" }
            out.put(EntryJson.view(seq, id, mine, fromId, alias, e.optString("d", "{}"), e.optLong("at", 0L)))
        }
        return out
    }

    // ---- outgoing queue ----------------------------------------------------------

    private fun loadOut(group: String): JSONArray {
        val raw = store.get(gkey(group, "out")) ?: return JSONArray()
        return try { JSONArray(raw) } catch (_: Exception) { JSONArray() }
    }

    private fun saveOut(group: String, arr: JSONArray) {
        store.put(gkey(group, "out"), arr.toString())
    }

    private fun enqueue(group: String, text: String, kind: String, pageId: String = "", entryId: String = ""): Boolean {
        if (text.isEmpty() || MiniProtocol.utf8Length(text) > MiniProtocol.MAX_MESSAGE_BYTES) return false
        val arr = loadOut(group)
        // Coalesce identical waiting messages (wants, hellos, offers, parts).
        for (i in 0 until arr.length()) {
            val o = arr.optJSONObject(i) ?: continue
            if (o.optString("t") == text) return true
        }
        arr.put(JSONObject().put("id", MiniProtocol.randomHex(6)).put("t", text).put("k", kind)
            .put("p", pageId).put("e", entryId).put("at", clock()).put("try", 0).put("next", 0L))
        saveOut(group, arr)
        return true
    }

    private fun enqueueHello(group: String) {
        val table = table(group) ?: return
        val alias = GroupProtocol.cleanAlias(table.alias) ?: return
        val wire = GroupProtocol.encodeHello(alias, deviceId()) ?: return
        enqueue(group, wire, "hello")
        val msgs = loadMsgs(group)
        msgs.put("lastHello", alias)
        saveMsgs(group, msgs)
    }

    private fun sendInterval(group: String): Long {
        val peerCount = peers(group).size
        return BASE_INTERVAL_MS + PER_PEER_INTERVAL_MS * peerCount.coerceAtMost(5)
    }

    private fun sendOne(group: String, now: Long): Boolean {
        val arr = loadOut(group)
        if (arr.length() == 0) return false
        val interval = sendInterval(group)
        val last = lastSendAt[group] ?: 0L
        if (now - last < interval) return false
        // Find the first item whose backoff has elapsed.
        var pick = -1
        for (i in 0 until arr.length()) {
            val o = arr.optJSONObject(i) ?: continue
            if (o.optLong("next", 0L) <= now) { pick = i; break }
        }
        if (pick < 0) return false
        val item = arr.getJSONObject(pick)
        val text = item.optString("t")
        val table = table(group)
        if (table == null) return false
        lastSendAt[group] = now
        val res = try { link.send(group, text, LIFETIME_MS) } catch (e: Exception) {
            PathweftResult.Err(PathweftError(PathweftError.Kind.REFUSED, e.message ?: "send failed"))
        }
        when (res) {
            is PathweftResult.Ok -> {
                val r = res.value
                if (r.queued) {
                    val out = JSONArray()
                    for (i in 0 until arr.length()) if (i != pick) out.put(arr.get(i))
                    saveOut(group, out)
                    val msgId = r.msgId
                    if (msgId != null) {
                        val msgs = loadMsgs(group)
                        val old = msgs.optJSONArray("own") ?: JSONArray()
                        val all = ArrayList<String>()
                        for (i in 0 until old.length()) all.add(old.optString(i))
                        all.add(msgId)
                        val trimmed = JSONArray()
                        for (s in all.takeLast(96)) trimmed.put(s)
                        msgs.put("own", trimmed)
                        saveMsgs(group, msgs)
                        val kind = item.optString("k")
                        if (kind == "hello") {
                            // Already marked lastHello when queued.
                        } else if (kind == "entry") {
                            val eid = item.optString("e")
                            val pid = item.optString("p")
                            val log = loadLog(group, pid)
                            for (i in 0 until log.length()) {
                                val row = log.optJSONObject(i) ?: continue
                                if (row.optString("id") == eid) {
                                    row.put("sent", true).put("mid", msgId)
                                }
                            }
                            saveLog(group, pid, log)
                        }
                    }
                } else {
                    // Deferred (for example checking numbers): try again shortly.
                    retryItem(arr, pick, now, 1500L, text)
                    saveOut(group, arr)
                }
            }
            is PathweftResult.Err -> {
                val kind = res.error.kind
                val msg = res.error.message.lowercase()
                if (kind == PathweftError.Kind.REVOKED || kind == PathweftError.Kind.NOT_APPROVED) {
                    hosts.values.forEach { it?.onClosed("Pathweft access was removed") }
                    listener?.invoke(GroupEvent("closed", group))
                }
                val outboxFull = msg.contains("outbox is full") || msg.contains("outboxes are full") ||
                    msg.contains("outbox file is full") || msg.contains("outbox-forget")
                val delay = when {
                    outboxFull -> {
                        lastOutboxClean[group] = 0L
                        500L
                    }
                    kind == PathweftError.Kind.TIMED_OUT -> 3_000L
                    kind == PathweftError.Kind.BUSY -> 1_500L
                    else -> 1_500L
                }
                retryItem(arr, pick, now, delay, text)
                saveOut(group, arr)
            }
        }
        return true
    }

    private fun retryItem(arr: JSONArray, pick: Int, now: Long, delay: Long, text: String) {
        val item = arr.optJSONObject(pick) ?: return
        val tries = item.optInt("try", 0) + 1
        item.put("try", tries)
        item.put("next", now + delay)
        // Keep transient wants/hellos bounded; entries and parts stay longer.
        if (tries > 40 && item.optString("k") != "entry") {
            arr.remove(pick)
        }
    }

    // ---- incoming ----------------------------------------------------------------

    private fun doneSet(msgs: JSONObject): HashSet<String> {
        val out = HashSet<String>()
        val arr = msgs.optJSONArray("done") ?: return out
        for (i in 0 until arr.length()) arr.optString(i).takeIf { it.isNotEmpty() }?.let { out.add(it) }
        return out
    }

    private fun saveDone(group: String, msgs: JSONObject, done: Set<String>) {
        val list = ArrayList(done)
        val arr = JSONArray()
        val from = maxOf(0, list.size - 380)
        for (i in from until list.size) arr.put(list[i])
        msgs.put("done", arr)
        saveMsgs(group, msgs)
    }

    private fun notifyPage(group: String, pageId: String) {
        listener?.invoke(GroupEvent("page", group, pageId))
    }

    private fun notifyEvent(e: GroupEvent) {
        listener?.invoke(e)
    }

    private fun hostKey(group: String, pageId: String) = group + "|" + pageId

    @Synchronized
    fun attachHost(group: String, pageId: String, l: PageHostListener?) {
        val key = hostKey(group, pageId)
        if (l == null) {
            hosts.remove(key)
        } else {
            hosts[key] = l
            if (table(group) != null) requestSync(group, 0L)
        }
    }

    /** Marks which table room is in front (null when none); a room or page open enables idle asks. */
    @Synchronized
    fun setRoomOpen(group: String?) {
        roomOpen = group
        if (group != null && table(group) != null) requestSync(group, 0L)
    }

    private fun tableScreenOpen(group: String): Boolean {
        if (roomOpen == group) return true
        val prefix = group + "|"
        for (key in hosts.keys) if (key.startsWith(prefix)) return true
        return false
    }

    /**
     * One engine step for all stored tables: read new group messages, process them, ask for missing
     * parts, and send at most one paced message per table. Call on a background thread.
     */
    @Synchronized
    fun tick() {
        for (t in tables()) {
            val group = t.group
            try {
                pollMessages(group)
                val now = clock()
                processPendingBulk(group, now)
                if (now < (catchUpUntil[group] ?: 0L)) requestSync(group, SYNC_ASK_MIN_MS)
                if (tableScreenOpen(group)) {
                    val heard = loadMsgs(group).optLong("heard", 0L)
                    val idle = heard <= 0L || now - heard >= IDLE_ASK_MS
                    if (idle) requestSync(group, IDLE_ASK_MS)
                }
                processWants(group)
                retryInvites(group, clock())
                sendOne(group, clock())
                cleanOutbox(group)
                notifyState(group)
            } catch (_: Exception) {
                // A broken tick must never stop the table; the next tick tries again.
            }
        }
    }

    private fun handleClosed(group: String, r: PathweftResult<*>) {
        if (r is PathweftResult.Err) {
            val kind = r.error.kind
            if (kind == PathweftError.Kind.REVOKED || kind == PathweftError.Kind.NOT_APPROVED) {
                hosts.values.forEach { it?.onClosed("Pathweft access was removed") }
                listener?.invoke(GroupEvent("closed", group))
            }
        }
    }

    private fun seenKey(group: String) = gkey(group, "seen")

    private fun loadPeerSeen(group: String): JSONObject {
        val raw = store.get(seenKey(group)) ?: return JSONObject()
        return try { JSONObject(raw) } catch (_: Exception) { JSONObject() }
    }

    private fun markPeerSeen(group: String, peerId: String, at: Long) {
        if (peerId.isEmpty() || peerId == deviceId()) return
        val o = loadPeerSeen(group)
        if (at > o.optLong(peerId, 0L)) {
            try { o.put(peerId, at) } catch (_: Exception) { return }
            store.put(seenKey(group), o.toString())
        }
    }

    private fun maxCounterForPage(group: String, pageId: String): Int {
        val log = loadLog(group, pageId)
        var max = 0
        for (i in 0 until log.length()) {
            val row = log.optJSONObject(i) ?: continue
            val k = try { JSONObject(row.optString("d", "{}")).optInt("k", 0) } catch (_: Exception) { 0 }
            if (k > max) max = k
        }
        return max
    }

    private fun counterGapsForPage(group: String, pageId: String): List<IntRange> {
        val log = loadLog(group, pageId)
        val present = sortedSetOf<Int>()
        for (i in 0 until log.length()) {
            val row = log.optJSONObject(i) ?: continue
            val k = try { JSONObject(row.optString("d", "{}")).optInt("k", 0) } catch (_: Exception) { 0 }
            if (k > 0) present.add(k)
        }
        if (present.isEmpty()) return emptyList()
        val out = ArrayList<IntRange>()
        var next = 1
        for (k in present) {
            if (k > next) out.add(next until k)
            if (k >= next) next = k + 1
        }
        return out
    }

    private fun heldIdsForPage(group: String, pageId: String): List<String> {
        val log = loadLog(group, pageId)
        val out = ArrayList<String>()
        for (i in 0 until log.length()) {
            val row = log.optJSONObject(i) ?: continue
            val id = row.optString("id")
            if (id.isNotEmpty()) out.add(id)
        }
        return out
    }

    /**
     * Own catch-up: Pathweft's catch-up sends at most 3 stored messages per 10 s per pair, so after
     * a minute away the table entries could take minutes. We ask peers with one small fresh group
     * message for entries newer than the counters (or exact held ids) we have; they answer with
     * freshly sent messages, which Pathweft delivers live. Called on join, when Pathweft comes
     * back, whenever the table screen returns to the front, and every 10 s of silence while open.
     */
    private fun requestSync(group: String, minIntervalMs: Long = SYNC_ASK_MIN_MS) {
        val now = clock()
        if (minIntervalMs > 0L && now - (lastSyncAskAt[group] ?: 0L) < minIntervalMs) return
        val pages = LinkedHashMap<String, Int>()
        val held = LinkedHashMap<String, List<String>>()
        val gaps = LinkedHashMap<String, List<IntRange>>()
        val arr = loadPages(group)
        for (i in 0 until arr.length()) {
            val pg = arr.optJSONObject(i) ?: continue
            val pageId = pg.optString("p")
            if (!MiniProtocol.isValidPageId(pageId)) continue
            pages[pageId] = maxCounterForPage(group, pageId)
            held[pageId] = heldIdsForPage(group, pageId)
            val g = counterGapsForPage(group, pageId)
            if (g.isNotEmpty()) gaps[pageId] = g
        }
        val wire = GroupProtocol.encodeAsk(deviceId(), pages, held, gaps) ?: return
        if (enqueue(group, wire, "ask")) lastSyncAskAt[group] = now
    }

    private fun inRanges(ranges: List<IntRange>, value: Int): Boolean {
        for (r in ranges) if (value in r) return true
        return false
    }

    /** One online holder covers a departed member's entries: the lowest active peer id does it. */
    private fun preferredStaleHolder(
        group: String, asker: String, author: String, seen: JSONObject, now: Long, me: String,
    ): Boolean {
        var best = me
        val ids = HashSet<String>()
        for (k in loadPeers(group).keys()) ids.add(k)
        for (k in seen.keys()) ids.add(k)
        for (pid in ids) {
            if (pid == asker || pid == author || pid == me) continue
            if (!GroupProtocol.isValidPeerId(pid)) continue
            if (now - seen.optLong(pid, 0L) < HOLDER_ACTIVE_MS && pid < best) best = pid
        }
        return best == me
    }

    private fun onAsk(group: String, w: GroupProtocol.Wire.Ask) {
        val now = clock()
        val key = group + "|" + w.peerId
        if (now - (lastAskReplyAt[key] ?: 0L) < ASK_REPLY_MIN_MS) return
        val seen = loadPeerSeen(group)
        val pages = loadPages(group)
        val items = ArrayList<GroupProtocol.BulkItem>()
        val me = deviceId()
        val holder = HashMap<String, Boolean>()
        val bloom = w.bloom?.let { GroupProtocol.decodeBloom(it) }
        for (i in 0 until pages.length()) {
            val pg = pages.optJSONObject(i) ?: continue
            val pageId = pg.optString("p")
            if (!MiniProtocol.isValidPageId(pageId)) continue
            val known = w.pages[pageId]
            val knownMax = known ?: 0
            val held = w.held[pageId]
            val gaps = w.gaps[pageId]
            val log = loadLog(group, pageId)
            for (j in 0 until log.length()) {
                val e = log.optJSONObject(j) ?: continue
                val author = e.optString("f")
                if (author.isEmpty() || author == w.peerId) continue
                if (author != me) {
                    if (now - seen.optLong(author, 0L) < STALE_PEER_MS) continue
                    val ok = holder.getOrPut(author) {
                        preferredStaleHolder(group, w.peerId, author, seen, now, me)
                    }
                    if (!ok) continue
                }
                val d = e.optString("d", "{}")
                val id = e.optString("id")
                if (held != null) {
                    if (id in held) continue
                } else if (bloom != null) {
                    if (GroupProtocol.bloomContains(bloom, pageId, id)) continue
                } else {
                    val k = try { JSONObject(d).optInt("k", 0) } catch (_: Exception) { 0 }
                    if (known != null && knownMax > 0 && k <= knownMax && !(gaps != null && inRanges(gaps, k))) continue
                }
                items.add(GroupProtocol.BulkItem(pageId, e.optInt("q"), id, e.optLong("at"), d, author))
            }
        }
        if (items.isEmpty()) return
        lastAskReplyAt[key] = now
        val spread = ASK_REPLY_DELAY_SPREAD_MS.toInt().coerceAtLeast(1)
        val delay = ASK_REPLY_DELAY_MIN_MS + Math.floorMod(newId().hashCode(), spread).toLong()
        val dueAt = now + delay
        for (msg in GroupProtocol.encodeBulkChunks(me, items)) pendingBulk.add(PendingBulk(group, dueAt, msg))
    }

    private fun processPendingBulk(group: String, now: Long) {
        if (pendingBulk.isEmpty()) return
        val it = pendingBulk.iterator()
        while (it.hasNext()) {
            val p = it.next()
            if (p.group != group) continue
            if (p.dueAt <= now) {
                it.remove()
                if (table(group) != null) enqueue(group, p.msg, "bulk")
            }
        }
    }

    private fun pollMessages(group: String) {
        val msgs = loadMsgs(group)
        val done = doneSet(msgs)
        var start: Long? = null
        var pages = 0
        var changed = false
        val rowsToProcess = ArrayList<Pair<String, org.estudely.pathweft.client.GroupMessageRow>>()
        while (pages++ < MAX_PAGES_PER_TICK) {
            val page = link.messages(group, start)
            if (page !is PathweftResult.Ok) {
                linkDown[group] = true
                handleClosed(group, page)
                return
            }
            if (pages == 1) {
                val cameBack = linkDown.remove(group) == true
                val firstTime = askedOnce.add(group)
                if (cameBack || firstTime) {
                    // Keep asking for a while: a group message can be queued by Pathweft and
                    // still expire undelivered after a phone returns, so one ask may never arrive.
                    catchUpUntil[group] = clock() + CATCH_UP_WINDOW_MS
                    requestSync(group)
                }
            }
            val rows = page.value.messages
            for (row in rows) {
                if (row.messageId in done) continue
                rowsToProcess.add(row.author to row)
            }
            // Walk every page, not only until a fully-read one: a late phone can receive
            // caught-up rows that sit on older pages while the newest page is already read.
            val next = page.value.nextStart ?: break
            if (next <= (start ?: 0L)) break
            start = next
            if (rows.isEmpty()) break
        }
        if (rowsToProcess.isEmpty()) return
        // Process oldest first within what we collected (pages were newest first).
        var ownId = msgs.optString("me", "")
        val ownIds = HashSet<String>()
        msgs.optJSONArray("own")?.let { for (i in 0 until it.length()) ownIds.add(it.optString(i)) }
        val now = clock()
        var heard = false
        var maxHeard = msgs.optLong("heard", 0L)
        var newPeer = false
        for ((author0, row) in rowsToProcess.asReversed()) {
            if (row.messageId in done) continue
            done.add(row.messageId)
            if (row.kind != "message" || row.text == null) continue
            if (row.messageId in ownIds && ownId.isEmpty()) {
                ownId = row.author
                msgs.put("me", ownId)
            }
            val rowText = row.text ?: continue
            val wire = GroupProtocol.parse(rowText) ?: continue
            val wirePeer = when (wire) {
                is GroupProtocol.Wire.Hello -> wire.peerId
                is GroupProtocol.Wire.Offer -> wire.peerId
                is GroupProtocol.Wire.Entry -> wire.peerId
                is GroupProtocol.Wire.Ask -> wire.peerId
                is GroupProtocol.Wire.Bulk -> wire.peerId
                else -> ""
            }
            val mine = (ownId.isNotEmpty() && row.author == ownId) || (wirePeer.isNotEmpty() && wirePeer == deviceId())
            if (mine && ownId.isEmpty()) {
                ownId = row.author
                msgs.put("me", ownId)
            }
            if (!mine) {
                heard = true
                maxHeard = maxOf(maxHeard, row.receivedAtMs)
            }
            when (wire) {
                is GroupProtocol.Wire.Hello -> if (!mine) {
                    markPeerSeen(group, wire.peerId, now)
                    val peers = loadPeers(group)
                    if (wire.peerId != deviceId() && !peers.has(wire.peerId)) newPeer = true
                    if (wire.peerId != deviceId() && peers.optString(wire.peerId) != wire.alias) {
                        peers.put(wire.peerId, wire.alias)
                        savePeers(group, peers)
                        changed = true
                    }
                }
                is GroupProtocol.Wire.Offer -> if (!mine) {
                    markPeerSeen(group, wire.peerId, now)
                    onOffer(group, wire, row)
                }
                is GroupProtocol.Wire.Part -> if (!mine) onPart(group, wire, row)
                is GroupProtocol.Wire.Want -> if (!mine) onWant(group, wire, row)
                is GroupProtocol.Wire.Entry -> if (!mine) {
                    markPeerSeen(group, wire.peerId, now)
                    onEntry(group, wire, row, ownId)
                }
                is GroupProtocol.Wire.Ask -> if (!mine) {
                    markPeerSeen(group, wire.peerId, now)
                    onAsk(group, wire)
                }
                is GroupProtocol.Wire.Bulk -> if (!mine) {
                    markPeerSeen(group, wire.peerId, now)
                    for (e in wire.entries) onEntry(group, e, row, ownId)
                }
            }
        }
        saveDone(group, msgs, done)
        if (maxHeard > msgs.optLong("heard", 0L)) {
            msgs.put("heard", maxHeard)
            saveMsgs(group, msgs)
        }
        // A phone that started the table before the others joined (or whose first hello was sent
        // while they were still offline) greets a newly heard peer once more, so everyone sees the
        // starter's name too. The text is identical, so a queued hello is coalesced.
        if (newPeer) enqueueHello(group)
        if (changed) notifyEvent(GroupEvent("peers", group))
    }

    private fun onOffer(group: String, w: GroupProtocol.Wire.Offer, row: org.estudely.pathweft.client.GroupMessageRow) {
        val arr = loadPages(group)
        val existing = findPage(arr, w.pageId)
        if (existing != null && existing.optString("h") != w.hash) {
            // Same id with another hash: keep our available one; otherwise replace with the newest.
            if (existing.optString("h") in availableIds(group)) return
        }
        val page = JSONObject().put("p", w.pageId).put("ti", w.title).put("c", w.color).put("h", w.hash)
            .put("t", w.tid).put("n", w.count).put("st", w.peerId).put("ls", false).put("at", row.receivedAtMs)
        upsertPage(group, page)
        if (w.pageId in availableIds(group)) {
            notifyPage(group, w.pageId)
            return
        }
        val tr = loadTransfer(group, w.pageId) ?: JSONObject().put("chunks", JSONObject())
        if (tr.optString("h", w.hash) != w.hash) {
            tr.put("chunks", JSONObject())
        }
        tr.put("tid", w.tid).put("h", w.hash).put("p", w.pageId).put("ti", w.title).put("c", w.color)
            .put("n", w.count).put("wantAt", clock() + WANT_DELAY_MS)
        saveTransfer(group, w.pageId, tr)
        notifyPage(group, w.pageId)
        notifyEvent(GroupEvent("pages", group, w.pageId))
    }

    private fun onPart(group: String, w: GroupProtocol.Wire.Part, row: org.estudely.pathweft.client.GroupMessageRow) {
        val part = w.part
        // Already have this exact page?
        val arr = loadPages(group)
        val pg = findPage(arr, part.pageId)
        val knownHash = pg?.optString("h")?.takeIf { it.isNotEmpty() } ?: part.hash
        if (knownHash != null && availableIds(group).contains(part.pageId)) return
        val tr = loadTransfer(group, part.pageId) ?: JSONObject().put("chunks", JSONObject())
        val chunksObj = tr.optJSONObject("chunks") ?: JSONObject()
        val chunks = HashMap<Int, String>()
        for (k in chunksObj.keys()) {
            val idx = k.toIntOrNull() ?: continue
            chunks[idx] = chunksObj.optString(k)
        }
        val joiner = MiniProtocol.PartJoiner()
        joiner.restore(
            count = tr.optInt("count", part.count),
            hash = tr.optString("h", "").takeIf { it.isNotEmpty() } ?: part.hash,
            pageId = tr.optString("p", part.pageId),
            title = tr.optString("ti", part.title),
            color = tr.optString("c", part.color),
            chunks = chunks,
        )
        val result = joiner.add(part)
        if (result == MiniProtocol.PartJoiner.Add.BAD) return
        if (result == MiniProtocol.PartJoiner.Add.ADDED) {
            chunks[part.index] = part.chunk
            val newChunks = JSONObject()
            for ((k, v) in chunks) newChunks.put(k.toString(), v)
            tr.put("chunks", newChunks)
            tr.put("count", part.count).put("tid", part.tid).put("p", part.pageId)
            tr.put("ti", part.title).put("c", part.color)
            if (part.index == 0 && part.hash != null) tr.put("h", part.hash)
            val ids = tr.optJSONArray("partMsgIds") ?: JSONArray()
            ids.put(row.messageId)
            tr.put("partMsgIds", ids)
            if (tr.optString("h", "").isEmpty() && part.hash != null) tr.put("h", part.hash)
            saveTransfer(group, part.pageId, tr)
            notifyPage(group, part.pageId)
            notifyEvent(GroupEvent("page", group, part.pageId))
        }
        // Complete? Verify and store.
        if (chunks.size == part.count && part.count > 0) {
            val joiner2 = MiniProtocol.PartJoiner()
            joiner2.restore(part.count, tr.optString("h", "").takeIf { it.isNotEmpty() } ?: part.hash,
                part.pageId, part.title, part.color, chunks)
            try {
                val gz = joiner2.assembleGzip()
                val html = MiniProtocol.gunzip(gz)
                val hash = MiniProtocol.sha256Hex(gz)
                if (tr.optString("h", "").isNotEmpty() && tr.optString("h") != hash) return
                val payload = MiniProtocol.b64UrlEncode(gz)
                store.put(pageDataKey(group, part.pageId), JSONObject().put("h", hash).put("ti", part.title)
                    .put("c", part.color).put("tid", part.tid).put("payload", payload).toString())
                val pages = loadPages(group)
                val old = findPage(pages, part.pageId)
                val starter = old?.optString("st", "") ?: ""
                val localStarter = old?.optBoolean("ls", false) ?: false
                upsertPage(group, JSONObject().put("p", part.pageId).put("ti", part.title).put("c", part.color)
                    .put("h", hash).put("t", part.tid).put("n", part.count).put("st", starter)
                    .put("ls", localStarter).put("at", old?.optLong("at", clock()) ?: clock()))
                // Forget the part rows on this phone: the page itself is stored in the app's files,
                // and any phone that needs parts again can ask and get them from a stored copy.
                val ids = tr.optJSONArray("partMsgIds")
                if (ids != null) {
                    for (i in 0 until ids.length()) {
                        val id = ids.optString(i)
                        if (id.isNotEmpty()) try { link.forget(group, id) } catch (_: Exception) {}
                    }
                }
                store.remove(transferKey(group, part.pageId))
                notifyPage(group, part.pageId)
                notifyEvent(GroupEvent("pages", group, part.pageId))
                hosts[hostKey(group, part.pageId)]?.onPost()
            } catch (_: Exception) {
                // Wrong hash or bad gzip: drop this transfer's chunks so a clean copy can come.
                tr.put("chunks", JSONObject())
                saveTransfer(group, part.pageId, tr)
            }
        }
    }

    private fun onWant(group: String, w: GroupProtocol.Wire.Want, row: org.estudely.pathweft.client.GroupMessageRow) {
        val pages = loadPages(group)
        val pg = findPage(pages, w.pageId) ?: return
        if (pg.optString("h") != w.hash || pg.optString("t") != w.tid) return
        val prepared = prepareForResend(group, pg) ?: return
        val count = prepared.count
        if (count != pg.optInt("n", count)) return
        val wanted: List<Int> = if (w.ranges.isEmpty()) {
            (0 until count).toList()
        } else {
            try { MiniProtocol.parseRanges(w.ranges, count).sorted() } catch (_: Exception) { return }
        }
        for (idx in wanted) {
            if (idx !in prepared.messages.indices) continue
            enqueue(group, prepared.messages[idx], "part", w.pageId)
        }
    }

    /** Rebuilds the deterministic part messages for a page we hold (stored or built-in). */
    private fun prepareForResend(group: String, pg: JSONObject): MiniProtocol.OutgoingPage? {
        val pageId = pg.optString("p")
        val hash = pg.optString("h")
        val title = pg.optString("ti")
        val color = pg.optString("c")
        val tid = pg.optString("t")
        val html: ByteArray = builtinMatch(pageId, hash)?.html
            ?: loadPageData(group, pageId)?.let { d ->
                if (d.optString("h") != hash) return null
                try { MiniProtocol.gunzip(MiniProtocol.b64UrlDecode(d.getString("payload"))) } catch (_: Exception) { null }
            } ?: return null
        val prepared = MiniProtocol.preparePage(pageId, title, color, html, tid)
        if (prepared !is MiniProtocol.PrepareResult.Ok) return null
        if (prepared.page.hash != hash) return null
        return prepared.page
    }

    private fun onEntry(
        group: String, w: GroupProtocol.Wire.Entry, row: org.estudely.pathweft.client.GroupMessageRow, ownId: String,
    ) {
        val log = loadLog(group, w.pageId)
        for (i in 0 until log.length()) {
            val r = log.optJSONObject(i) ?: continue
            if (r.optString("id") == w.id) return
        }
        // Entries can only be for a page the table knows; keep a tiny placeholder page if the
        // offer has not been read yet (the offer normally arrives first).
        val pages = loadPages(group)
        if (findPage(pages, w.pageId) == null) {
            upsertPage(group, JSONObject().put("p", w.pageId).put("ti", "Page").put("c", "#254f43")
                .put("h", "").put("t", "").put("n", 1).put("st", w.peerId).put("ls", false)
                .put("at", row.receivedAtMs).put("placeholder", true))
        }
        val peersMap = loadPeers(group)
        val alias = peersMap.optString(w.peerId, "")
        val r = JSONObject().put("q", w.seq).put("id", w.id).put("f", w.peerId.ifEmpty { row.author })
            .put("fa", alias).put("d", w.dataJson).put("at", w.at)
        if (log.length() >= MAX_LOG_ENTRIES) {
            // Drop the oldest entry from the local view only; Pathweft keeps its own copy.
            val trimmed = JSONArray()
            for (i in 1 until log.length()) trimmed.put(log.get(i))
            trimmed.put(r)
            saveLog(group, w.pageId, trimmed)
        } else {
            log.put(r)
            saveLog(group, w.pageId, log)
        }
        hosts[hostKey(group, w.pageId)]?.onPost()
        notifyPage(group, w.pageId)
    }

    private fun processWants(group: String) {
        val pages = loadPages(group)
        val now = clock()
        for (i in 0 until pages.length()) {
            val pg = pages.optJSONObject(i) ?: continue
            val pageId = pg.optString("p")
            if (pageId in availableIds(group)) continue
            val tr = loadTransfer(group, pageId) ?: continue
            val hash = tr.optString("h", "")
            if (hash.isEmpty()) continue
            val tid = tr.optString("tid", "")
            val count = tr.optInt("n", 0)
            if (!MiniProtocol.isValidTransferId(tid) || count <= 0) continue
            val chunks = tr.optJSONObject("chunks") ?: JSONObject()
            val missing = (0 until count).filter { !chunks.has(it.toString()) }
            if (missing.isEmpty()) continue
            val due = tr.optLong("wantAt", 0L)
            if (now < due) continue
            val tries = tr.optInt("wantTries", 0)
            if (tries >= MAX_WANT_TRIES) continue
            val ranges = MiniProtocol.encodeRanges(missing.toSet())
            val wire = GroupProtocol.encodeWant(tid, pageId, hash, ranges) ?: continue
            enqueue(group, wire, "want", pageId)
            tr.put("wantTries", tries + 1)
            tr.put("wantAt", now + WANT_RETRY_MS * (if (tries < 3) 1 else 2))
            tr.put("chunks", chunks)
            saveTransfer(group, pageId, tr)
        }
    }

    private fun cleanOutbox(group: String) {
        val now = clock()
        val last = lastOutboxClean[group] ?: 0L
        if (now - last < OUTBOX_CLEAN_MS) return
        lastOutboxClean[group] = now
        var start: Long? = null
        var pages = 0
        val done = ArrayList<String>()
        val cancelFirst = ArrayList<String>()
        while (pages++ < 5) {
            val page = link.outbox(group, start)
            if (page !is PathweftResult.Ok) return
            for (rec in page.value.records) {
                val terminal = rec.deliveries.all { it.state in TERMINAL }
                val empty = rec.deliveries.isEmpty()
                val expired = rec.expiresAtMs <= now || now - rec.createdAtMs >= LIFETIME_MS + 3_000L
                if ((terminal || empty) && (now - rec.createdAtMs >= OUTBOX_GRACE_MS || expired)) {
                    done.add(rec.messageId)
                } else if (expired && now - rec.createdAtMs >= OUTBOX_GRACE_MS) {
                    // The node's worker should have expired these rows by now. Free the record
                    // anyway: cancel only stops copies that never left, forget removes it once
                    // the node allows it. The signed message itself stays in Pathweft's store.
                    cancelFirst.add(rec.messageId)
                    done.add(rec.messageId)
                }
            }
            val next = page.value.nextStart ?: break
            if (next <= (start ?: 0L)) break
            start = next
        }
        for (id in cancelFirst) {
            try { link.outboxCancel(group, id) } catch (_: Exception) {}
        }
        for (id in done) {
            try { link.outboxForget(group, id) } catch (_: Exception) {}
        }
    }

    private fun notifyState(group: String) {
        val msgs = loadMsgs(group)
        val state = state(group)
        val json = state.toString()
        if (lastStateJson[group] != json) {
            lastStateJson[group] = json
            listener?.invoke(GroupEvent("state", group))
            hosts.values.forEach { it?.onState(state) }
        }
    }

    /** State for pages: waiting messages and when a peer was last heard. */
    fun state(group: String): JSONObject {
        val msgs = loadMsgs(group)
        val waiting = loadOut(group).length() + pages(group).count { !it.available }
        val heard = msgs.optLong("heard", 0L)
        return JSONObject().put("waiting", waiting)
            .put("lastHeardMs", if (heard > 0) heard else JSONObject.NULL)
            .put("peers", peers(group).size)
    }

    // ---- page host ---------------------------------------------------------------

    fun hostFor(group: String, pageId: String): GroupPageHost? {
        if (table(group) == null) return null
        if (findPage(loadPages(group), pageId) == null) return null
        return GroupPageHost(this, group, pageId)
    }

    private fun storageKey(group: String, pageId: String) = gkey(group, "s:$pageId")

    @Synchronized
    fun storageGet(group: String, pageId: String, key: String): String? {
        if (StorageLimits.validateKey(key) != null) return null
        val obj = loadStorage(group, pageId)
        return obj.optString(key).takeIf { obj.has(key) }
    }

    @Synchronized
    fun storageSet(group: String, pageId: String, key: String, value: String): String? {
        if (MiniProtocol.isValidStorageKey(key)) {
            // fall through
        } else return "bad key"
        val map = loadStorage(group, pageId)
        val existing = HashMap<String, String>()
        for (k in map.keys()) existing[k] = map.optString(k)
        StorageLimits.validate(key, value, existing)?.let { return it }
        map.put(key, value)
        store.put(storageKey(group, pageId), map.toString())
        return null
    }

    private fun loadStorage(group: String, pageId: String): JSONObject {
        val raw = store.get(storageKey(group, pageId)) ?: return JSONObject()
        return try { JSONObject(raw) } catch (_: Exception) { JSONObject() }
    }

    fun contextFor(group: String, pageId: String): JSONObject {
        val table = table(group)
        val meId = deviceId()
        val w = table?.alias ?: "You"
        val peersArr = JSONArray()
        val peersMap = peers(group)
        for ((id, alias) in peersMap) {
            if (id == meId) continue
            peersArr.put(JSONObject().put("id", id).put("alias", alias))
        }
        val pg = findPage(loadPages(group), pageId)
        val starter = pg?.let { it.optBoolean("ls", false) || it.optString("st", "") == meId } ?: false
        return JSONObject()
            .put("scope", "group")
            .put("me", JSONObject().put("id", meId).put("alias", w))
            .put("peers", peersArr)
            .put("starter", starter)
            .put("name", table?.name ?: "Table")
    }

    fun pageStarterAlias(group: String, pageId: String): String {
        val pg = findPage(loadPages(group), pageId) ?: return ""
        if (pg.optBoolean("ls", false)) return table(group)?.alias ?: "You"
        val id = pg.optString("st", "")
        return peers(group)[id]?.takeIf { it.isNotEmpty() } ?: "Guest"
    }
}

/** One open page in a table: the same PageHost contract the contact scope uses. */
class GroupPageHost(
    private val sync: GroupSync,
    private val group: String,
    private val pageId: String,
) : PageHost {
    private var listener: PageHostListener? = null

    override fun pageId(): String = pageId

    override fun title(): String = sync.pageTitle(group, pageId)

    override fun html(): ByteArray? = sync.pageHtml(group, pageId)

    override fun context(): JSONObject = sync.contextFor(group, pageId)

    override fun list(): JSONArray = sync.listEntries(group, pageId)

    override fun post(data: JSONObject): Boolean = sync.postEntry(group, pageId, data) != null

    override fun storageGet(key: String): String? = sync.storageGet(group, pageId, key)

    override fun storageSet(key: String, value: String): String? = sync.storageSet(group, pageId, key, value)

    override fun state(): JSONObject = sync.state(group)

    override fun setListener(listener: PageHostListener?) {
        this.listener = listener
        sync.attachHost(group, pageId, listener)
    }
}
