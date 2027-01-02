package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject
import java.security.MessageDigest
import java.util.Base64
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicReference

/**
 * The page commands of docs/pages-design.md part C. Every call is off the main thread; the bridge speaks
 * owner commands through NodeController.ask and returns the node's JSON unchanged for the model to parse.
 * [FakePageNode] answers the same JSON in memory for JVM tests and the on-screen preview.
 */
internal interface PageNode {
    fun supported(): Boolean
    fun canSend(peerId: String, group: Boolean): ItemCanSend?
    fun listChatPages(peerId: String, group: Boolean, start: Int = 0, limit: Int = 100): List<PageItem>?
    /** One `item_list` batch with the RAW row count (photos and other kinds included), so paging never skips rows. */
    fun pageBatch(peerId: String, group: Boolean, start: Int = 0, limit: Int = 100): ChatItemBatch<PageItem>? {
        val items = listChatPages(peerId, group, start, limit) ?: return null
        return ChatItemBatch(items, items.size)
    }
    fun read(pageKey: String, label: String): PageRead?
    fun publish(
        label: String, title: String, name: String, endMs: Long, html: ByteArray,
        peerId: String? = null, group: Boolean = false, share: Boolean? = null,
    ): PagePublish?
    fun send(pageKey: String, label: String, peerId: String, group: Boolean): Boolean
    fun takeDown(label: String): PagePublish?
    fun delete(pageKey: String, label: String): PageDelete?
    fun block(pageKey: String): Boolean
    fun unblock(pageKey: String): Boolean
    fun blocks(): List<String>?
    fun space(): PageSpace?
    /** Moves with everything a chat's page bubbles show: the pages, their delivery, and whether Internet is usable. */
    fun revision(): String?
    fun reportText(pageKey: String, label: String): PageReport?
    fun deleteAll(): Boolean
    fun lastError(): String?
    fun share(label: String, on: Boolean): PageShare?
    fun shelf(contact: String): PageShelf?
    fun visit(contact: String, label: String? = null): PageVisit?
    /** All rows of page_list, so Settings and the editor see the own pages and their shared mark. */
    fun ownPages(): List<PageListRow>?
}

/** A page node whose whole contract is [answer]'s JSON; typed calls parse it. */
internal abstract class JsonPageNode : PageNode {
    @Volatile protected var lastErrorText: String? = null

    abstract fun answer(command: String, payload: JSONObject): JSONObject

    override fun lastError(): String? = lastErrorText

    protected fun resultOf(command: String, payload: JSONObject): JSONObject? {
        val reply = try { answer(command, payload) } catch (e: Exception) {
            lastErrorText = e.message ?: "page_storage"
            return null
        }
        if (!reply.optBoolean("ok")) {
            lastErrorText = reply.optString("error").takeIf { it.isNotEmpty() } ?: "page_storage"
            return null
        }
        lastErrorText = null
        return reply.optJSONObject("result")
    }

    private fun chatField(peerId: String, group: Boolean) =
        JSONObject().put(if (group) "group" else "contact", peerId)

    override fun supported(): Boolean {
        val r = resultOf("page_revision", JSONObject()) ?: return false
        return r.has("revision")
    }

    override fun canSend(peerId: String, group: Boolean): ItemCanSend? {
        val r = resultOf("item_can_send", chatField(peerId, group).put("kind", "page")) ?: return null
        return PageModel.parseCanSend(r, group)
    }

    private fun allPageRows(): List<PageListRow>? {
        val out = mutableListOf<PageListRow>()
        var start = 0
        for (page in 0 until 4) {
            val r = resultOf("page_list", JSONObject().put("start", start).put("limit", 100)) ?: return null
            val rows = r.optJSONArray("pages") ?: JSONArray()
            for (i in 0 until rows.length()) rows.optJSONObject(i)?.let { out += PageModel.parseListRow(it) }
            val total = r.optInt("total", out.size)
            if (rows.length() == 0 || out.size >= total) break
            start += rows.length()
        }
        return out
    }

    override fun ownPages(): List<PageListRow>? = allPageRows()?.filter { it.own }

    override fun listChatPages(peerId: String, group: Boolean, start: Int, limit: Int): List<PageItem>? =
        pageBatch(peerId, group, start, limit)?.items

