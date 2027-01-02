package org.estudely.pathweft.mini

import android.app.Application
import android.content.Intent
import android.os.Build
import android.util.Log
import org.estudely.pathweft.client.AccessStatus
import org.estudely.pathweft.client.PathweftClient
import org.estudely.pathweft.client.PathweftClientOptions
import org.estudely.pathweft.client.PathweftError
import org.estudely.pathweft.client.PathweftResult
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.util.concurrent.LinkedBlockingQueue

fun interface EngineObserver {
    fun onChanged()
}

sealed class AccessState {
    data class Approved(val contacts: List<String>) : AccessState()
    data class NotApproved(val pending: Boolean) : AccessState()
    data class Unavailable(val message: String) : AccessState()
}

data class PageRecord(
    val id: String,
    val title: String,
    val color: String,
    val builtin: Boolean,
    val source: String,
    val receivedFrom: String = "",
    val text: String = "",
    val updatedAt: Long = 0L,
    val passedOn: Boolean = false,
    val gzipPayload: String = "",
) {
    val editable: Boolean get() = !builtin
}

data class Share(val pageId: String, val contact: String, val localStarter: Boolean, val updatedAt: Long)

data class ContactName(val contact: String, val label: String)

data class Transfer(
    val id: String,
    val direction: String,
    val contact: String,
    val pageId: String,
    val title: String,
    val color: String,
    val hash: String,
    val count: Int,
    val chunkSize: Int,
    val payloadB64: String,
    val localStarter: Boolean,
    val status: String,
    val reason: String = "",
    val acked: Set<Int> = emptySet(),
    val received: Set<Int> = emptySet(),
    val ackDirty: Boolean = false,
    val createdAt: Long = 0L,
    val updatedAt: Long = 0L,
) {
    val done: Boolean get() = status == "complete"
}

data class SaveResult(val pageId: String? = null, val error: String? = null)

private data class IncomingParts(
    val count: Int,
    val hash: String?,
    val pageId: String,
    val title: String,
    val color: String,
    val chunks: Map<Int, String>,
)

private data class PendingMsg(val contact: String, val message: String)

private data class NameAskEntry(val sent: Int, val nextAt: Long)

private fun loadAssetPages(app: Application): Map<String, ByteArray> {
    val out = LinkedHashMap<String, ByteArray>()
    val names = try {
        app.assets.list("pages")?.toList() ?: emptyList()
    } catch (_: Exception) {
        emptyList()
    }
    for (name in names.filter { it.endsWith(".html") }.sorted()) {
        val id = name.removeSuffix(".html")
        if (!MiniProtocol.isValidPageId(id)) continue
        val bytes = try {
            app.assets.open("pages/$name").use { it.readBytes() }
        } catch (_: Exception) {
            continue
        }
        out[id] = bytes
    }
    return out
}

/**
 * The contact-scope engine: keeps the local page library, sends and receives pages and shared
 * entries over Pathweft (through [PathweftClient] on one background thread), persists everything
 * for resume, and gives the viewer a [PageHost].
 */