    override fun pageBatch(peerId: String, group: Boolean, start: Int, limit: Int): ChatItemBatch<PageItem>? {
        val payload = chatField(peerId, group).put("start", start).put("limit", limit.coerceIn(1, 100))
        val listed = resultOf("item_list", payload) ?: return null
        val total = if (listed.has("total")) listed.optInt("total") else -1
        val metaRows = allPageRows()
        val meta = metaRows?.associateBy { it.pageKey + "\u0000" + it.label }.orEmpty()
        val rows = listed.optJSONArray("items") ?: return ChatItemBatch(emptyList(), 0, total)
        val out = mutableListOf<PageItem>()
        val internetOn = internetUsable()
        for (i in 0 until rows.length()) {
            val row = rows.optJSONObject(i) ?: continue
            if (row.optString("kind") != "page") continue
            val pageKey = row.optString("page_key")
            val label = row.optString("label")
            val m = meta[pageKey + "\u0000" + label]
            val title = m?.title ?: PageHtml.cleanLine(row.optString("title"), 80)
            val gone = row.optBoolean("gone", m?.gone ?: false)
            val rawState = row.optString("state").ifEmpty { "received" }
            val (state, reason) = PageModel.pageRowState(
                row.optBoolean("own"), gone, rawState, PageModel.optNonEmpty(row, "reason"),
            )
            out += PageItem(
                id = row.optString("id"), pageKey = pageKey, label = label,
                version = row.optLong("version", m?.version ?: 0), gone = gone,
                mine = row.optBoolean("own"), authorId = row.optString("author"), peerName = "",
                title = title, name = m?.name ?: row.optString("name"),
                publishMs = m?.publishMs ?: row.optLong("created_ms"), endMs = m?.endMs ?: row.optLong("end_ms"),
                size = row.optInt("size", m?.size ?: 0), own = m?.own ?: row.optBoolean("own"),
                claim = m?.claim ?: "none", claimContact = m?.claimContact, claimName = null,
                conflict = m?.conflict ?: row.optBoolean("conflict"),
                blocked = m?.blocked ?: row.optBoolean("blocked"),
                state = state,
                reason = reason, progress = row.optInt("progress", 0),
                retry = row.optBoolean("retry", false), createdMs = row.optLong("created_ms"),
                sentAtMs = row.optLong("sent_at_ms"), recipientsTotal = row.optInt("recipients_total", 0),
                sentCount = row.optInt("recipients_sent", 0),
                replaced = m != null && !m.gone && m.version > row.optLong("version", m.version),
                present = metaRows == null || m != null,
                store = row.optString("store").takeIf { it in setOf("waiting", "uploading", "stored") },
                internetOn = internetOn, group = group, shared = m?.shared ?: false,
            )
        }
        return ChatItemBatch(out.asReversed(), rows.length(), total)
    }

    override fun read(pageKey: String, label: String): PageRead? {
        val r = resultOf("page_read", JSONObject().put("page_key", pageKey).put("label", label)) ?: return null
        return PageModel.parseRead(r)
    }

    override fun publish(
        label: String, title: String, name: String, endMs: Long, html: ByteArray,
        peerId: String?, group: Boolean, share: Boolean?,
    ): PagePublish? {
        val payload = JSONObject().put("title", title).put("html", Base64.getEncoder().encodeToString(html))
        if (label.isNotEmpty()) payload.put("label", label)
        if (name.isNotEmpty()) payload.put("name", name)
        if (endMs > 0) payload.put("end_ms", endMs)
        if (peerId != null) payload.put(if (group) "group" else "contact", peerId)
        if (share != null) payload.put("share", share)
        val r = resultOf("page_publish", payload) ?: return null
        return PageModel.parsePublish(r)
    }

    override fun send(pageKey: String, label: String, peerId: String, group: Boolean): Boolean {
        val payload = chatField(peerId, group).put("page_key", pageKey).put("label", label)
        return resultOf("page_send", payload) != null
    }

    override fun takeDown(label: String): PagePublish? {
        val payload = JSONObject()
        if (label.isNotEmpty()) payload.put("label", label)
        val r = resultOf("page_take_down", payload) ?: return null
        return PageModel.parsePublish(r)
    }

    override fun delete(pageKey: String, label: String): PageDelete? {
        val r = resultOf("page_delete", JSONObject().put("page_key", pageKey).put("label", label)) ?: return null
        return PageDelete(r.optInt("deleted"), r.optLong("freed"), r.optLong("page_revision"))
    }

    override fun block(pageKey: String): Boolean =
        resultOf("page_block", JSONObject().put("page_key", pageKey)) != null

    override fun unblock(pageKey: String): Boolean =
        resultOf("page_unblock", JSONObject().put("page_key", pageKey)) != null

    override fun blocks(): List<String>? {
        val r = resultOf("page_blocks", JSONObject()) ?: return null
        val arr = r.optJSONArray("blocks") ?: return emptyList()
        return List(arr.length()) { arr.optString(it) }.filter { it.isNotEmpty() }
    }

    override fun space(): PageSpace? = resultOf("page_space", JSONObject())?.let(PageModel::parseSpace)

    override fun revision(): String? {
        val pages = resultOf("page_revision", JSONObject()) ?: return null
        val items = resultOf("item_revision", JSONObject()) ?: return null
        if (!pages.has("revision") || !items.has("revision")) return null
        return "${pages.optLong("revision")}/${items.optLong("revision")}/${internetUsable()}"
    }

    private fun internetUsable() = PhotoModel.netMode(NodeController.internet) == PhotoModel.PhotoNet.ONLINE

    override fun reportText(pageKey: String, label: String): PageReport? {
        val r = resultOf("page_report_text", JSONObject().put("page_key", pageKey).put("label", label)) ?: return null
        return PageReport(r.optString("text"), r.optString("page_key"), r.optString("label"), r.optLong("version"))
    }

    override fun deleteAll(): Boolean {
        val rows = allPageRows() ?: return false
        var ok = true
        for (row in rows) if (delete(row.pageKey, row.label) == null) ok = false
        return ok
    }

    override fun share(label: String, on: Boolean): PageShare? {
        val r = resultOf("page_share", JSONObject().put("label", label).put("on", on)) ?: return null
        return PageModel.parseShare(r)
    }

    override fun shelf(contact: String): PageShelf? {
        val r = resultOf("page_shelf", JSONObject().put("contact", contact)) ?: return null
        return PageModel.parseShelf(r)
    }

    override fun visit(contact: String, label: String?): PageVisit? {
        val payload = JSONObject().put("contact", contact)
        if (label != null) payload.put("label", label)
        val r = resultOf("page_visit", payload) ?: return null
        return PageModel.parseVisit(r)
    }
}

internal object PageNodeBridge : JsonPageNode() {
    override fun answer(command: String, payload: JSONObject): JSONObject {
        if (!NodeController.running) return JSONObject().put("ok", false).put("error", "node is stopped")
        val latch = CountDownLatch(1)
        val replyRef = AtomicReference(JSONObject().put("ok", false).put("error", "item_timeout"))
        try {
            NodeController.ask(command, JSONObject(payload.toString())) { answer ->
                replyRef.set(answer)
                latch.countDown()
            }
        } catch (e: Exception) {
            return JSONObject().put("ok", false).put("error", e.message ?: "page_storage")
        }
        try {
            if (!latch.await(30, TimeUnit.SECONDS)) return JSONObject().put("ok", false).put("error", "item_timeout")
        } catch (_: InterruptedException) {
            Thread.currentThread().interrupt()
            return JSONObject().put("ok", false).put("error", "item_timeout")
        }
        return replyRef.get()
    }
}

internal object PageNodeHolder {
    @Volatile private var current: PageNode = PageNodeBridge
    fun node(): PageNode = current
    fun useForTest(node: PageNode) { current = node }
    fun reset() { current = PageNodeBridge }
}

/**
 * In-memory page node answering the JSON of docs/pages-design.md part C. Used by the JVM tests and the
 * debug preview (never in a release build's normal path).
 */