class MiniEngine internal constructor(
    private val store: Store,
    private val pagesDir: File,
    private val client: PathweftClient,
    private val text: (Int, Array<out Any?>) -> String,
    private val builtinPages: Map<String, ByteArray>,
    private val clock: () -> Long = { System.currentTimeMillis() },
    private val defaultMyName: () -> String = { "This phone" },
) {
    constructor(app: Application) : this(
        store = AndroidStore(File(app.filesDir, "store")),
        pagesDir = File(app.filesDir, "pages"),
        // Debug builds may talk to debug Pathweft; the library always prefers the release
        // package signed with the pinned release certificate when it is installed.
        client = PathweftClient.create(app, PathweftClientOptions(allowDebugBuild = BuildConfig.DEBUG)),
        text = { id, args -> if (args.isEmpty()) app.getString(id) else app.getString(id, *args) },
        builtinPages = loadAssetPages(app),
        clock = { System.currentTimeMillis() },
        defaultMyName = { Build.MODEL },
    )

    private val bridge = MiniBridge(store)
    private fun tr(id: Int, vararg args: Any?): String = text(id, args)
    private val lock = Any()

    private val pages = LinkedHashMap<String, PageRecord>()
    private val transfers = LinkedHashMap<String, Transfer>()
    private val shares = LinkedHashMap<String, Share>()
    private val lastHeard = HashMap<String, Long>()
    private val pageListeners = LinkedHashMap<String, PageHostListener>()
    private val pageStateSent = HashMap<String, String>()
    private val entryAttempts = HashMap<String, Long>()
    private val partAttempts = HashMap<String, Long>()
    private val pendingEntryAcks = LinkedHashMap<String, PendingMsg>()
    private val nameAskPending = LinkedHashMap<String, NameAskEntry>()
    private val lastAnswerAt = HashMap<String, Long>()
    private val tasks = LinkedBlockingQueue<() -> Unit>()

    @Volatile private var running = false
    private var thread: Thread? = null
    @Volatile var observer: EngineObserver? = null
    @Volatile private var accessState: AccessState = AccessState.Unavailable("Checking Pathweft…")
    @Volatile private var systemNote: String? = null
    @Volatile private var revokedReason: String? = null
    private var wasApproved = false
    private var lastAccessPoll = 0L
    private var lastOutboxSync = 0L
    private var outboxActive = 0

    val access: AccessState get() = accessState
    val notice: String? get() = revokedReason ?: systemNote
    fun accessLostReason(): String? = revokedReason
    val isRevoked: Boolean get() = revokedReason != null

    init {
        loadPages()
        loadShares()
        loadTransfers()
        refreshBuiltins()
    }

    fun start() {
        if (running) return
        running = true
        thread = Thread({ loop() }, "mini-engine").also { it.start() }
    }

    fun stop() {
        running = false
        thread?.interrupt()
    }

    private fun loop() {
        while (running) {
            try {
                while (true) {
                    val task = tasks.poll() ?: break
                    task()
                }
            } catch (t: Throwable) {
                Log.w(TAG, "task failed", t)
            }
            try {
                tick()
            } catch (t: Throwable) {
                Log.w(TAG, "tick failed", t)
            }
            val fast = hasActiveWork()
            try {
                Thread.sleep(if (fast) FAST_TICK_MS else SLOW_TICK_MS)
            } catch (_: InterruptedException) {
                if (!running) break
            }
        }
    }

    private fun hasActiveWork(): Boolean =
        synchronized(lock) {
            transfers.values.any { it.status == "active" } ||
                pageListeners.isNotEmpty() ||
                pendingEntryAcks.isNotEmpty() ||
                nameAskPending.isNotEmpty()
        } || bridge.allOwnUnacked().isNotEmpty() || accessState is AccessState.NotApproved

    fun observe(observer: EngineObserver?) {
        this.observer = observer
    }

    private fun notifyChanged() {
        try {
            observer?.onChanged()
        } catch (_: Exception) {
        }
    }

    private fun clearTransientNote() {
        if (systemNote != null) {
            systemNote = null
            notifyChanged()
        }
    }

    private fun setTransientNote() {
        val text = tr(R.string.mini_pathweft_off)
        if (systemNote != text) {
            systemNote = text
            notifyChanged()
        }
    }

    private fun onRevoked() {
        if (revokedReason == null) {
            val reason = tr(R.string.mini_access_lost)
            revokedReason = reason
            notifyPageClosed(reason)
            notifyChanged()
        }
    }

    // ---- Public library / settings API (safe from the UI thread) --------------------

    fun approvedContacts(): List<String> = (accessState as? AccessState.Approved)?.contacts ?: emptyList()

    fun myAlias(): String {
        store.get("settings:my_alias")?.takeIf { it.isNotBlank() }?.let { return it }
        return MiniProtocol.cleanName(defaultMyName()) ?: "This phone"
    }

    fun setMyAlias(raw: String) {
        val cleaned = cleanAlias(raw)
        if (cleaned == null) store.remove("settings:my_alias") else store.put("settings:my_alias", cleaned)
        notifyChanged()
    }

    fun alias(contact: String): String? =
        store.get("alias:$contact")?.takeIf { it.isNotBlank() }

    fun setAlias(contact: String, raw: String) {
        val cleaned = cleanAlias(raw)
        if (cleaned == null) store.remove("alias:$contact") else store.put("alias:$contact", cleaned)
        notifyChanged()
    }

    fun receivedName(contact: String): String? =
        store.get("recvname:$contact")?.let { MiniProtocol.cleanName(it) }

    /** The typed alias wins; otherwise the last received name, otherwise null. */
    fun contactName(contact: String): String? = alias(contact) ?: receivedName(contact)

    fun hasName(contact: String): Boolean = contactName(contact) != null

    fun contactLabels(contacts: List<String>): LinkedHashMap<String, String> {
        val out = LinkedHashMap<String, String>()
        val counts = HashMap<String, Int>()
        for (contact in contacts) {
            val base = contactName(contact)
            out[contact] = if (base == null) {
                tr(R.string.mini_contact_id_hint, shortContact(contact))
            } else {
                val n = (counts[base] ?: 0) + 1
                counts[base] = n
                if (n == 1) base else "$base $n"
            }
        }
        return out
    }

    fun namedContacts(contacts: List<String> = approvedContacts()): List<ContactName> {
        val approved = approvedContacts()
        val labels = if (contacts.all { it in approved }) contactLabels(approved) else contactLabels(contacts)
        return contacts.filter { contactName(it) != null }
            .map { ContactName(it, labels[it] ?: displayName(it)) }
            .sortedWith(compareBy<ContactName> { it.label.lowercase() }.thenBy { it.contact })
    }

    fun unnamedContacts(contacts: List<String> = approvedContacts()): List<String> =
        contacts.filter { contactName(it) == null }

    fun displayName(contact: String): String {
        val approved = approvedContacts()
        val list = if (contact in approved) approved else approved + contact
        return contactLabels(list)[contact] ?: tr(R.string.mini_contact_id_hint, shortContact(contact))
    }

    /** Ask every approved contact for their Mini name. Nothing is sent before this tap. */
    fun findPeopleNearby() {
        if (revokedReason != null || accessState !is AccessState.Approved) return
        val contacts = approvedContacts()
        if (contacts.isEmpty()) return
        val now = clock()
        synchronized(lock) {
            nameAskPending.clear()
            for (contact in contacts) nameAskPending[contact] = NameAskEntry(0, now)
        }
        notifyChanged()
    }

    fun findingNames(): Boolean = synchronized(lock) { nameAskPending.isNotEmpty() }

    fun isReady(contacts: List<String> = approvedContacts()): Boolean =
        contacts.isNotEmpty() && namedContacts(contacts).isNotEmpty()

    private fun shortContact(contact: String): String =
        if (contact.length > 8) contact.take(8) + "…" else contact

    private fun cleanAlias(raw: String): String? {
        val cleaned = raw.replace(Regex("[\\u0000-\\u001f\\u007f]+"), " ").trim()
        if (cleaned.isEmpty()) return null
        val points = cleaned.codePointCount(0, cleaned.length)
        return if (points <= 32) cleaned else cleaned.substring(0, cleaned.offsetByCodePoints(0, 32)).trimEnd()
    }

    fun pagesList(): List<PageRecord> = synchronized(lock) {
        // Contact scope offers the four one-person pages; the three table pages (draw, quiz, bill)
        // belong to the Table (group scope).
        val builtins = pages.values.filter { it.builtin && it.id in CONTACT_BUILTINS }
        val others = pages.values.filter { !it.builtin }.sortedByDescending { it.updatedAt }
        builtins + others
    }

    fun pageRecord(pageId: String): PageRecord? = synchronized(lock) { pages[pageId] }

    fun shareFor(pageId: String, contact: String): Share? = synchronized(lock) { shares[shareKey(pageId, contact)] }

    fun sharesFor(pageId: String): List<Share> = synchronized(lock) {
        shares.values.filter { it.pageId == pageId }.sortedBy { it.updatedAt }
    }

    /** Parts sent so far (queued at least once) plus confirmed ones: the sender's progress number. */
    fun sentCount(t: Transfer): Int = synchronized(lock) {
        val attempted = partAttempts.keys
            .filter { it.startsWith("${t.id}#") }
            .mapNotNull { it.substringAfter('#').toIntOrNull() }
            .filter { it in 0 until t.count }
            .toSet()
        (t.acked + attempted).size
    }

    fun transfersList(): List<Transfer> = synchronized(lock) {
        transfers.values.sortedWith(
            compareByDescending<Transfer> { it.status == "active" }
                .thenByDescending { it.updatedAt }
                .thenByDescending { it.createdAt },
        )
    }

    fun pageHtml(pageId: String): ByteArray? {
        val file = pageFile(pageId)
        if (file.isFile) {
            return try {
                file.readBytes()
            } catch (_: Exception) {
                null
            }
        }
        return builtinPages[pageId]
    }

    fun openPathweftIntent(): Intent? = client.openPathweftIntent()

    fun requestAccess() {
        tasks.put {
            when (val r = client.requestAccess()) {
                is PathweftResult.Err -> handleAccessError(r.error)
                is PathweftResult.Ok -> handleAccessInfo(r.value)
            }
            lastAccessPoll = 0L
            notifyChanged()
        }
    }

    fun refreshAccess() {
        tasks.put {
            pollAccessNow()
            notifyChanged()
        }
    }

    fun htmlTooLargeMessage(bytes: ByteArray): String? {
        if (bytes.isEmpty()) return tr(R.string.mini_page_empty)
        if (bytes.size > MiniProtocol.MAX_UNCOMPRESSED_BYTES) return tr(R.string.mini_page_raw_too_big)
        val gz = MiniProtocol.gzip(bytes).size
        if (gz > MiniProtocol.MAX_GZIP_BYTES) return tr(R.string.mini_page_too_big, ceilKb(gz))
        return null
    }

    private fun ceilKb(bytes: Int): Int = (bytes + 1023) / 1024

    fun savePage(existingId: String?, titleRaw: String, textRaw: String, colorRaw: String, htmlBytes: ByteArray?): SaveResult {
        val title = MiniProtocol.cleanTitle(titleRaw)
            ?: htmlBytes?.let { PageHtml.title(it) }?.let { MiniProtocol.cleanTitle(it) }
            ?: return SaveResult(error = "Add a title.")
        val colorTrim = colorRaw.trim()
        val color = if (colorTrim.isEmpty()) "#1f5f4a" else MiniProtocol.cleanColor(colorTrim)
            ?: return SaveResult(error = tr(R.string.mini_colour_bad))
        val existing = existingId?.let { synchronized(lock) { pages[it] } }
        if (existingId != null) {
            if (existing == null) return SaveResult(error = tr(R.string.mini_page_missing))
            if (existing.builtin) return SaveResult(error = "Built-in pages cannot be edited.")
        }
        val pageId = existingId ?: newPageId()
        val text: String
        val source: String
        val bytes: ByteArray
        if (htmlBytes != null) {
            htmlTooLargeMessage(htmlBytes)?.let { return SaveResult(error = it) }
            bytes = htmlBytes
            text = ""
            source = "pasted"
        } else {
            text = textRaw
            if (MiniProtocol.utf8Length(text) > 8192) return SaveResult(error = "Text is too long (max 8 KB).")
            bytes = templateHtml(title, text, color)
            htmlTooLargeMessage(bytes)?.let { return SaveResult(error = it) }
            source = "made"
        }
        writePageFile(pageId, bytes)
        val record = PageRecord(
            id = pageId,
            title = title,
            color = color,
            builtin = false,
            source = source,
            receivedFrom = existing?.receivedFrom ?: "",
            text = text,
            updatedAt = clock(),
            passedOn = false,
            gzipPayload = "",
        )
        synchronized(lock) { savePageRecord(record) }
        notifyChanged()
        return SaveResult(pageId = pageId)
    }

    fun deleteAlias(contact: String) {
        store.remove("alias:$contact")
        notifyChanged()
    }

    /**
     * Returns null when the transfer started, or a clear message. A page received from someone
     * is passed on by default (same bytes and hash, pass-on transfer id); passOn=false forces a
     * plain send (used only by tests/tools). Built-in and made pages are sent normally.
     */
    fun sendPage(contact: String, pageId: String, passOn: Boolean? = null): String? {
        val record = synchronized(lock) { pages[pageId] } ?: return tr(R.string.mini_page_missing)
        if (revokedReason != null) return revokedReason
        if (contact !in approvedContacts()) return tr(R.string.mini_not_approved_send)
        val html = pageHtml(pageId) ?: return tr(R.string.mini_page_missing)
        val passing = passOn ?: (record.source == "received")
        val savedGz = if (passing && record.gzipPayload.isNotEmpty()) {
            try { MiniProtocol.b64UrlDecode(record.gzipPayload) } catch (_: Exception) { null }
        } else {
            null
        }
        val result = if (savedGz != null) {
            MiniProtocol.preparePageGzip(pageId, record.title, record.color, savedGz, passedOn = true)
        } else {
            MiniProtocol.preparePage(pageId, record.title, record.color, html, passedOn = passing)
        }
        val prepared = when (result) {
            is MiniProtocol.PrepareResult.Err -> return if (result.reason.startsWith("too large")) {
                val gz = savedGz?.size ?: MiniProtocol.gzip(html).size
                tr(R.string.mini_page_too_big, ceilKb(gz))
            } else {
                result.reason
            }
            is MiniProtocol.PrepareResult.Ok -> result.page
        }
        val now = clock()
        synchronized(lock) {
            val existingShare = shares[shareKey(pageId, contact)]
            val localStarter = existingShare?.localStarter ?: true
            setShare(Share(pageId, contact, localStarter, now))
            val old = transfers.values
                .filter { it.direction == "out" && it.pageId == pageId && it.contact == contact && it.status != "active" }
                .map { it.id }
            for (id in old) removeTransfer(id)
            val t = Transfer(
                id = prepared.transferId,
                direction = "out",
                contact = contact,
                pageId = pageId,
                title = prepared.title,
                color = prepared.color,
                hash = prepared.hash,
                count = prepared.count,
                chunkSize = prepared.chunkSize,
                payloadB64 = prepared.payloadB64,
                localStarter = localStarter,
                status = "active",
                createdAt = now,
                updatedAt = now,
            )
            saveTransfer(t)
            trimTransfers()
        }
        notifyChanged()
        return null
    }

    fun hostForIntent(intent: Intent): PageHost? {
        val scope = intent.getStringExtra(PageIntent.EXTRA_SCOPE) ?: "contact"
        if (scope != "contact") return null
        val pageId = intent.getStringExtra(PageIntent.EXTRA_PAGE_ID) ?: return null
        val contact = intent.getStringExtra(PageIntent.EXTRA_CONTACT) ?: return null
        val localStarter = intent.getBooleanExtra(PageIntent.EXTRA_LOCAL_STARTER, true)
        return hostFor(pageId, contact, localStarter)
    }

    internal fun hostFor(pageId: String, contact: String, localStarter: Boolean): PageHost? {
        if (synchronized(lock) { pages[pageId] } == null) return null
        return ContactPageHost(this, pageId, contact, localStarter)
    }

    // ---- Page host (contact scope) -------------------------------------------------

    private class ContactPageHost(
        private val engine: MiniEngine,
        private val pageId: String,
        private val contact: String,
        private val localStarter: Boolean,
    ) : PageHost {
        override fun pageId(): String = pageId

        override fun title(): String {
            val record = engine.pageRecord(pageId)
            val name = record?.title ?: pageId
            val peer = engine.displayName(contact)
            val received = record?.source == "received"
            return when {
                received && !localStarter && record?.passedOn == true ->
                    engine.tr(R.string.mini_whos_page_passed, name, peer)
                received && localStarter -> engine.tr(R.string.mini_whos_page_with, name, peer)
                localStarter -> engine.tr(R.string.mini_whos_page_mine, name, peer)
                else -> engine.tr(R.string.mini_whos_page_from, name, peer)
            }
        }

        override fun html(): ByteArray? = engine.pageHtml(pageId)

        override fun context(): JSONObject = engine.contactContext(pageId, contact, localStarter)

        override fun list(): JSONArray = engine.listEntries(contact, pageId, localStarter)

        override fun post(data: JSONObject): Boolean = engine.postEntry(contact, pageId, localStarter, data.toString())

        override fun storageGet(key: String): String? = engine.bridge.storageGet(contact, pageId, key)

        override fun storageSet(key: String, value: String): String? = engine.bridge.storageSet(contact, pageId, key, value)

        override fun state(): JSONObject = engine.pageState(contact, pageId, localStarter)

        override fun setListener(listener: PageHostListener?) =
            engine.setPageListener(pageId, contact, localStarter, listener)

        override fun closedReason(): String? = engine.accessLostReason()
    }

    private fun contactContext(pageId: String, contact: String, localStarter: Boolean): JSONObject {
        val meAlias = myAlias()
        val peerAlias = displayName(contact)
        val peerObj = JSONObject().put("id", contact).put("alias", peerAlias)
        val record = synchronized(lock) { pages[pageId] }
        return JSONObject()
            .put("scope", "contact")
            .put("me", JSONObject().put("id", "me").put("alias", meAlias))
            .put("peers", JSONArray().put(peerObj))
            .put("peer", peerObj)
            .put("starter", localStarter)
            .put("name", record?.title ?: pageId)
    }

    private fun listEntries(contact: String, pageId: String, localStarter: Boolean): JSONArray {
        val meAlias = myAlias()
        val peerAlias = displayName(contact)
        val arr = JSONArray()
        for (e in bridge.list(contact, pageId, localStarter)) {
            val fromId = if (e.mine) "me" else contact
            val fromAlias = if (e.mine) meAlias else peerAlias
            arr.put(EntryJson.view(e.seq, e.id, e.mine, fromId, fromAlias, e.dataJson, e.at))
        }
        return arr
    }

    private fun pageKey(pageId: String, contact: String, localStarter: Boolean): String =
        "$pageId|$contact|${if (localStarter) "s" else "p"}"

    fun postEntry(contact: String, pageId: String, localStarter: Boolean, rawJson: String): Boolean {
        if (revokedReason != null || accessState !is AccessState.Approved) return false
        val now = clock()
        val seq = bridge.post(contact, pageId, localStarter, rawJson, now) ?: return false
        val key = pageKey(pageId, contact, localStarter)
        if (key in synchronized(lock) { pageListeners.keys.toList() }) pushPageState(key)
        notifyChanged()
        return true
    }

    private fun pageState(contact: String, pageId: String, localStarter: Boolean): JSONObject {
        val waiting = bridge.unackedCount(contact, pageId, localStarter)
        val heard = lastHeardFor(contact).takeIf { it > 0L }
        return JSONObject()
            .put("waiting", waiting)
            .put("lastHeardMs", heard ?: JSONObject.NULL)
            .put("revoked", revokedReason != null)
    }

    fun setPageListener(pageId: String, contact: String, localStarter: Boolean, listener: PageHostListener?) {
        val key = pageKey(pageId, contact, localStarter)
        if (listener == null) {
            synchronized(lock) {
                pageListeners.remove(key)
                pageStateSent.remove(key)
            }
            return
        }
        synchronized(lock) {
            pageListeners[key] = listener
            pageStateSent.remove(key)
        }
        pushPageState(key)
    }

    private fun pushPageState(key: String) {
        val listener = synchronized(lock) { pageListeners[key] } ?: return
        val parts = key.split("|")
        if (parts.size != 3) return
        val localStarter = parts[2] == "s"
        val state = pageState(contact = parts[1], pageId = parts[0], localStarter = localStarter)
        val str = state.toString()
        if (synchronized(lock) { pageStateSent[key] } == str) return
        synchronized(lock) { pageStateSent[key] = str }
        try {
            listener.onState(state)
        } catch (_: Exception) {
        }
    }

    private fun pushAllPageStates() {
        val keys = synchronized(lock) { pageListeners.keys.toList() }
        for (key in keys) pushPageState(key)
    }

    private fun notifyPagePost(contact: String, pageId: String, localStarter: Boolean) {
        val key = pageKey(pageId, contact, localStarter)
        val listener = synchronized(lock) { pageListeners[key] } ?: return
        try {
            listener.onPost()
        } catch (_: Exception) {
        }
        pushPageState(key)
    }

    private fun notifyPageClosed(reason: String) {
        val listeners = synchronized(lock) { pageListeners.values.toList() }
        for (listener in listeners) {
            try {
                listener.onClosed(reason)
            } catch (_: Exception) {
            }
        }
    }

    // ---- Engine loop ---------------------------------------------------------------

    internal fun tick() {
        val now = clock()
        val pollEvery = if (accessState is AccessState.NotApproved) 600L else 1500L
        if (now - lastAccessPoll >= pollEvery) {
            lastAccessPoll = now
            pollAccessNow()
        }
        if (accessState is AccessState.Approved && revokedReason == null) {
            processInbox(now)
            flushPendingEntryAcks(now)
            driveOutgoingTransfers(now)
            drivePartAcks(now)
            driveEntries(now)
            driveNameAsks(now)
            pushAllPageStates()
        }
    }

    private fun pollAccessNow() {
        when (val res = client.accessStatus()) {
            is PathweftResult.Err -> handleAccessError(res.error)
            is PathweftResult.Ok -> handleAccessInfo(res.value)
        }
    }

    private fun handleAccessInfo(info: org.estudely.pathweft.client.AccessStatusInfo) {
        when (info.status) {
            AccessStatus.APPROVED -> {
                when (val c = client.contacts()) {
                    is PathweftResult.Ok -> {
                        val contacts = c.value.distinct()
                        if (revokedReason != null) {
                            revokedReason = null
                            systemNote = null
                        }
                        wasApproved = true
                        val next = AccessState.Approved(contacts)
                        clearTransientNote()
                        if (next != accessState) {
                            accessState = next
                            notifyChanged()
                        }
                    }
                    is PathweftResult.Err -> handleAccessError(c.error)
                }
            }
            AccessStatus.PENDING -> {
                if (wasApproved) onRevoked()
                wasApproved = false
                val next = AccessState.NotApproved(true)
                if (next != accessState) {
                    accessState = next
                    notifyChanged()
                }
            }
            AccessStatus.NONE -> {
                if (wasApproved) onRevoked()
                wasApproved = false
                val next = AccessState.NotApproved(false)
                if (next != accessState) {
                    accessState = next
                    notifyChanged()
                }
            }
        }
    }

    private fun handleAccessError(err: PathweftError) {
        when (err.kind) {
            PathweftError.Kind.NOT_INSTALLED ->
                setAccess(AccessState.Unavailable(tr(R.string.mini_not_installed)))
            PathweftError.Kind.INVALID_PROVIDER ->
                setAccess(AccessState.Unavailable("The Pathweft on this phone is not the real Pathweft app."))
            PathweftError.Kind.TOO_OLD, PathweftError.Kind.FEATURE_UNAVAILABLE ->
                setAccess(AccessState.Unavailable(err.message))
            PathweftError.Kind.REVOKED -> {
                onRevoked()
                wasApproved = false
                setAccess(AccessState.NotApproved(false))
            }
            PathweftError.Kind.NOT_APPROVED -> {
                if (wasApproved) onRevoked()
                wasApproved = false
                setAccess(AccessState.NotApproved(false))
            }
            PathweftError.Kind.WAITING_FOR_APPROVAL -> {
                if (wasApproved) onRevoked()
                wasApproved = false
                setAccess(AccessState.NotApproved(true))
            }
            PathweftError.Kind.BUSY, PathweftError.Kind.TIMED_OUT,
            PathweftError.Kind.INVALID_RESPONSE, PathweftError.Kind.REFUSED -> {
                if (accessState is AccessState.Approved) {
                    setTransientNote()
                } else {
                    setAccess(AccessState.Unavailable(tr(R.string.mini_pathweft_off)))
                }
            }
            PathweftError.Kind.INVALID_REQUEST ->
                setAccess(AccessState.Unavailable(err.message))
        }
    }

    private fun setAccess(next: AccessState) {
        if (next != accessState) {
            accessState = next
            notifyChanged()
        }
    }

    /** Returns true when the call failed transiently (or access was lost) and callers should stop. */
    private fun transientError(err: PathweftError): Boolean {
        when (err.kind) {
            PathweftError.Kind.REVOKED -> {
                onRevoked()
                wasApproved = false
                setAccess(AccessState.NotApproved(false))
                return true
            }
            PathweftError.Kind.NOT_APPROVED, PathweftError.Kind.WAITING_FOR_APPROVAL -> {
                onRevoked()
                wasApproved = false
                setAccess(AccessState.NotApproved(err.kind == PathweftError.Kind.WAITING_FOR_APPROVAL))
                return true
            }
            PathweftError.Kind.BUSY, PathweftError.Kind.TIMED_OUT,
            PathweftError.Kind.INVALID_RESPONSE, PathweftError.Kind.REFUSED -> {
                setTransientNote()
                return true
            }
            else -> return false
        }
    }

    // ---- Inbox ---------------------------------------------------------------------

    private fun processInbox(now: Long) {
        val page = when (val r = client.inbox()) {
            is PathweftResult.Ok -> {
                clearTransientNote()
                r.value
            }
            is PathweftResult.Err -> {
                transientError(r.error)
                return
            }
        }
        if (page.entries.isEmpty()) return
        val shared = page.entries.groupingBy { it.messageId }.eachCount().filterValues { it > 1 }.keys
        for (item in page.entries) {
            val source = item.source.takeIf { item.messageId in shared }
            when (val read = client.inboxRead(item.messageId, source)) {
                is PathweftResult.Ok -> {
                    handleIncoming(read.value.source, read.value.text, now)
                    client.inboxForget(item.messageId, source)
                }
                is PathweftResult.Err -> {
                    if (transientError(read.error)) return
                    client.inboxForget(item.messageId, source)
                }
            }
        }
    }

    private fun handleIncoming(contact: String, text: String, now: Long) {
        val wire = MiniProtocol.parse(text) ?: return
        updateLastHeard(contact, now)
        when (wire) {
            is MiniProtocol.Wire.Part -> handlePart(contact, wire, now)
            is MiniProtocol.Wire.Ack -> handleAck(contact, wire, now)
            is MiniProtocol.Wire.Entry -> handleEntry(contact, wire, now)
            is MiniProtocol.Wire.EntryAck -> handleEntryAck(contact, wire, now)
            is MiniProtocol.Wire.NameAsk -> handleNameAsk(contact, wire, now)
            is MiniProtocol.Wire.NameAnswer -> handleNameAnswer(contact, wire, now)
        }
    }

    private fun lastHeardFor(contact: String): Long {
        synchronized(lock) { lastHeard[contact]?.let { return it } }
        val stored = store.get("heard:$contact")?.toLongOrNull() ?: 0L
        synchronized(lock) { lastHeard[contact] = stored }
        return stored
    }

    private fun updateLastHeard(contact: String, now: Long) {
        synchronized(lock) {
            val prev = lastHeard[contact] ?: store.get("heard:$contact")?.toLongOrNull() ?: 0L
            lastHeard[contact] = now
            if (now - prev >= 1000L) store.put("heard:$contact", now.toString())
        }
    }

    // ---- Page transfers (parts and acks) -------------------------------------------

    private fun shareKey(pageId: String, contact: String): String = "$pageId|$contact"

    private fun setShare(share: Share, persist: Boolean = true) {
        shares[shareKey(share.pageId, share.contact)] = share
        if (persist) saveShares()
    }

    private fun handlePart(contact: String, part: MiniProtocol.Wire.Part, now: Long) {
        val tid = part.tid
        val existing = synchronized(lock) { transfers[tid] }
        if (existing != null) {
            if (existing.direction != "in" || existing.contact != contact) return
            if (existing.status == "complete") {
                synchronized(lock) {
                    val current = transfers[tid] ?: return
                    if (!current.ackDirty) saveTransfer(current.copy(ackDirty = true))
                }
                return
            }
            if (existing.status == "failed") return
        }
        val saved = loadIncomingParts(tid)
        val joiner = MiniProtocol.PartJoiner()
        if (saved != null) {
            joiner.restore(saved.count, saved.hash, saved.pageId, saved.title, saved.color, saved.chunks)
        }
        val added = when (joiner.add(part)) {
            MiniProtocol.PartJoiner.Add.ADDED -> true
            MiniProtocol.PartJoiner.Add.DUPLICATE -> false
            MiniProtocol.PartJoiner.Add.BAD -> return
        }
        val chunks = joiner.chunks()
        saveIncomingParts(
            tid,
            IncomingParts(joiner.count, joiner.hash, joiner.pageId, joiner.title, joiner.color, chunks),
        )
        val localStarter = synchronized(lock) { shares[shareKey(joiner.pageId, contact)]?.localStarter ?: false }
        var transfer: Transfer
        synchronized(lock) {
            val old = transfers[tid]
            if (old == null) {
                val stale = transfers.values
                    .filter { it.direction == "in" && it.pageId == joiner.pageId && it.contact == contact && it.status != "active" }
                    .map { it.id }
                for (id in stale) removeTransfer(id)
                transfer = Transfer(
                    id = tid,
                    direction = "in",
                    contact = contact,
                    pageId = joiner.pageId,
                    title = joiner.title,
                    color = joiner.color,
                    hash = joiner.hash ?: "",
                    count = joiner.count,
                    chunkSize = 0,
                    payloadB64 = "",
                    localStarter = localStarter,
                    status = "active",
                    received = joiner.received(),
                    ackDirty = true,
                    createdAt = now,
                    updatedAt = now,
                )
            } else {
                transfer = old.copy(
                    title = joiner.title,
                    color = joiner.color,
                    hash = joiner.hash ?: old.hash,
                    count = joiner.count,
                    localStarter = localStarter,
                    received = joiner.received(),
                    ackDirty = true,
                    updatedAt = now,
                )
            }
            if (joiner.isComplete()) transfer = completeIncoming(transfer, joiner, contact, now)
            saveTransfer(transfer)
        }
        if (added) notifyChanged()
        if (transfer.status == "complete" && added) {
            notifyPagePost(contact, transfer.pageId, transfer.localStarter)
        }
    }

    /** Called with the lock held; verifies the page, stores it and marks the transfer complete or failed. */
    private fun completeIncoming(t: Transfer, joiner: MiniProtocol.PartJoiner, contact: String, now: Long): Transfer {
        return try {
            val gz = joiner.assembleGzip()
            val html = MiniProtocol.gunzip(gz)
            storeReceivedPage(joiner.pageId, joiner.title, joiner.color, html, gz, contact, MiniProtocol.isPassedOnTransfer(t.id), now)
            val existingShare = shares[shareKey(joiner.pageId, contact)]
            val localStarter = existingShare?.localStarter ?: false
            setShare(Share(joiner.pageId, contact, localStarter, now))
            store.remove("parts:${t.id}")
            t.copy(
                status = "complete",
                reason = "",
                localStarter = localStarter,
                received = (0 until t.count).toSet(),
                ackDirty = true,
                updatedAt = now,
            )
        } catch (e: Exception) {
            store.remove("parts:${t.id}")
            t.copy(
                status = "failed",
                reason = tr(R.string.mini_transfer_failed_page),
                ackDirty = false,
                updatedAt = now,
            )
        }
    }

    private fun handleAck(contact: String, ack: MiniProtocol.Wire.Ack, now: Long) {
        val t = synchronized(lock) { transfers[ack.tid] } ?: return
        if (t.direction != "out" || t.contact != contact) return
        if (ack.count != t.count) return
        val acked: Set<Int>
        val status: String
        if (ack.done || t.acked.size == t.count) {
            acked = (0 until t.count).toSet()
            status = "complete"
        } else {
            acked = t.acked + ack.ranges
            status = if (acked.size == t.count) "complete" else t.status
        }
        val updated = t.copy(
            acked = acked,
            status = status,
            payloadB64 = if (status == "complete") "" else t.payloadB64,
            updatedAt = now,
        )
        if (updated != t) {
            synchronized(lock) { saveTransfer(updated) }
            notifyChanged()
        }
    }

    private fun driveOutgoingTransfers(now: Long) {
        val outs = synchronized(lock) {
            transfers.values.filter { it.direction == "out" && it.status == "active" }.sortedBy { it.createdAt }
        }
        for (t in outs) {
            var i = 0
            while (i < t.count) {
                if (i in t.acked) {
                    i++
                    continue
                }
                val key = "${t.id}#$i"
                val last = synchronized(lock) { partAttempts[key] }
                if (last == null || now - last >= RESEND_MS) {
                    val msg = MiniProtocol.partMessageFor(
                        t.id, t.pageId, t.title, t.color, t.hash, t.count, t.chunkSize, t.payloadB64, i,
                    )
                    if (msg != null) {
                        if (queueMessage(t.contact, msg, MSG_LIFETIME_MS, now)) {
                            synchronized(lock) { partAttempts[key] = now }
                        } else {
                            return
                        }
                    }
                }
                i++
            }
        }
    }

    private fun drivePartAcks(now: Long) {
        val ins = synchronized(lock) {
            transfers.values.filter { it.direction == "in" && it.ackDirty && it.status != "failed" }.sortedBy { it.createdAt }
        }
        for (t in ins) {
            val ranges = if (t.status == "complete") (0 until t.count).toSet() else t.received
            if (t.count <= 0) continue
            val msgs = try {
                MiniProtocol.encodeAcks(t.id, t.count, ranges, t.status == "complete")
            } catch (_: Exception) {
                emptyList()
            }
            if (msgs.isEmpty()) continue
            var allQueued = true
            for (m in msgs) {
                if (!queueMessage(t.contact, m, ACK_LIFETIME_MS, now)) {
                    allQueued = false
                    break
                }
            }
            if (allQueued) {
                synchronized(lock) {
                    val current = transfers[t.id]
                    if (current != null && current.ackDirty) saveTransfer(current.copy(ackDirty = false))
                }
            }
        }
    }

    // ---- Page entries --------------------------------------------------------------

    private fun handleEntry(contact: String, entry: MiniProtocol.Wire.Entry, now: Long) {
        val res = bridge.receiveEntry(
            contact, entry.pageId, entry.role, entry.seq, entry.at, entry.dataJson, entry.entryId,
        ) ?: return
        val ackMsg = MiniProtocol.encodeEntryAck(entry.pageId, entry.role, entry.seq)
        if (ackMsg != null) {
            val key = "ea:${entry.pageId}:${entry.role}:${entry.seq}"
            if (queueMessage(contact, ackMsg, ACK_LIFETIME_MS, now)) {
                synchronized(lock) { pendingEntryAcks.remove(key) }
            } else {
                synchronized(lock) { pendingEntryAcks[key] = PendingMsg(contact, ackMsg) }
            }
        }
        if (res.isNew) {
            notifyPagePost(contact, entry.pageId, res.localStarter)
            notifyChanged()
        }
    }

    private fun handleEntryAck(contact: String, ack: MiniProtocol.Wire.EntryAck, now: Long) {
        val changed = bridge.ackOwnEntry(contact, ack.pageId, ack.role, ack.seq)
        if (changed) {
            val localStarter = ack.role == "s"
            notifyPagePost(contact, ack.pageId, localStarter)
            notifyChanged()
        }
    }

    private fun flushPendingEntryAcks(now: Long) {
        val items = synchronized(lock) { pendingEntryAcks.entries.map { it.key to it.value } }
        for ((key, pending) in items) {
            if (!queueMessage(pending.contact, pending.message, ACK_LIFETIME_MS, now)) return
            synchronized(lock) { pendingEntryAcks.remove(key) }
        }
    }

    private fun driveEntries(now: Long) {
        val unacked = bridge.allOwnUnacked()
        for (e in unacked) {
            val last = synchronized(lock) { entryAttempts[e.attemptKey] }
            if (last != null && now - last < RESEND_MS) continue
            val msg = MiniProtocol.encodeEntry(e.pageId, e.role, e.seq, e.at, e.dataJson, e.id) ?: continue
            if (queueMessage(e.contact, msg, MSG_LIFETIME_MS, now)) {
                synchronized(lock) { entryAttempts[e.attemptKey] = now }
            } else {
                return
            }
        }
    }

    // ---- Names --------------------------------------------------------------------

    private fun saveReceivedName(contact: String, raw: String) {
        val cleaned = MiniProtocol.cleanName(raw) ?: return
        if (receivedName(contact) == cleaned) return
        store.put("recvname:$contact", cleaned)
        notifyChanged()
    }

    private fun handleNameAsk(contact: String, ask: MiniProtocol.Wire.NameAsk, now: Long) {
        saveReceivedName(contact, ask.name)
        val last = synchronized(lock) { lastAnswerAt[contact] }
        if (last != null && now - last < NAME_ANSWER_MIN_MS) return
        val msg = MiniProtocol.encodeNameAnswer(myAlias()) ?: return
        if (queueMessage(contact, msg, MSG_LIFETIME_MS, now)) {
            synchronized(lock) { lastAnswerAt[contact] = now }
        }
    }

    private fun handleNameAnswer(contact: String, answer: MiniProtocol.Wire.NameAnswer, now: Long) {
        saveReceivedName(contact, answer.name)
        val removed = synchronized(lock) { nameAskPending.remove(contact) != null }
        if (removed) notifyChanged()
    }

    private fun driveNameAsks(now: Long) {
        val entries = synchronized(lock) { nameAskPending.entries.map { it.key to it.value } }
        if (entries.isEmpty()) return
        val approved = approvedContacts().toSet()
        val msg = MiniProtocol.encodeNameAsk(myAlias())
        if (msg == null) {
            synchronized(lock) { nameAskPending.clear() }
            return
        }
        for ((contact, entry) in entries) {
            if (contact !in approved) {
                synchronized(lock) { nameAskPending.remove(contact) }
                continue
            }
            if (now < entry.nextAt) continue
            if (queueMessage(contact, msg, MSG_LIFETIME_MS, now)) {
                val sent = entry.sent + 1
                synchronized(lock) {
                    val current = nameAskPending[contact]
                    if (current != null && current.sent == entry.sent) {
                        if (sent >= NAME_ASK_MAX_ATTEMPTS) nameAskPending.remove(contact)
                        else nameAskPending[contact] = NameAskEntry(sent, now + NAME_ASK_RETRY_MS)
                    }
                }
            } else {
                return
            }
        }
    }

    // ---- Pathweft outbox / queue ---------------------------------------------------

    private fun queueMessage(contact: String, msg: String, lifetimeMs: Long, now: Long): Boolean {
        if (MiniProtocol.utf8Length(msg) > MiniProtocol.MAX_MESSAGE_BYTES) return false
        syncOutbox(now, force = false)
        if (outboxActive >= MAX_OUTBOX_ACTIVE) return false
        return when (val r = client.queue(contact, msg, lifetimeMs)) {
            is PathweftResult.Ok -> {
                outboxActive++
                clearTransientNote()
                true
            }
            is PathweftResult.Err -> {
                if (r.error.kind == PathweftError.Kind.TIMED_OUT) {
                    syncOutbox(now, force = true)
                } else {
                    transientError(r.error)
                }
                false
            }
        }
    }

    private fun syncOutbox(now: Long, force: Boolean) {
        if (!force && now - lastOutboxSync < 250L) return
        lastOutboxSync = now
        when (val r = client.outbox()) {
            is PathweftResult.Ok -> {
                var active = 0
                for (e in r.value) {
                    if (e.state in TERMINAL_OUTBOX) {
                        client.outboxForget(e.messageId)
                    } else {
                        active++
                    }
                }
                outboxActive = active
                clearTransientNote()
            }
            is PathweftResult.Err -> {
                transientError(r.error)
            }
        }
    }

    // ---- Persistence ---------------------------------------------------------------

    private fun loadPages() {
        val raw = store.get("pages_index") ?: return
        val arr = try {
            JSONArray(raw)
        } catch (_: Exception) {
            return
        }
        for (i in 0 until arr.length()) {
            val id = arr.optString(i, "")
            if (!MiniProtocol.isValidPageId(id)) continue
            val rec = store.get("page:$id")?.let { parsePageRecord(it) } ?: continue
            synchronized(lock) { pages[rec.id] = rec }
        }
    }

    private fun parsePageRecord(raw: String): PageRecord? = try {
        val o = JSONObject(raw)
        val id = o.optString("id", "")
        if (!MiniProtocol.isValidPageId(id)) null else PageRecord(
            id = id,
            title = o.optString("title", id),
            color = o.optString("color", "#1f5f4a"),
            builtin = o.optBoolean("builtin", false),
            source = o.optString("source", "made"),
            receivedFrom = o.optString("receivedFrom", ""),
            text = o.optString("text", ""),
            updatedAt = o.optLong("updatedAt", 0L),
            passedOn = o.optBoolean("passedOn", false),
            gzipPayload = o.optString("gzipPayload", ""),
        )
    } catch (_: Exception) {
        null
    }

    private fun savePageRecord(record: PageRecord) {
        pages[record.id] = record
        val o = JSONObject()
            .put("id", record.id)
            .put("title", record.title)
            .put("color", record.color)
            .put("builtin", record.builtin)
            .put("source", record.source)
            .put("receivedFrom", record.receivedFrom)
            .put("text", record.text)
            .put("updatedAt", record.updatedAt)
            .put("passedOn", record.passedOn)
            .put("gzipPayload", record.gzipPayload)
        store.put("page:${record.id}", o.toString())
        val arr = JSONArray()
        for (id in pages.keys) arr.put(id)
        store.put("pages_index", arr.toString())
    }

    private fun refreshBuiltins() {
        for ((id, bytes) in builtinPages.toSortedMap()) {
            val title = PageHtml.title(bytes) ?: id.replaceFirstChar { it.uppercase() }
            val existing = synchronized(lock) { pages[id] }
            if (existing == null) {
                synchronized(lock) {
                    savePageRecord(
                        PageRecord(id = id, title = title, color = "#1f5f4a", builtin = true, source = "builtin", updatedAt = 0L),
                    )
                }
            } else if (existing.builtin && existing.title != title) {
                synchronized(lock) { savePageRecord(existing.copy(title = title)) }
            }
        }
    }

    private fun loadShares() {
        val raw = store.get("shares_index") ?: return
        val arr = try {
            JSONArray(raw)
        } catch (_: Exception) {
            return
        }
        for (i in 0 until arr.length()) {
            val o = arr.optJSONObject(i) ?: continue
            val p = o.optString("p", "")
            val c = o.optString("c", "")
            if (!MiniProtocol.isValidPageId(p) || c.isEmpty()) continue
            synchronized(lock) {
                shares[shareKey(p, c)] = Share(p, c, o.optBoolean("s", true), o.optLong("at", 0L))
            }
        }
    }

    private fun saveShares() {
        val arr = JSONArray()
        for (s in shares.values) {
            arr.put(JSONObject().put("p", s.pageId).put("c", s.contact).put("s", s.localStarter).put("at", s.updatedAt))
        }
        store.put("shares_index", arr.toString())
    }

    private fun loadTransfers() {
        val raw = store.get("xfer_index") ?: return
        val arr = try {
            JSONArray(raw)
        } catch (_: Exception) {
            return
        }
        for (i in 0 until arr.length()) {
            val id = arr.optString(i, "")
            if (!MiniProtocol.isValidTransferId(id)) continue
            val t = store.get("xfer:$id")?.let { parseTransfer(it) } ?: continue
            val restored = if (t.direction == "in" && t.status == "active") t.copy(ackDirty = true) else t
            synchronized(lock) { transfers[restored.id] = restored }
        }
    }

    private fun parseTransfer(raw: String): Transfer? = try {
        val o = JSONObject(raw)
        Transfer(
            id = o.getString("id"),
            direction = o.getString("direction"),
            contact = o.getString("contact"),
            pageId = o.getString("pageId"),
            title = o.optString("title", ""),
            color = o.optString("color", "#1f5f4a"),
            hash = o.optString("hash", ""),
            count = o.optInt("count", 0),
            chunkSize = o.optInt("chunkSize", 0),
            payloadB64 = o.optString("payloadB64", ""),
            localStarter = o.optBoolean("localStarter", false),
            status = o.optString("status", "failed"),
            reason = o.optString("reason", ""),
            acked = jsonIntSet(o.optJSONArray("acked")),
            received = jsonIntSet(o.optJSONArray("received")),
            ackDirty = o.optBoolean("ackDirty", false),
            createdAt = o.optLong("createdAt", 0L),
            updatedAt = o.optLong("updatedAt", 0L),
        )
    } catch (_: Exception) {
        null
    }

    private fun saveTransfer(t: Transfer) {
        transfers[t.id] = t
        val o = JSONObject()
            .put("id", t.id)
            .put("direction", t.direction)
            .put("contact", t.contact)
            .put("pageId", t.pageId)
            .put("title", t.title)
            .put("color", t.color)
            .put("hash", t.hash)
            .put("count", t.count)
            .put("chunkSize", t.chunkSize)
            .put("payloadB64", t.payloadB64)
            .put("localStarter", t.localStarter)
            .put("status", t.status)
            .put("reason", t.reason)
            .put("acked", intSetJson(t.acked))
            .put("received", intSetJson(t.received))
            .put("ackDirty", t.ackDirty)
            .put("createdAt", t.createdAt)
            .put("updatedAt", t.updatedAt)
        store.put("xfer:${t.id}", o.toString())
        val arr = JSONArray()
        for (id in transfers.keys) arr.put(id)
        store.put("xfer_index", arr.toString())
    }

    private fun removeTransfer(id: String) {
        transfers.remove(id)
        store.remove("xfer:$id")
        store.remove("parts:$id")
        val arr = JSONArray()
        for (key in transfers.keys) arr.put(key)
        store.put("xfer_index", arr.toString())
    }

    private fun trimTransfers() {
        if (transfers.size <= MAX_TRANSFERS_KEPT) return
        val removable = transfers.values
            .filter { it.status != "active" }
            .sortedBy { it.updatedAt }
        var excess = transfers.size - MAX_TRANSFERS_KEPT
        for (t in removable) {
            if (excess <= 0) break
            removeTransfer(t.id)
            excess--
        }
    }

    private fun loadIncomingParts(tid: String): IncomingParts? {
        val raw = store.get("parts:$tid") ?: return null
        return try {
            val o = JSONObject(raw)
            val chunksObj = o.optJSONObject("chunks") ?: JSONObject()
            val chunks = HashMap<Int, String>()
            for (key in chunksObj.keys()) {
                val index = key.toIntOrNull() ?: continue
                chunks[index] = chunksObj.optString(key, "")
            }
            IncomingParts(
                count = o.optInt("count", -1),
                hash = o.optString("hash", "").takeIf { it.isNotEmpty() },
                pageId = o.optString("pageId", ""),
                title = o.optString("title", ""),
                color = o.optString("color", "#1f5f4a"),
                chunks = chunks,
            )
        } catch (_: Exception) {
            null
        }
    }

    private fun saveIncomingParts(tid: String, parts: IncomingParts) {
        val chunks = JSONObject()
        for ((index, chunk) in parts.chunks) chunks.put(index.toString(), chunk)
        val o = JSONObject()
            .put("count", parts.count)
            .put("hash", parts.hash ?: "")
            .put("pageId", parts.pageId)
            .put("title", parts.title)
            .put("color", parts.color)
            .put("chunks", chunks)
        store.put("parts:$tid", o.toString())
    }

    private fun storeReceivedPage(
        pageId: String, titleRaw: String, colorRaw: String, html: ByteArray, gz: ByteArray,
        contact: String, passedOn: Boolean, now: Long,
    ): PageRecord {
        val title = MiniProtocol.cleanTitle(titleRaw)
            ?: PageHtml.title(html)?.let { MiniProtocol.cleanTitle(it) }
            ?: pageId
        val color = MiniProtocol.cleanColor(colorRaw) ?: "#1f5f4a"
        val existing = synchronized(lock) { pages[pageId] }
        val current = pageHtml(pageId)
        if (existing != null && existing.builtin && current != null && current.contentEquals(html)) {
            return existing
        }
        // A page with the same id received again from someone else (same content): keep the
        // first record, its label and exact bytes; the new share still gets its own entry log.
        if (existing != null && existing.source == "received" && current != null && current.contentEquals(html)) {
            return existing
        }
        writePageFile(pageId, html)
        val record = PageRecord(
            id = pageId,
            title = title,
            color = color,
            builtin = false,
            source = "received",
            receivedFrom = contact,
            text = "",
            updatedAt = now,
            passedOn = passedOn,
            gzipPayload = MiniProtocol.b64UrlEncode(gz),
        )
        synchronized(lock) { savePageRecord(record) }
        return record
    }

    private fun pageFile(pageId: String): File =
        File(pagesDir, MiniProtocol.sha256Hex(MiniProtocol.utf8("page:$pageId")) + ".html")

    private fun writePageFile(pageId: String, bytes: ByteArray) {
        try {
            pagesDir.mkdirs()
            val file = pageFile(pageId)
            val tmp = File(pagesDir, file.name + ".tmp")
            tmp.writeBytes(bytes)
            if (!tmp.renameTo(file)) {
                file.delete()
                if (!tmp.renameTo(file)) {
                    file.writeBytes(bytes)
                    tmp.delete()
                }
            }
        } catch (e: Exception) {
            Log.w(TAG, "could not write page file", e)
        }
    }

    private fun newPageId(): String {
        while (true) {
            val id = "p-" + MiniProtocol.randomHex(4)
            val exists = synchronized(lock) { pages.containsKey(id) }
            if (!exists) return id
        }
    }

    private fun intSetJson(set: Set<Int>): JSONArray {
        val arr = JSONArray()
        for (i in set.sorted()) arr.put(i)
        return arr
    }

    private fun jsonIntSet(arr: JSONArray?): Set<Int> {
        if (arr == null) return emptySet()
        val out = LinkedHashSet<Int>()
        for (i in 0 until arr.length()) {
            val v = arr.optInt(i, -1)
            if (v >= 0) out.add(v)
        }
        return out
    }

    private fun templateHtml(title: String, text: String, color: String): ByteArray {
        val ink = contrastInk(color)
        val escTitle = escapeHtml(title)
        val escText = escapeHtml(text).replace("\n", "<br>")
        val html = """<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>$escTitle</title><style>:root{color-scheme:light dark;--bg:light-dark(#f6f3ec,#11151a);--ink:light-dark(#14181c,#f2f5f8)}*{box-sizing:border-box}html,body{margin:0;padding:0;background:var(--bg);color:var(--ink);font:22px/1.45 system-ui,sans-serif}header{background:$color;color:$ink;padding:22px 18px}header h1{margin:0;font-size:34px;line-height:1.15;font-weight:800}main{max-width:720px;margin:0 auto}section.body{padding:22px 18px}</style></head><body><main><header><h1>$escTitle</h1></header><section class="body">$escText</section></main></body></html>"""
        return html.toByteArray(Charsets.UTF_8)
    }

    private fun escapeHtml(s: String): String {
        val sb = StringBuilder(s.length + 16)
        for (c in s) {
            when (c) {
                '&' -> sb.append("&amp;")
                '<' -> sb.append("&lt;")
                '>' -> sb.append("&gt;")
                '"' -> sb.append("&quot;")
                '\'' -> sb.append("&#39;")
                else -> sb.append(c)
            }
        }
        return sb.toString()
    }

    private fun contrastInk(hex: String): String {
        val value = hex.removePrefix("#").toIntOrNull(16) ?: return "#ffffff"
        val r = (value shr 16) and 0xff
        val g = (value shr 8) and 0xff
        val b = value and 0xff
        val lum = (0.299 * r + 0.587 * g + 0.114 * b) / 255.0
        return if (lum > 0.6) "#111111" else "#ffffff"
    }

    companion object {
        private const val TAG = "MiniEngine"
        const val MSG_LIFETIME_MS = 15_000L
        const val ACK_LIFETIME_MS = 10_000L
        const val RESEND_MS = 8_000L
        const val NAME_ANSWER_MIN_MS = 5_000L
        const val NAME_ASK_RETRY_MS = 8_000L
        const val NAME_ASK_MAX_ATTEMPTS = 3
        const val MAX_OUTBOX_ACTIVE = 7
        const val FAST_TICK_MS = 350L
        const val SLOW_TICK_MS = 900L
        const val MAX_TRANSFERS_KEPT = 40
        val CONTACT_BUILTINS = setOf("chess", "tictac", "poll", "hello", "dots")
        private val TERMINAL_OUTBOX = setOf("delivered", "expired", "cancelled")
    }
}