internal class FakePageNode(
    var pagesEnabled: Boolean = true,
    var nearby: Boolean = true,
    var selfId: String = "me",
    var nowMs: Long = 1_770_000_000_000L,
) : JsonPageNode() {
    /** One page of a contact's published list, for seeding `page_shelf` in tests and the preview. */
    data class FakeShelfPage(
        val label: String, val title: String, val version: Long, val publishMs: Long,
        val endMs: Long = 0, val gone: Boolean = false,
    )

    private data class FakePage(
        val pageKey: String, val label: String, val title: String, val name: String,
        val version: Long, val publishMs: Long, val endMs: Long, val gone: Boolean,
        val html: ByteArray, val own: Boolean, val claim: String, val claimContact: String?,
        val conflict: Boolean, val shared: Boolean = false,
    )
    private data class FakeItem(
        val chatKey: String, val id: String, val pageKey: String, val label: String,
        val version: Long, val gone: Boolean, val own: Boolean, val author: String,
        val createdMs: Long, val state: String, val reason: String?, val progress: Int,
        val sentCount: Int, val recipientsTotal: Int,
    )
    private data class FakeShelfState(
        var pageKey: String? = null,
        var heardMs: Long? = null,
        val pages: MutableList<FakeShelfPage> = mutableListOf(),
        var ask: PageShelfAsk? = null,
    )

    private val pages = LinkedHashMap<String, FakePage>()
    private val items = mutableListOf<FakeItem>()
    private val blocked = linkedSetOf<String>()
    private val shelves = linkedMapOf<String, FakeShelfState>()
    private val blockedContacts = mutableSetOf<String>()
    private val ownPageKey = "a1".repeat(32)
    private var revisionValue = 0L
    private var nextItem = 0
    private var lastOwnVersion = 0L
    private var lastPublishMs = 0L
    /** Chat ids that fail in publish and take-down, for the failed list tests. */
    val failChats: MutableSet<String> = mutableSetOf()
    /** When set, page_shelf and page_visit only accept these contacts; null accepts any non-blank one. */
    var knownContacts: MutableSet<String>? = null
    /** False makes page_visit answer `waiting` instead of `internet` when not nearby. */
    var shelfInternet: Boolean = true

    private fun failedEntry(chat: Pair<String, Boolean>, error: String = "item_queue_full: full"): JSONObject =
        JSONObject().put(if (chat.second) "group" else "contact", chat.first).put("error", error)

    private fun key(pageKey: String, label: String) = pageKey + "\u0000" + label
    private fun deniedItemId(): String = "fake-${++nextItem}"
    private fun chatKey(peerId: String, group: Boolean) = (if (group) "group:" else "contact:") + peerId
    private fun tick(step: Long = 1000L): Long { nowMs += step; return nowMs }

    private fun sha256(bytes: ByteArray): String =
        MessageDigest.getInstance("SHA-256").digest(bytes).joinToString("") { "%02x".format(it) }

    private fun rowOf(page: FakePage): JSONObject {
        val out = JSONObject()
            .put("page_key", page.pageKey).put("label", page.label).put("title", page.title).put("name", page.name)
            .put("version", page.version).put("publish_ms", page.publishMs).put("end_ms", page.endMs)
            .put("gone", page.gone).put("own", page.own).put("size", page.html.size)
            .put("claim", page.claim).put("blocked", page.pageKey in blocked).put("conflict", page.conflict)
        if (page.claim == "contact" && page.claimContact != null) out.put("claim_contact", page.claimContact)
        return out
    }

    private fun addItem(chat: String, page: FakePage, own: Boolean, author: String, state: String,
                        reason: String? = null, progress: Int = 0): FakeItem {
        val row = FakeItem(chat, "fake-${++nextItem}", page.pageKey, page.label, page.version, page.gone,
            own, author, tick(), state, reason, progress, 0, 0)
        items += row
        return row
    }

    private fun parseChat(payload: JSONObject): Pair<String, Boolean>? {
        val hasContact = payload.has("contact") && !payload.isNull("contact")
        val hasGroup = payload.has("group") && !payload.isNull("group")
        if (hasContact == hasGroup) return null
        return if (hasGroup) payload.optString("group") to true else payload.optString("contact") to false
    }

    /** Test/preview helper: set what this phone knows of one contact's published list. */
    fun seedShelf(
        contact: String, pageKey: String? = null, pages: List<FakeShelfPage> = emptyList(),
        heardMs: Long? = null, ask: PageShelfAsk? = null,
    ) {
        shelves[contact] = FakeShelfState(pageKey, heardMs, pages.toMutableList(), ask)
    }

    fun setShelfAsk(contact: String, ask: PageShelfAsk?) {
        shelves.getOrPut(contact) { FakeShelfState() }.ask = ask
    }

    fun setShelfHeard(contact: String, heardMs: Long?) {
        shelves.getOrPut(contact) { FakeShelfState() }.heardMs = heardMs
    }

    fun setShelfPages(contact: String, pages: List<FakeShelfPage>) {
        val state = shelves.getOrPut(contact) { FakeShelfState() }
        state.pages.clear()
        state.pages += pages
    }

    /** Test/preview helper: a contact that is blocked for page_shelf and page_visit. */
    fun blockContact(contact: String, blockedNow: Boolean = true) {
        if (blockedNow) blockedContacts += contact else blockedContacts -= contact
    }

    private fun shelfContactError(contact: String): String? {
        if (contact.isBlank() || contact in blockedContacts) return "page_bad_chat: contact"
        val known = knownContacts
        if (known != null && contact !in known) return "page_bad_chat: contact"
        return null
    }

    private fun visitSent(): String = if (nearby) "nearby" else if (shelfInternet) "internet" else "waiting"

    /** Test/preview helper: add a page received from someone else and its bubble row. */
    fun seedReceived(
        peerId: String, group: Boolean, pageKey: String, label: String, title: String, name: String,
        html: ByteArray, authorId: String, claim: String = "none", claimContact: String? = null,
        gone: Boolean = false, state: String = "received",
        reason: String? = null, publishMs: Long = 1_769_000_000_000L, endMs: Long = 0, version: Long = 1,
        own: Boolean = false, conflict: Boolean = false, progress: Int = 0,
    ): PageItem {
        val page = FakePage(pageKey, label, title, name, version, publishMs, endMs, gone,
            if (gone) ByteArray(0) else html.copyOf(), own, claim, claimContact, conflict)
        pages[key(pageKey, label)] = page
        val chat = chatKey(peerId, group)
        val item = addItem(chat, page, false, authorId, state, reason, progress)
        revisionValue++
        return PageItem(
            id = item.id, pageKey = pageKey, label = label, version = version, gone = gone, mine = false,
            authorId = authorId, title = title, name = name, publishMs = publishMs, endMs = endMs,
            size = page.html.size, own = own, claim = claim, claimContact = claimContact,
            conflict = conflict, state = state, reason = reason, progress = progress,
            createdMs = item.createdMs, sentAtMs = item.createdMs,
        )
    }

    /** Test/preview helper: the arguments of the last publish, for assertions. */
    var lastPublishPayload: JSONObject? = null

    override fun answer(command: String, payload: JSONObject): JSONObject {
        lastErrorText = null
        fun ok(result: JSONObject) = JSONObject().put("ok", true).put("result", result)
        fun fail(error: String) = JSONObject().put("ok", false).put("error", error)
        when (command) {
            "page_revision", "item_revision" -> return ok(JSONObject().put("revision", revisionValue))
            "page_space" -> {
                val used = pages.values.sumOf { it.html.size.toLong() }
                return ok(JSONObject().put("used", used).put("limit", PageModel.SPACE_LIMIT)
                    .put("count", pages.size).put("count_limit", PageModel.COUNT_LIMIT)
                    .put("html_limit", PageModel.HTML_LIMIT).put("blocks", blocked.size)
                    .put("blocks_limit", PageModel.BLOCK_LIMIT))
            }
            "item_can_send" -> {
                val group = payload.has("group") && !payload.isNull("group")
                val result = JSONObject()
                if (pagesEnabled) {
                    result.put("kinds", JSONArray().put("photo").put("page")).put("node_ok", true)
                } else result.put("kinds", JSONArray())
                if (!group) result.put("nearby", nearby)
                else result.put("members_nearby", if (nearby) 1 else 0)
                return ok(result)
            }
            "page_list" -> {
                val all = pages.values.sortedWith(compareByDescending<FakePage> { it.publishMs }
                    .thenByDescending { it.version }.thenBy { it.pageKey }.thenBy { it.label })
                val start = payload.optInt("start", 0).coerceAtLeast(0)
                val limit = payload.optInt("limit", 50).coerceIn(1, 100)
                val rows = JSONArray()
                for (page in all.drop(start).take(limit)) {
                    val row = rowOf(page)
                    if (page.own) row.put("shared", page.shared)
                    rows.put(row)
                }
                return ok(JSONObject().put("pages", rows).put("total", all.size).put("revision", revisionValue))
            }
            "page_read" -> {
                val pageKey = payload.optString("page_key")
                val label = payload.optString("label")
                val page = pages[key(pageKey, label)]
                val blockedNow = pageKey in blocked
                if (page == null || blockedNow) {
                    return ok(JSONObject().put("page_key", pageKey).put("label", label)
                        .put("present", false).put("blocked", blockedNow).put("page_revision", revisionValue))
                }
                val out = rowOf(page).put("page_key", pageKey).put("label", label).put("present", true)
                    .put("html_sha256", sha256(ByteArray(0)).let { if (page.gone) "0".repeat(64) else sha256(page.html) })
                    .put("header", Base64.getEncoder().encodeToString("fake-header".toByteArray()))
                    .put("page_revision", revisionValue)
                if (page.gone) out.remove("html")
                else out.put("html", Base64.getEncoder().encodeToString(page.html))
                if (page.claim == "contact" && page.claimContact != null) {
                    out.put("claim_contact", page.claimContact)
                }
                return ok(out)
            }
            "page_publish" -> {
                lastPublishPayload = JSONObject(payload.toString())
                val htmlB64 = payload.optString("html")
                val html = try { Base64.getDecoder().decode(htmlB64) } catch (_: Exception) {
                    return fail("page_bad_request: bad html")
                }
                if (html.isEmpty() || html.size > PageModel.HTML_LIMIT) return fail("page_too_large: too large")
                val title = payload.optString("title")
                val name = payload.optString("name", "")
                val label = payload.optString("label", "")
                if (!PageModel.titleAllowed(title)) return fail("page_bad_title: bad title")
                if (!PageModel.nameAllowed(name)) return fail("page_bad_name: bad name")
                if (!PageModel.labelAllowed(label)) return fail("page_bad_label: bad label")
                if (payload.has("contact") && payload.has("group") && !payload.isNull("contact") && !payload.isNull("group"))
                    return fail("page_bad_chat: both")
                val publishMs = maxOf(tick(), lastPublishMs + 1)
                val version = maxOf(lastOwnVersion + 1, publishMs)
                val endMs = payload.optLong("end_ms", 0)
                if (endMs != 0L && endMs <= publishMs) return fail("page_bad_header: end time")
                if (ownPageKey in blocked) return fail("page_blocked: blocked")
                val existing = pages.values.firstOrNull { it.own && it.pageKey == ownPageKey && it.label == label }
                val shareArg = if (payload.has("share") && !payload.isNull("share")) payload.optBoolean("share") else null
                val nextShared = shareArg ?: existing?.shared ?: false
                if (nextShared && existing?.shared != true || (nextShared && existing?.gone == true)) {
                    val others = pages.values.count {
                        it.own && it.shared && !it.gone && !(it.pageKey == ownPageKey && it.label == label)
                    }
                    if (others >= MAX_SHARED) return fail("page_shelf_full: eight pages")
                }
                val page = FakePage(ownPageKey, label, PageHtml.cleanLine(title, 80), PageHtml.cleanLine(name, 64),
                    version, publishMs, endMs, false, html, true, existing?.claim ?: "none",
                    existing?.claimContact, false, nextShared)
                pages[key(ownPageKey, label)] = page
                lastOwnVersion = version
                lastPublishMs = publishMs
                val chat = parseChat(payload)
                val sent = JSONArray()
                val failed = JSONArray()
                if (payload.has("contact") && payload.has("group") && !payload.isNull("contact") && !payload.isNull("group"))
                    return fail("page_bad_chat: both")
                if (chat != null) {
                    if (chat.first in failChats) {
                        failed.put(failedEntry(chat))
                    } else {
                        val item = addItem(chatKey(chat.first, chat.second), page, true, selfId, "sent")
                        sent.put(JSONObject().put(if (chat.second) "group" else "contact", chat.first)
                            .put("id", item.id).put("revision", revisionValue + 1))
                    }
                } else if (!payload.has("contact") && !payload.has("group")) {
                    val chats = items.filter { it.own && it.pageKey == ownPageKey && it.label == label }
                        .map { it.chatKey }.distinct().toList()
                    for (storage in chats) {
                        val g = storage.startsWith("group:")
                        val chatPair = storage.substringAfter(':') to g
                        if (chatPair.first in failChats) {
                            failed.put(failedEntry(chatPair))
                        } else {
                            val item = addItem(storage, page, true, selfId, "sent")
                            sent.put(JSONObject().put(if (g) "group" else "contact", chatPair.first)
                                .put("id", item.id).put("revision", revisionValue + 1))
                        }
                    }
                }
                revisionValue++
                return ok(JSONObject().put("page_key", ownPageKey).put("label", label).put("version", version)
                    .put("publish_ms", publishMs).put("size", html.size).put("html_sha256", sha256(html))
                    .put("header", Base64.getEncoder().encodeToString("fake-header".toByteArray()))
                    .put("sent", sent).put("failed", failed).put("page_revision", revisionValue)
                    .put("shared", nextShared))
            }
            "page_share" -> {
                val label = payload.optString("label", "")
                if (!PageModel.labelAllowed(label)) return fail("page_bad_label: bad label")
                if (!payload.has("on") || payload.isNull("on")) return fail("page_bad_request: on")
                val on = payload.optBoolean("on")
                val existing = pages[key(ownPageKey, label)] ?: return fail("page_not_found: no page")
                if (!existing.own) return fail("page_not_own: not own")
                if (existing.gone) return fail("page_gone: gone")
                if (on && !existing.shared) {
                    val others = pages.values.count {
                        it.own && it.shared && !it.gone && !(it.pageKey == ownPageKey && it.label == label)
                    }
                    if (others >= MAX_SHARED) return fail("page_shelf_full: eight pages")
                }
                if (existing.shared != on) {
                    pages[key(ownPageKey, label)] = existing.copy(shared = on)
                    revisionValue++
                }
                return ok(JSONObject().put("shared", on).put("page_revision", revisionValue))
            }
            "page_shelf" -> {
                val contact = payload.optString("contact")
                shelfContactError(contact)?.let { return fail(it) }
                val state = shelves[contact]
                val out = JSONObject().put("contact", contact)
                val pageKey = state?.pageKey
                if (!pageKey.isNullOrEmpty()) out.put("page_key", pageKey)
                state?.heardMs?.let { out.put("heard_ms", it) }
                val arr = JSONArray()
                for (p in state?.pages.orEmpty()) {
                    val stored = if (!pageKey.isNullOrEmpty()) pages[key(pageKey, p.label)] else null
                    arr.put(JSONObject().put("label", p.label).put("title", p.title).put("version", p.version)
                        .put("publish_ms", p.publishMs).put("end_ms", p.endMs).put("gone", p.gone)
                        .put("have", stored?.version ?: 0L))
                }
                out.put("pages", arr)
                state?.ask?.let { ask ->
                    val a = JSONObject().put("asked_ms", ask.askedMs).put("sent", ask.sent)
                    if (ask.label != null) a.put("label", ask.label)
                    ask.percent?.let { a.put("percent", it) }
                    ask.problem?.let { a.put("problem", it) }
                    out.put("ask", a)
                }
                out.put("page_revision", revisionValue)
                return ok(out)
            }
            "page_visit" -> {
                val contact = payload.optString("contact")
                shelfContactError(contact)?.let { return fail(it) }
                val hasLabel = payload.has("label") && !payload.isNull("label")
                val label = if (hasLabel) payload.optString("label") else null
                if (label != null && !PageModel.labelAllowed(label)) return fail("page_bad_label: bad label")
                val state = shelves.getOrPut(contact) { FakeShelfState() }
                val now = tick()
                if (label == null) {
                    val sent = state.ask?.sent ?: visitSent()
                    if (state.ask == null) state.ask = PageShelfAsk(null, now, sent)
                    return ok(JSONObject().put("sent", sent).put("page_revision", revisionValue))
                }
                val current = state.ask
                if (current != null && current.problem == null && current.label == label &&
                    now - current.askedMs < 60_000) {
                    return ok(JSONObject().put("sent", "fresh").put("page_revision", revisionValue))
                }
                val live = state.pages.any { it.label == label && !it.gone }
                if (!live) {
                    state.ask = PageShelfAsk(label, now, "waiting", problem = "not_published")
                    return ok(JSONObject().put("sent", "waiting").put("page_revision", revisionValue))
                }
                val sent = visitSent()
                state.ask = PageShelfAsk(label, now, sent)
                return ok(JSONObject().put("sent", sent).put("page_revision", revisionValue))
            }
            "page_take_down" -> {
                val label = payload.optString("label", "")
                if (!PageModel.labelAllowed(label)) return fail("page_bad_label: bad label")
                val existing = pages.values.firstOrNull { it.own && it.pageKey == ownPageKey && it.label == label }
                    ?: return fail("page_not_found: no page")
                val alreadyGone = existing.gone
                val publishMs = if (alreadyGone) existing.publishMs else maxOf(tick(), lastPublishMs + 1)
                val version = if (alreadyGone) existing.version else maxOf(lastOwnVersion + 1, publishMs)
                if (!alreadyGone) {
                    val gone = existing.copy(version = version, publishMs = publishMs, gone = true, html = ByteArray(0))
                    pages[key(ownPageKey, label)] = gone
                    lastOwnVersion = version
                    lastPublishMs = publishMs
                    revisionValue++
                }
                val chats = items.filter { it.own && it.pageKey == ownPageKey && it.label == label }
                    .map { it.chatKey }.distinct().toList()
                val sent = JSONArray()
                val failed = JSONArray()
                for (storage in chats) {
                    val g = storage.startsWith("group:")
                    val chatPair = storage.substringAfter(':') to g
                    if (chatPair.first in failChats) {
                        failed.put(failedEntry(chatPair))
                        continue
                    }
                    for (item in items.filter { it.own && it.chatKey == storage && it.pageKey == ownPageKey && it.label == label }) {
                        items[items.indexOf(item)] = item.copy(version = version, gone = true, state = "sent")
                    }
                    sent.put(JSONObject().put(if (g) "group" else "contact", chatPair.first)
                        .put("id", deniedItemId()) .put("revision", revisionValue))
                }
                return ok(JSONObject().put("page_key", ownPageKey).put("label", label).put("version", version)
                    .put("publish_ms", publishMs).put("size", 0).put("html_sha256", "0".repeat(64))
                    .put("header", Base64.getEncoder().encodeToString("fake-gone-header".toByteArray()))
                    .put("sent", sent).put("failed", failed).put("page_revision", revisionValue))
            }
            "page_send" -> {
                val pageKey = payload.optString("page_key")
                val label = payload.optString("label")
                if (!PageModel.labelAllowed(label)) return fail("page_bad_label: bad label")
                val chat = parseChat(payload) ?: return fail("page_bad_chat: chat")
                if (pageKey in blocked) return fail("page_blocked: blocked")
                val page = pages[key(pageKey, label)] ?: return fail("page_not_found: no page")
                if (page.gone) return fail("page_gone: gone")
                val item = addItem(chatKey(chat.first, chat.second), page, true, selfId, "sent")
                revisionValue++
                return ok(JSONObject().put("id", item.id).put("revision", revisionValue))
            }
            "page_delete" -> {
                val pageKey = payload.optString("page_key")
                val label = payload.optString("label")
                val removed = pages.remove(key(pageKey, label))
                    ?: return fail("page_not_found: no page")
                // Like the engine, the item rows stay (dropped, state kept): the app hides them.
                revisionValue++
                return ok(JSONObject().put("deleted", 1).put("freed", removed.html.size.toLong())
                    .put("page_revision", revisionValue))
            }
            "page_block" -> {
                val pageKey = payload.optString("page_key")
                val added = blocked.add(pageKey)
                val removed = pages.keys.filter { it.substringBefore('\u0000') == pageKey }
                pages.keys.removeAll(removed.toSet())
                // Like the engine, the item rows stay (dropped, state kept): the app hides them.
                if (added || removed.isNotEmpty()) revisionValue++
                return ok(JSONObject().put("blocked", true).put("page_revision", revisionValue))
            }
            "page_unblock" -> {
                val pageKey = payload.optString("page_key")
                val removed = blocked.remove(pageKey)
                if (removed) revisionValue++
                return ok(JSONObject().put("blocked", false).put("page_revision", revisionValue))
            }
            "page_blocks" -> {
                val keys = blocked.sorted()
                val arr = JSONArray()
                for (key in keys) arr.put(key)
                return ok(JSONObject().put("blocks", arr).put("total", keys.size))
            }
            "page_report_text" -> {
                val pageKey = payload.optString("page_key")
                val label = payload.optString("label")
                val page = pages[key(pageKey, label)] ?: return fail("page_not_found: no page")
                val hash = if (page.gone) "none (taken down)" else sha256(page.html)
                val text = "Title: ${page.title}\nClaimed name: ${page.name.ifEmpty { "(none)" }}\n" +
                    "Page key: ${page.pageKey}\nLabel: ${page.label.ifEmpty { "(home)" }}\n" +
                    "Version: ${page.version}\nPublished: ${page.publishMs} ms\n" +
                    "HTML SHA-256: $hash\nClaim: ${page.claim}"
                return ok(JSONObject().put("text", text).put("page_key", pageKey).put("label", label)
                    .put("version", page.version))
            }
            "item_list" -> {
                val chat = parseChat(payload) ?: return fail("page_bad_chat: chat")
                val storage = chatKey(chat.first, chat.second)
                val mine = items.filter { it.chatKey == storage }
                    .sortedWith(compareByDescending<FakeItem> { it.createdMs }.thenByDescending { it.id })
                val start = payload.optInt("start", 0).coerceAtLeast(0)
                val limit = payload.optInt("limit", 50).coerceIn(1, 100)
                val rows = JSONArray()
                for (it in mine.drop(start).take(limit)) {
                    val page = pages[key(it.pageKey, it.label)]
                    val row = JSONObject().put("id", it.id).put("kind", "page").put("own", it.own)
                        .put("author", it.author).put("created_ms", it.createdMs).put("sent_at_ms", it.createdMs)
                        .put("state", it.state).put("progress", it.progress).put("retry", false)
                        .put("page_key", it.pageKey).put("label", it.label).put("version", it.version)
                        .put("gone", it.gone).put("thumbnail_ready", true)
                        .put("size", page?.html?.size ?: 0)
                    if (it.own && storage.startsWith("group:")) {
                        row.put("recipients_total", it.recipientsTotal).put("recipients_sent", it.sentCount)
                    }
                    if (it.reason != null) row.put("reason", it.reason)
                    rows.put(row)
                }
                return ok(JSONObject().put("items", rows).put("total", mine.size).put("revision", revisionValue))
            }
            else -> return fail("page_bad_request: unknown command")
        }
    }

    private companion object {
        const val MAX_SHARED = 8
    }
}
