package org.estudely.pathweft

import android.app.Activity
import android.app.AlertDialog
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Intent
import android.graphics.Rect
import android.os.Build
import android.os.Bundle
import android.text.Editable
import android.text.TextWatcher
import android.text.format.DateFormat
import android.view.Gravity
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import android.widget.Toast
import org.json.JSONObject
import java.time.ZoneId
import java.util.Locale

/**
 * Whether the sheet's message is really gone from a successfully read [page]: retracted, or not
 * on the page any more. A null page (no read yet, or a failed read) keeps the sheet. Pure.
 */
internal fun sheetMessageGone(page: GroupChat.Page?, id: String): Boolean {
    if (page == null) return false
    val message = page.messages.firstOrNull { it.id == id } ?: return true
    return message.text == null
}

/**
 * One chat, with one person or a group (D-56, mine/chat-light.png): the name and the path at the top, the messages one
 * page at a time, and for an own message what happened to it. [ChatModel] decides what is shown, ChatViews.kt draws it.
 * While the chat is in front the node is asked about the path to the person (with `watching`, so that it looks for
 * them) or about the members of the group in reach; nothing is asked while it is away.
 */
class GroupChatActivity : Activity() {
    companion object {
        const val EXTRA_CONTACT = "contact"
        /** A search hit led here (0.3.23): the message to mark, its author, and the page it was read on. */
        const val EXTRA_HIGHLIGHT_ID = "highlight_id"
        const val EXTRA_HIGHLIGHT_AUTHOR = "highlight_author"
        const val EXTRA_HIGHLIGHT_START = "highlight_start"
        private const val HIGHLIGHT_MS = 3_000L
        /** The node reads one chat page at a time (personal and group alike): 32 messages. */
        private const val SEARCH_PAGE = GroupChat.PAGE
        private const val READ_MS = 3_000L
        private const val PHOTOS_RETRY_MS = 2_000L
        /** The node looks for the person while it is asked at least every 15 s; this is well inside. */
        private const val REACH_MS = 4_000L
        private const val MOST_PAGES_BACK = 63
        private const val OPENED = "opened"
        /** E-63: whether the person using this device has held a message once, in any chat. Kept on an identity reset. */
        private const val HINTS = "chat_hints"
        private const val HELD = "held"
        private const val EARLIER_SINCE = "earlier_since"
        private const val EARLIER_SEEN = "earlier_seen"
        /** The message being answered (0.3.23): kept across rotation, dropped when the chat is left. */
        private const val REPLY_TO = "reply_to"
        private const val REPLY_MINE = "reply_mine"
        private const val REPLY_AUTHOR = "reply_author"
        private const val REPLY_PREVIEW = "reply_preview"
        /** Made-up page for the picture tests (0.3.23), as on the map screen: shown instead of the node's. */
        @Volatile internal var picturePage: GroupChat.Page? = null
    }

    private lateinit var key: ChatKey
    private lateinit var look: Look
    private val texts by lazy { ResourceChatTexts(resources) }
    private lateinit var header: ChatHeaderView
    private lateinit var history: LinearLayout
    private lateinit var scroll: ScrollView
    private lateinit var searchPanel: ChatSearchPanel
    /** The message a search led here to, while it is marked; cleared a few seconds after it was shown. */
    private var highlightId: String? = null
    /** The hit's own page start, kept unchanged however the shown page moves, so neighbours are worked out from it. */
    private var highlightStart = 0
    /** The mark was already shown (and its clearing armed) for this highlight, so a later read does not extend it. */
    private var highlightArmed = false
    /** The neighbouring pages already tried for this highlight, one in each direction (0.3.23 review). */
    private var highlightTriedNewer = false
    private var highlightTriedOlder = false
    private val clearHighlight = Runnable {
        highlightId = null
        highlightArmed = false
        if (active) render()
    }
    private lateinit var rows: ChatRows
    private lateinit var write: ChatWriteBar
    private var safetyBanner: LinearLayout? = null
    private lateinit var returnNote: TextView
    /** The one link sheet (or chooser) of this chat; dismissed on destroy and on retraction. */
    private val linkSheets by lazy { LinkSheets(look) }
    private var names = emptyMap<String, String>()
    private var page: GroupChat.Page? = null
    /** The message being answered above the write box (0.3.23, personal chats); null when not replying. */
    private var replyTarget: ReplyTarget? = null
    /** The reply that went with the text now being sent, if any (0.3.23): the bar is cleared only when
     *  it is still this one, so an answer chosen while sending is not thrown away. */
    private var sentReplyTarget: ReplyTarget? = null
    private val opened = mutableSetOf<String>()
    /** The received messages on the page that were not marked read yet, by the view of their text. */
    private var unreadViews = mutableMapOf<TextView, String>()
    private val marked = mutableSetOf<String>()
    /** D-141: newest message ID for which the whole chat was already marked read. */
    private var wholeMarkedFor: String? = null
    /** Earlier group messages actually on screen; passed to E-72's note so a whole-chat mark cannot hide it. */
    private var visibleEarlierIds: Set<String> = emptySet()
    private val previous = ArrayDeque<Int>()
    /** Where the photos of [page] end: read from the next newer page every time [page] is read, never kept longer. */
    private var photoUntilMs = Long.MAX_VALUE
    private var start = 0
    private var active = false
    private var reading = 0
    /** A page that the owner asked for (older or newer) is being read; the 3-second refresh does not count. */
    private var paging = false
    private var naming = 0
    /** The names the owner gave were read since the chat came to the front. */
    private var named = false
    private var readFailed = false
    private var writing = false
    private var checkingNumbers = false

    private fun showNumberCheck(checking: Boolean) {
        if (checkingNumbers == checking) return
        checkingNumbers = checking
        val note = getString(R.string.group_chat_checking_numbers)
        if (checking) write.note(note)
        else if (write.status.text.toString() == note) write.note("")
    }
    private var person: ChatPersonReach? = null
    private var members: ChatGroupReach? = null
    // Photos (P6): asked for off the main thread; the button stays hidden until `item_can_send` offers the kind.
    // Refresh by revision (contract): a chat reloads when the node's revision has moved, on open and on resume.
    private var photos: List<PhotoItem> = emptyList()
    private var itemCanSend: ItemCanSend? = null
    private var photosRevision: Long? = null
    private var knownPhotoIds: Set<String> = emptySet()
    private var photoSending = false
    private var photoSendUnknown = false
    private var photoReasonShown: String? = null
    private val photosLoading = java.util.concurrent.atomic.AtomicBoolean(false)
    private var photosRetryPending = false
    private val photoWorker = java.util.concurrent.Executors.newSingleThreadExecutor { task ->
        Thread(task, "photo-chat").apply { isDaemon = true }
    }
    // Pages (E-142): fetched off the main thread like photos; the bubble list is separate from texts and photos.
    private var pages: List<PageItem> = emptyList()
    private var pageCanSend: ItemCanSend? = null
    private var pagesRevision: String? = null
    private val pagesLoading = java.util.concurrent.atomic.AtomicBoolean(false)
    private var pagesRetryPending = false
    private var photoAvailable = false
    private var pageAvailable = false
    private var viewerPageId: String? = null
    private var viewerItem: PageItem? = null
    private var viewerSentVersion: Long = 0
    private var viewerSentGone: Boolean = false
    private var viewerUpdateBusy: Boolean = false
    private var viewerUpdateAgain: Boolean = false
    private val pageWorker = java.util.concurrent.Executors.newSingleThreadExecutor { task ->
        Thread(task, "page-chat").apply { isDaemon = true }
    }

    private fun namedPages(): List<PageItem> =
        PageModel.enrich(PageModel.visiblePages(pages), key.id, key.group, title(), names,
            NodeController.publicIdentity.optString("id"))

    private fun pageById(id: String): PageItem? = namedPages().firstOrNull { it.id == id }

    private fun loadPages(force: Boolean = false) {
        if (!pagesLoading.compareAndSet(false, true)) return
        val node = PageNodeHolder.node()
        try {
            pageWorker.execute {
                try {
                    val supported = try { node.supported() } catch (_: Exception) { false }
                    if (!supported) {
                        runOnUiThread {
                            if (active && !isFinishing && !isDestroyed) { pages = emptyList(); pageCanSend = null; render() }
                        }
                        return@execute
                    }
                    val revision = try { node.revision() } catch (_: Exception) { null }
                    if (!force && revision != null && revision == pagesRevision) {
                        val capable = try { node.canSend(key.id, key.group) } catch (_: Exception) { null }
                        runOnUiThread {
                            if (active && !isFinishing && !isDestroyed && capable != null && capable != pageCanSend) {
                                pageCanSend = capable
                                render()
                            }
                        }
                        return@execute
                    }
                    val loaded = try { loadAllPages(node, key.id, key.group) } catch (_: Exception) { null }
                    if (loaded == null) {
                        runOnUiThread {
                            if (active && !isFinishing && !isDestroyed && !pagesRetryPending) {
                                pagesRetryPending = true
                                history.postDelayed({ pagesRetryPending = false; loadPages(force = true) }, PHOTOS_RETRY_MS)
                            }
                        }
                        return@execute
                    }
                    val capable = try { node.canSend(key.id, key.group) } catch (_: Exception) { null }
                    runOnUiThread {
                        if (active && !isFinishing && !isDestroyed) {
                            pages = loaded.sortedBy { it.createdMs }
                            pageCanSend = capable
                            pagesRevision = revision
                            render()
                        }
                    }
                } catch (_: Exception) { /* the next poll tries again */ } finally {
                    pagesLoading.set(false)
                }
            }
        } catch (_: java.util.concurrent.RejectedExecutionException) {
            pagesLoading.set(false)
        }
    }

    /** While the viewer is open, watch page changes for the page it shows. */
    private fun startWatchingViewer(read: PageRead) {
        viewerSentVersion = read.version
        viewerSentGone = read.gone
        viewerUpdateBusy = false
        viewerUpdateAgain = false
        NodeController.pagesChangedListener = {
            runOnUiThread { if (!isFinishing && !isDestroyed) checkViewerUpdate() }
        }
    }

    private fun stopWatchingViewer() {
        NodeController.pagesChangedListener = null
        viewerUpdateBusy = false
        viewerUpdateAgain = false
    }

    /** Check the open viewer's page once a `pages_changed` event says it moved. */
    private fun checkViewerUpdate() {
        val item = viewerItem ?: return
        val id = viewerPageId ?: return
        if (viewerUpdateBusy) { viewerUpdateAgain = true; return }
        viewerUpdateBusy = true
        val node = PageNodeHolder.node()
        pageWorker.execute {
            val read = try { node.read(item.pageKey, item.label) } catch (_: Exception) { null }
            runOnUiThread {
                viewerUpdateBusy = false
                if (isFinishing || isDestroyed || viewerPageId != id) return@runOnUiThread
                if (read != null && read.present) {
                    when (PageModel.openUpdate(viewerSentVersion, viewerSentGone, read)) {
                        PageModel.PageOpenUpdate.GONE, PageModel.PageOpenUpdate.NEW_VERSION -> {
                            val intent = PageFlow.viewerIntent(this@GroupChatActivity, item, read)
                                .addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP)
                            viewerSentVersion = read.version
                            viewerSentGone = read.gone
                            startActivityForResult(intent, PageFlow.REQUEST_VIEWER)
                        }
                        PageModel.PageOpenUpdate.NONE -> Unit
                    }
                }
                if (viewerUpdateAgain) { viewerUpdateAgain = false; checkViewerUpdate() }
            }
        }
    }

    private fun loadPhotos(force: Boolean = false) {
        if (!photosLoading.compareAndSet(false, true)) return // at most one reload at a time (small point)
        val node = PhotoNodeHolder.node()
        try {
        photoWorker.execute {
            try {
            // Point 2: against a node without item support, one probe per node start and then nothing at all.
            val supported = try { node.supported() } catch (_: Exception) { false }
            if (!supported) {
                runOnUiThread {
                    if (active && !isFinishing && !isDestroyed) {
                        photos = emptyList(); itemCanSend = null
                        render()
                    }
                }
                return@execute
            }
            val revision = try { node.revision() } catch (_: Exception) { null }
            if (!force && revision != null && revision == photosRevision) {
                // Whether a photo may be sent changes without a new revision: the other app's answer, a way to it.
                val capable = try { node.canSend(key.id, key.group) } catch (_: Exception) { null }
                runOnUiThread {
                    if (active && !isFinishing && !isDestroyed && capable != null && capable != itemCanSend) {
                        itemCanSend = capable
                        render()
                    }
                }
                return@execute
            }
            // Every page (point 12): the node counts newest first with `start`; older message pages need them.
            // A failed list (null page) keeps the old photos, revision and send block, and tries again soon (point 3).
            val loaded = if (revision == null) null
                else try { loadAllPhotos(node, key.id, key.group) } catch (_: Exception) { null }
            if (loaded == null) {
                runOnUiThread {
                    if (active && !isFinishing && !isDestroyed && !photosRetryPending) {
                        photosRetryPending = true
                        history.postDelayed({ photosRetryPending = false; loadPhotos(force = true) }, PHOTOS_RETRY_MS)
                    }
                }
                return@execute
            }
            val capable = try { node.canSend(key.id, key.group) } catch (_: Exception) { null }
            val withNames = loaded.map { item ->
                var named = PhotoModel.namedPhotos(listOf(item), title(), names).single()
                if (named.mine && named.recipientsTotal > 0) {
                    val members = try { node.recipients(named.id) } catch (_: Exception) { emptyList() }
                    named = named.copy(members = PhotoModel.namedMembers(members, names))
                }
                named
            }.sortedBy { it.createdMs }
            runOnUiThread {
                if (active && !isFinishing && !isDestroyed) {
                    val fresh = withNames.map { it.id }.toSet() - knownPhotoIds
                    knownPhotoIds = withNames.map { it.id }.toSet()
                    photos = withNames
                    itemCanSend = capable
                    photosRevision = revision
                    photoSendUnknown = false // the list is known again after a timed-out send (point 12)
                    val wasAtBottom = !scroll.canScrollVertically(1)
                    render()
                    // A new photo scrolls into view under the same at-bottom rule as a new text (point 1).
                    if (fresh.isNotEmpty() && wasAtBottom) scroll.post { scroll.scrollTo(0, history.height) }
                    visibleMessages()
                }
            }
            } catch (_: Exception) { /* the next poll tries again */ } finally {
                photosLoading.set(false)
            }
        }
        } catch (_: java.util.concurrent.RejectedExecutionException) {
            photosLoading.set(false)
        }
    }
    /** The node is older than the engine part of D-56: it knows neither `contact` in `network` nor `group_reach`. */
    private var olderNode = false
    /** The person left the group or was removed from it (E-66): its messages stay to read, nothing can be written. */
    private var notMember = false
    private var watching = 0
    private var atBottom = true
    /** Group (E-72): messages that arrived above messages that were there already, and which of them were on screen. */
    private var above = GroupChat.Earlier()
    /** The node is older than E-72 and refused `since`: pages are read without it. */
    private var sinceRefused = false
    /** A tap on "N earlier messages arrived above" goes page by page to the first of them. */
    private var seeking = false
    private val refresh = Runnable { read() }
    private val watch = Runnable { askReach() }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        NodeController.initialize(this)
        val group = intent.getStringExtra(GroupDetailActivity.EXTRA_GROUP)
        key = ChatKey(group ?: intent.getStringExtra(EXTRA_CONTACT).orEmpty(), group != null)
        if (key.id.isEmpty()) { finish(); return }
        // A search hit (0.3.23): open at its page; the message is marked once it is read. The extras are used
        // once only: a rebuilt screen (rotation, process death) must not repeat the jump.
        if (savedInstanceState == null) {
            highlightId = intent.getStringExtra(EXTRA_HIGHLIGHT_ID)
            highlightStart = intent.getIntExtra(EXTRA_HIGHLIGHT_START, 0)
            if (highlightId != null && highlightStart > 0) jumpToPage(highlightStart)
        }
        // What was open stays open when Android builds the screen again (night mode, text size), and so does what the
        // earlier messages are counted from.
        savedInstanceState?.getStringArrayList(OPENED)?.let { opened += it }
        savedInstanceState?.let { state ->
            above = GroupChat.Earlier(state.getString(EARLIER_SINCE), state.getStringArrayList(EARLIER_SEEN).orEmpty())
            // The reply being written survives the screen being built again (rotation), as the draft does.
            if (!key.group) state.getString(REPLY_TO)?.let { to ->
                replyTarget = ReplyTarget(to, state.getBoolean(REPLY_MINE),
                    state.getString(REPLY_AUTHOR).orEmpty(), state.getString(REPLY_PREVIEW).orEmpty())
            }
        }
        look = Look(this)
        header = ChatHeaderView(this, look)
        header.back.setOnClickListener { finish() }
        header.menu.setOnClickListener { menu() }
        history = LinearLayout(this).apply {
            id = R.id.group_chat_history
            orientation = LinearLayout.VERTICAL
            setPadding(look.px(14f), look.px(10f), look.px(14f), look.px(12f))
        }
        scroll = ScrollView(this).apply {
            isFillViewport = true
            addView(history, android.widget.FrameLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
            setOnScrollChangeListener { _, _, _, _, _ ->
                atBottom = !canScrollVertically(1)
                visibleMessages()
            }
            // When the keyboard comes up or the notes above the text field appear, the newest message stays in sight.
            // Not with fullScroll: that also moves the focus into the list, away from the text being typed.
            addOnLayoutChangeListener { _, _, top, _, bottom, _, oldTop, _, oldBottom ->
                if (bottom - top < oldBottom - oldTop && atBottom) post { scrollTo(0, history.height) }
            }
        }
        rows = ChatRows(history, look, ChatColors(this), actions, PhotoNodeHolder.node(),
            onOpenPhoto = { startActivity(Intent(this, PhotoFullActivity::class.java)
                .putExtra(PhotoFullActivity.EXTRA_ITEM, it.id).putExtra(PhotoFullActivity.EXTRA_NAME, it.peerName)
                .putExtra(PhotoFullActivity.EXTRA_MINE, it.mine)) },
            onRetryPhoto = { item -> photoWorker.execute {
                try { PhotoNodeHolder.node().retryPhoto(item.id) } catch (_: Exception) { }
                runOnUiThread { if (active) loadPhotos() }
            } })
        write = ChatWriteBar(this, look)
        write.photo.setOnClickListener { attach() }
        write.input.addTextChangedListener(object : TextWatcher {
            override fun beforeTextChanged(s: CharSequence?, start: Int, before: Int, after: Int) {}
            override fun onTextChanged(s: CharSequence?, start: Int, before: Int, after: Int) {}
            override fun afterTextChanged(s: Editable?) {
                val text = s.toString()
                AppUpdateWork.writingMessage = text.isNotEmpty()
                val size = GroupChat.utf8Bytes(text)
                write.length(when (GroupChat.counterMode(size)) {
                    GroupChat.CounterMode.HIDDEN -> ""
                    GroupChat.CounterMode.BYTES ->
                        getString(R.string.chat_screen_bytes, size, GroupChat.MAX_BYTES)
                    GroupChat.CounterMode.PARTS ->
                        getString(R.string.chat_screen_parts, GroupChat.partCount(text))
                    GroupChat.CounterMode.NEAR_LIMIT ->
                        getString(R.string.chat_screen_near_limit, GroupChat.partCount(text))
                    GroupChat.CounterMode.TOO_LONG ->
                        getString(R.string.chat_screen_too_long, size, GroupChat.MAX_BYTES)
                })
            }
        })
        write.send.setOnClickListener { send() }
        write.replyClose.setOnClickListener {
            replyTarget = null
            render()
        }
        write.enable(false)
        val root = LinearLayout(this).apply {
            id = R.id.group_chat_root
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(look.ground)
            addView(header, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
            addView(View(this@GroupChatActivity).apply { setBackgroundColor(look.line) },
                LinearLayout.LayoutParams(MATCH_PARENT, look.px(1f).coerceAtLeast(1)))
            returnNote = look.pageNote(this@GroupChatActivity).apply { visibility = View.GONE }
            addView(returnNote)
            val banner = LinearLayout(this@GroupChatActivity).apply {
                id = R.id.chat_safety_banner
                orientation = LinearLayout.HORIZONTAL
                gravity = Gravity.CENTER_VERTICAL
                background = look.internetRounded(look.waitTint)
                setPadding(look.px(16f), look.px(8f), look.px(8f), look.px(8f))
                visibility = View.GONE
                val words = look.internetRunning(look.ink).apply {
                    text = getString(R.string.chat_safety_code_unchecked)
                    isClickable = true
                    setOnClickListener { openSafetyCode() }
                }
                val check = look.internetTextButton(this@GroupChatActivity, getString(R.string.chat_safety_code_check), look.wait) {
                    openSafetyCode()
                }.apply { id = R.id.chat_safety_check }
                val close = look.internetTextButton(this@GroupChatActivity, getString(R.string.chat_safety_code_close), look.soft) {
                    SafetyCodeMarks.dismissChat(this@GroupChatActivity, key.id)
                    updateSafetyBanner()
                }.apply { id = R.id.chat_safety_close }
                addView(words, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f))
                addView(check, LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT))
                addView(close, LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT))
            }
            safetyBanner = banner
            addView(banner, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
            searchPanel = ChatSearchPanel(this@GroupChatActivity, look,
                scanChats = { listOf(SearchChat(key, ChatModel.name(key.id, title()))) },
                nameChats = { emptyList() },
                names = { names },
                ownId = { NodeController.publicIdentity.optString("id") },
                onChat = {},
                onMessage = { hit ->
                    searchPanel.close()
                    highlightId = hit.message.id
                    highlightStart = hit.message.pageStart
                    highlightArmed = false
                    highlightTriedNewer = false
                    highlightTriedOlder = false
                    jumpToPage(hit.message.pageStart)
                    opened.clear()
                    paging = false
                    seeking = false
                    read()
                },
                onClosed = { scroll.visibility = View.VISIBLE })
            addView(searchPanel, LinearLayout.LayoutParams(MATCH_PARENT, 0, 1f))
            addView(scroll, LinearLayout.LayoutParams(MATCH_PARENT, 0, 1f))
            addView(write, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        }
        setScreen(root, keyboard = true, bottomBar = { write.setBottomInset(it) })
        updateSafetyBanner()
        if (Build.VERSION.SDK_INT >= 33) {
            onBackInvokedDispatcher.registerOnBackInvokedCallback(
                android.window.OnBackInvokedDispatcher.PRIORITY_DEFAULT) { if (!closeSearchIfOpen()) finish() }
        }
        render()
    }

    // After onRestoreInstanceState, so an answer that already came clears the draft the text field just restored.
    override fun onPostCreate(savedInstanceState: Bundle?) {
        super.onPostCreate(savedInstanceState)
        if (!isFinishing) resumePost()
        // ::history stands for the screen being built; ::write would clash with the write() function below.
        if (!isFinishing && ::history.isInitialized) fillKeptReply()
    }

    /**
     * A notice reply that could not be sent (D-96): its text goes into the empty write box, and is then removed.
     * Asked on the way in, on every resume, and after every successful read — so it also fills when the identity
     * was not known yet at first. Never while a group post of this chat is waiting (that post already carries
     * the text; filling it in here would duplicate it), and never for a chat that was left.
     */
    private fun fillKeptReply() {
        if (notMember || write.input.text.isNotEmpty()) return
        if (key.group && NodeController.groupPostPending(key.id)) return
        val owner = NodeController.publicIdentity.optString("id")
        if (owner.isEmpty()) return
        // One synchronised take: reading and removing together, so a shown text is never also kept.
        // Entries are joined with new lines only here, when the box is filled.
        val taken = ReplyDrafts.take(this, owner, key)
        if (taken.isEmpty()) return
        val joined = taken.joinToString("\n") { it.text }
        val (filled, shown) = NoticeReply.fillForBox(write.input.text.toString(), joined)
        if (!shown) {
            ReplyDrafts.restore(this, owner, key, taken)
            return
        }
        try {
            write.input.setText(filled)
            write.input.setSelection(filled.length)
        } catch (_: Exception) {
            // The text could not go into the box after all: keep it again instead of losing it.
            ReplyDrafts.restore(this, owner, key, taken)
        }
    }

    override fun onResume() {
        super.onResume()
        if (::searchPanel.isInitialized) searchPanel.onHostResume()
        // Reply links and reactions changed (0.3.23): re-read this chat at once and silently — the event
        // itself never notifies, counts as unread, or moves the chat in the list.
        NodeController.chatExtrasListener = { changed, dropped ->
            runOnUiThread {
                if (active && changed == key && !key.group) {
                    // Reading again takes the dropped reaction back off the screen.
                    if (dropped) write.note(getString(R.string.chat_screen_reaction_failed), attention = true)
                    read()
                }
            }
        }
        active = true
        named = false
        updateSafetyBanner()
        fillKeptReply()
        loadNames(thenRead = true)
        askReach()
        loadPhotos()
        loadPages()
        maybeAskKeepRunning()
    }

    /**
     * E-147 (D-149): a new personal chat may be where adding the first person ended. The same one-tap
     * question as on the main screen; never in a group, over a dialog or while the network is off.
     */
    private fun maybeAskKeepRunning() {
        if (key.group) return
        val asked = KeepRunningAsk.asked(this)
        if (asked || !active || isFinishing || isDestroyed || !hasWindowFocus()) return
        val networkOn = NodeController.networkWanted(this)
        val addingPerson = AppUpdateWork.addingPerson
        val otherPage = addingPerson || KeepRunningAsk.otherPageInFront()
        KeepRunningAsk.maybeAsk(this, KeepRunningAsk.Conditions(
            contacts = 1,
            state = KeepRunning.read(this),
            askedBefore = asked,
            networkOn = networkOn,
            appInFront = active && !isFinishing && !isDestroyed,
            screen = if (otherPage) KeepRunningAsk.Screen.OTHER else KeepRunningAsk.Screen.CHAT,
            dialogInFront = !hasWindowFocus(),
            addingPerson = addingPerson,
        ))
    }

    private fun openSafetyCode() {
        startActivity(Intent(this, PersonActivity::class.java)
            .putExtra(PersonActivity.EXTRA_CONTACT, key.id)
            .putExtra(PersonActivity.EXTRA_NAME, title()))
    }

    private fun updateSafetyBanner() {
        val banner = safetyBanner ?: return
        val show = SafetyCodeMarks.chatLineVisible(
            SafetyCodeMarks.state(this, key.id), SafetyCodeMarks.chatDismissed(this, key.id), key.group)
        banner.visibility = if (show) View.VISIBLE else View.GONE
    }

    override fun onDestroy() {
        // Leaving the chat drops the reply being written (0.3.23); rotation keeps it (saved state above).
        if (isFinishing) replyTarget = null
        photoWorker.shutdownNow() // the closed chat's photo thread stops with it (point 12)
        stopWatchingViewer()
        pageWorker.shutdownNow()
        if (::look.isInitialized) linkSheets.dismiss()
        if (::searchPanel.isInitialized) searchPanel.dispose()
        super.onDestroy()
    }

    private fun closeSearchIfOpen(): Boolean =
        if (::searchPanel.isInitialized && searchPanel.isOpen()) { searchPanel.close(); true } else false

    @android.annotation.SuppressLint("GestureBackNavigation") // API 33+ uses the platform callback registered in onCreate.
    @Deprecated("Back before Android 13")
    override fun onBackPressed() {
        if (!closeSearchIfOpen()) finish()
    }

    override fun onPause() {
        NodeController.chatExtrasListener = null
        AppUpdateWork.writingMessage = false
        active = false
        // The search results are dropped while this screen is away; the typed query stays for the return.
        if (::searchPanel.isInitialized) searchPanel.onHostPause()
        if (::history.isInitialized) history.removeCallbacks(clearHighlight)
        highlightId = null
        highlightArmed = false
        ++reading
        ++watching
        ++naming
        paging = false
        seeking = false
        visibleEarlierIds = emptySet()
        if (ChatNotifications.focused == key) ChatNotifications.focused = null
        history.removeCallbacks(refresh)
        history.removeCallbacks(watch)
        super.onPause()
    }

    override fun onSaveInstanceState(outState: Bundle) {
        super.onSaveInstanceState(outState)
        outState.putStringArrayList(OPENED, ArrayList(opened))
        above.since?.let { outState.putString(EARLIER_SINCE, it) }
        outState.putStringArrayList(EARLIER_SEEN, ArrayList(above.seenIds))
        replyTarget?.let { target ->
            outState.putString(REPLY_TO, target.to)
            outState.putBoolean(REPLY_MINE, target.mine)
            outState.putString(REPLY_AUTHOR, target.author)
            outState.putString(REPLY_PREVIEW, target.preview)
        }
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (hasFocus) maybeAskKeepRunning()
        if (::scroll.isInitialized) visibleMessages()
    }

    // What is shown.

    private fun title(): String? = if (key.group) intent.getStringExtra("name")
        else ChatTitles.direct(names, key.id, intent.getStringExtra("name"))

    /**
     * The names the owner gave; with [thenRead] the page is read when they are there. When 16 requests already wait for
     * the worker, the page is read at once without them, and they are asked for again after the next read.
     */
    private fun loadNames(thenRead: Boolean) {
        val seq = ++naming
        try {
            GroupsScreen.loadPinned(this) { pinned ->
                runOnUiThread {
                    if (seq != naming || !active) return@runOnUiThread
                    if (pinned != null) { names = pinned.names; named = true }
                    render()
                    if (thenRead && key.group) loadReturnNote()
                    if (thenRead) read()
                }
            }
        } catch (_: java.util.concurrent.RejectedExecutionException) {
            if (thenRead) read()
        }
    }

    private fun loadReturnNote() {
        try {
            NodeController.submit("group_detail", JSONObject().put("group", key.id)) { reply ->
                val show = reply.optJSONObject("result")?.optJSONObject("show")
                val by = show?.opt("owner_returned_by") as? String
                runOnUiThread {
                    if (!active) return@runOnUiThread
                    returnNote.visibility = if (by == null) View.GONE else View.VISIBLE
                    if (by != null) returnNote.text = getString(R.string.group_return_note, names[by] ?: SavedMessages.shortId(by))
                }
            }
        } catch (_: java.util.concurrent.RejectedExecutionException) {
            // The next resume refreshes this optional notice.
        }
    }

    /** One + button: Photo and Page together while both can be sent; one alone launches at once. */
    private fun attach() {
        if (notMember) return
        val canPhoto = photoAvailable && !photoSending && !photoSendUnknown
        val canPage = pageAvailable
        when {
            canPhoto && canPage -> showChatMenu(write.photo, look, listOf(
                Triple(R.id.pages_menu_photo, R.string.pages_option_photo) { PhotoFlow.launch(this) },
                Triple(R.id.pages_menu_page, R.string.pages_option_page) { PageFlow.openEditor(this, key.id, key.group, title()) },
            ))
            canPhoto -> PhotoFlow.launch(this)
            canPage -> PageFlow.openEditor(this, key.id, key.group, title())
        }
    }

    private fun render() {
        val screen = ChatModel.build(ChatInput(
            internet = NodeController.internet,
            id = key.id, group = key.group, name = title(), me = NodeController.publicIdentity.optString("id"), names = names,
            page = page, running = NodeController.running, person = person, members = members, opened = opened,
            older = page?.older != null && previous.size < MOST_PAGES_BACK, newer = previous.isNotEmpty(), paging = paging,
            alone = intent.getBooleanExtra("alone", false), nowMs = System.currentTimeMillis(),
            times = ChatTimes(ZoneId.systemDefault(), Locale.getDefault(), DateFormat.is24HourFormat(this)),
            earlier = if (key.group) above.unseen else 0,
            holdHint = !getSharedPreferences(HINTS, MODE_PRIVATE).getBoolean(HELD, false),
            photos = PhotoModel.namedPhotos(photos, title(), names),
            photoUntilMs = photoUntilMs,
            pages = namedPages(),
            highlightedId = highlightId,
            replyTarget = if (key.group) null else replyTarget,
        ), texts)
        // Own photos carry this chat's name, never a raw id (point 5); the button follows the node's kind and node_ok (point 12).
        photoAvailable = PhotoModel.photoButtonVisible(itemCanSend) && !photoSending && !photoSendUnknown
        pageAvailable = pageCanSend?.let { "page" in it.kinds && it.nodeOk } == true
        PhotoButtons.show(write.photo, (photoAvailable || pageAvailable) && !notMember)
        val reason = itemCanSend?.takeIf { !it.nodeOk }?.nodeReason
        val reasonText = when (reason) {
            "queue_full" -> getString(R.string.photo_queue_full)
            "space_full" -> getString(R.string.photo_space_full)
            else -> null
        }
        if (reasonText != null && reasonText != photoReasonShown && write.input.text.isEmpty())
            write.note(reasonText, attention = true)
        // The line goes with its reason.
        else if (reasonText == null && photoReasonShown != null && write.status.text.toString() == photoReasonShown) write.note("")
        photoReasonShown = reasonText
        header.bind(screen.header)
        write.reply(screen.replyBar)
        if (write.input.hint?.toString() != screen.hint) write.input.hint = screen.hint
        rows.show(screen.items)
        // A sheet whose message was retracted (or paged away) closes with it; a failed page
        // read (page null) keeps it, because the message may still be there.
        linkSheets.messageId?.let { sheetFor ->
            if (sheetMessageGone(page, sheetFor)) linkSheets.dismiss()
        }
        unreadViews = rows.unread().filterValues { it !in marked }.toMutableMap()
        updateSafetyBanner()
    }

    private fun inView(view: View, visible: Rect): Boolean =
        view.isShown && view.getLocalVisibleRect(visible) &&
            visible.height() * 2 >= minOf(view.height, scroll.height)

    private fun sayBody(view: View?): View? = view?.let { (it as? ChatSayRow)?.body ?: it }

    /**
     * D-141: do not mark an entire page read just because it loaded, or suppress a new-message
     * alert while the owner is reading older history, in a dialog or on the lock screen.
     * Seeing the newest message on the latest page marks every incoming ID of the chat as read;
     * E-72's note about earlier messages above still follows what was actually on screen.
     */
    private fun visibleMessages() {
        val looking = active && hasWindowFocus() && page != null
        if (looking && start == 0 && !scroll.canScrollVertically(1)) ChatNotifications.focused = key
        else if (ChatNotifications.focused == key) ChatNotifications.focused = null
        if (!looking) return
        // Received photos on screen take the same unread mark (point 4).
        val seenPhotos = mutableSetOf<String>()
        fun collect(view: android.view.View) {
            if (view is PhotoBubbleRow) view.readCandidate()?.let { seenPhotos += it }
            if (view is android.view.ViewGroup) for (i in 0 until view.childCount) collect(view.getChildAt(i))
        }
        collect(history)
        if (seenPhotos.isNotEmpty()) NodeController.markPhotosRead(key, seenPhotos)
        val visible = Rect()
        val current = page
        val visibleEarlier = if (key.group && current != null) current.messages.filter { it.earlier && it.text != null }
            .mapNotNull { message ->
                val view = sayBody(rows.view("${message.author}:${message.id}"))
                if (view != null && inView(view, visible)) message.id else null
            } else emptyList()
        visibleEarlierIds = visibleEarlier.toSet()
        if (key.group && above.viewed(current, visibleEarlier)) render()
        val newest = current?.messages?.lastOrNull()
        val newestView = newest?.let { sayBody(rows.view("${it.author}:${it.id}")) }
        val latestPage = start == 0 && !paging
        val searchActive = (if (::searchPanel.isInitialized) searchPanel.isOpen() else false) || highlightId != null
        val pageIncoming = current?.incoming
        if (newest != null && newestView != null && pageIncoming != null && newest.id != wholeMarkedFor &&
            ChatReadRule.marksWholeChat(active, hasWindowFocus(), latestPage, inView(newestView, visible), searchActive)) {
            if (pageIncoming.isEmpty()) {
                wholeMarkedFor = newest.id
                marked += current.messages.map { it.id }
                unreadViews.clear()
                return
            }
            if (NodeController.markRead(key, pageIncoming.toSet(), retained = pageIncoming)) {
                wholeMarkedFor = newest.id
                marked += pageIncoming
                marked += current.messages.map { it.id }
                unreadViews.clear()
            }
            return
        }
        if (unreadViews.isEmpty()) return
        val viewed = unreadViews.filterKeys { body -> inView(body, visible) }
        if (viewed.isNotEmpty() && NodeController.markRead(key, viewed.values.toSet())) {
            marked += viewed.values
            unreadViews.keys.removeAll(viewed.keys)
            if (key.group && above.viewed(page, viewed.values)) render()
        }
    }

    private fun read() {
        if (!active) return
        history.removeCallbacks(refresh)
        // The picture tests' made-up page (0.3.23): shown as read, on the same refresh as a real page.
        picturePage?.let { fake ->
            page = fake
            write.enable(!writing && !notMember)
            render()
            visibleMessages()
            history.postDelayed(refresh, READ_MS)
            return
        }
        val seq = ++reading
        val since = if (key.group && !sinceRefused) above.since else null
        readPage(start, since) { reply, newer ->
            runOnUiThread {
                if (seq != reading || !active) return@runOnUiThread
                paging = false
                if (!reply.optBoolean("ok") && since != null && ChatModel.olderNode(reply)) {
                    // A node from before E-72 does not know `since`: read again without it, and say nothing about
                    // earlier messages.
                    sinceRefused = true
                    read()
                    return@runOnUiThread
                }
                if (!reply.optBoolean("ok")) {
                    // A searched-for message whose chat is gone (deleted since the search) is told plainly.
                    val goneChat = highlightId != null && "Contact unavailable" in reply.optString("error")
                    if (goneChat) {
                        highlightId = null
                        highlightArmed = false
                        android.widget.Toast.makeText(this, R.string.chat_search_gone, android.widget.Toast.LENGTH_LONG).show()
                    }
                    // The page goes, as before; what was open stays open for when it is back (a busy worker is brief).
                    page = null
                    render()
                    visibleMessages()
                    write.enable(false)
                    readFailed = true
                    write.note(if (goneChat) getString(R.string.chat_search_gone)
                        else reply.optString("error", "Conversation unavailable"), attention = true)
                    history.postDelayed(refresh, READ_MS)
                    return@runOnUiThread
                }
                val next = GroupChat.page(reply.getJSONObject("result"), start)
                if (key.group && !sinceRefused) above.read(next, visibleEarlierIds)
                if (readFailed) {
                    readFailed = false
                    write.note("")
                }
                write.enable(!writing && !notMember)
                if (notMember) write.note(getString(R.string.group_actions_chat_left))
                val follow = page == null || !scroll.canScrollVertically(1)
                val changed = page != next
                photoUntilMs = newer?.let { GroupChat.photoBorder(it) } ?: Long.MAX_VALUE
                page = next
                // Opening the newest page clears photo unread marks, also for a received photo on an older page.
                if (start == 0) NodeController.markChatPhotosRead(key)
                opened.retainAll(next.messages.map { it.id }.toSet())
                render()
                loadPhotos()
                loadPages()
                // After a successful read (and every later one): a kept reply text whose identity was not
                // known at first, or that arrived while this chat was open, fills the still-empty box.
                fillKeptReply()
                if (!named) loadNames(thenRead = false)
                if (changed) {
                    scroll.post {
                        if (seq != reading || !active) return@post
                        if (follow) scroll.scrollTo(0, history.height)
                        if (seeking) seekEarlier()
                        seekHighlight(next)
                        visibleMessages()
                    }
                } else {
                    if (seeking) seekEarlier()
                    seekHighlight(next)
                    visibleMessages()
                }
                history.postDelayed(refresh, READ_MS)
            }
        }
    }

    /**
     * The page at [at], and with an older one the next newer page, of which only the time of its photo border is used:
     * it is not shown, counted, marked or searched. Either read failing fails both.
     */
    private fun readPage(at: Int, since: String?, done: (JSONObject, GroupChat.Page?) -> Unit) {
        NodeController.readChat(key, at, since) { reply ->
            val newerAt = GroupChat.newerStart(at)
            if (newerAt == null || !reply.optBoolean("ok")) done(reply, null)
            else NodeController.readChat(key, newerAt) { newer ->
                if (newer.optBoolean("ok")) done(reply, GroupChat.page(newer.getJSONObject("result"), newerAt))
                else done(newer, null)
            }
        }
    }

    /**
     * After a tap on "N earlier messages arrived above": the first of them that was not on screen yet, on this page or,
     * page by page, on an older one. Every one of them stands above the newest message, where the note is.
     */
    private fun seekEarlier() {
        val first = above.next(page)
        val row = first?.let { rows.view("${it.author}:${it.id}") }
        when {
            row != null -> {
                seeking = false
                row.post { row.requestRectangleOnScreen(Rect(0, 0, row.width, row.height), false) }
            }
            above.unseen > 0 && page?.older != null && previous.size < MOST_PAGES_BACK -> turn(older = true)
            else -> seeking = false
        }
    }

    /**
     * Opens at the page a search hit was read on (0.3.23), with the newer pages behind it, as paging there by
     * hand would leave them.
     */
    private fun jumpToPage(pageStart: Int) {
        visibleEarlierIds = emptySet()
        previous.clear()
        var step = 0
        while (step < pageStart && previous.size < MOST_PAGES_BACK) {
            previous.addLast(step)
            step += SEARCH_PAGE
        }
        start = pageStart
    }

    /**
     * A message a search led here to, marked for a few seconds and announced (0.3.23). Pages shift while a chat
     * is read, so when it is not on this page the neighbouring pages are tried — one newer, then one older —
     * before the message is called gone.
     */
    private fun seekHighlight(loaded: GroupChat.Page) {
        val id = highlightId ?: return
        val message = loaded.messages.firstOrNull { it.id == id }
        if (highlightArmed && message == null) return // already found: a page turned to by hand changes nothing
        val (move, nextStart) = highlightNextStart(highlightStart, message != null, highlightTriedOlder,
            highlightTriedNewer, loaded.older != null && previous.size < MOST_PAGES_BACK, SEARCH_PAGE,
            foundEarlier = highlightArmed)
        when (move) {
            HighlightMove.FOUND_HERE -> {
                if (highlightArmed) return
                highlightArmed = true
                val row = rows.view("${message!!.author}:${message.id}")
                row?.post {
                    row.requestRectangleOnScreen(Rect(0, 0, row.width, row.height), false)
                    val author = if (message.author == NodeController.publicIdentity.optString("id"))
                        getString(R.string.group_chat_author) else ChatModel.name(message.author, names[message.author])
                    row.announceForAccessibility(getString(R.string.chat_search_found_message,
                        listOfNotNull(author.takeIf { it.isNotEmpty() }, message.text).joinToString(": ")))
                }
                history.postDelayed(clearHighlight, HIGHLIGHT_MS)
            }
            HighlightMove.TRY_NEWER -> {
                highlightTriedNewer = true
                jumpToPage(nextStart!!)
                read()
            }
            HighlightMove.TRY_OLDER -> {
                highlightTriedOlder = true
                jumpToPage(nextStart!!)
                read()
            }
            HighlightMove.GONE -> {
                highlightId = null
                highlightArmed = false
                history.removeCallbacks(clearHighlight)
                android.widget.Toast.makeText(this, R.string.chat_search_gone, android.widget.Toast.LENGTH_LONG).show()
                write.note(getString(R.string.chat_search_gone), attention = true)
            }
        }
    }

    /** Another page, older or newer; what was open closes. A turn by hand ends the search for a hit at once, with no note. */
    private fun turn(older: Boolean) {
        highlightId = null
        highlightStart = 0
        highlightArmed = false
        highlightTriedNewer = false
        highlightTriedOlder = false
        history.removeCallbacks(clearHighlight)
        if (older) {
            val next = page?.older ?: return
            previous.addLast(start)
            start = next
        } else {
            start = previous.removeLastOrNull() ?: 0
        }
        visibleEarlierIds = emptySet()
        paging = true
        opened.clear()
        render()
        read()
    }

    /**
     * The path to the person, or the members in reach, while the chat is in front. Asked with `contact`, the node
     * looks for this one person (D-56); an older node refuses the field, and then only what it knows is shown, without
     * making it look for anybody. A group asks `group_reach`, which an older node does not know either.
     */
    private fun askReach() {
        if (!active) return
        history.removeCallbacks(watch)
        if (key.group && olderNode) return
        val seq = ++watching
        val done: (JSONObject) -> Unit = { reply ->
            runOnUiThread {
                if (seq != watching || !active) return@runOnUiThread
                val result = reply.optJSONObject("result")
                if (reply.optBoolean("ok") && result != null) {
                    if (key.group) members = ChatGroupReach.parse(result) else person = ChatPersonReach.parse(result, key.id)
                    if (key.group && notMember) {
                        // A member again (invited back): writing opens again.
                        notMember = false
                        write.input.isEnabled = true
                        write.enable(!writing && page != null)
                        write.note("")
                    }
                    if (key.group && !writing) showNumberCheck(result.optBoolean("checking_numbers"))
                } else if (key.group && ChatModel.groupRefused(reply)) {
                    members = null
                    // "not a member of this group": the person left or was removed. Writing ends here; reading does not.
                    val left = "not a member" in reply.optString("error").lowercase()
                    if (left != notMember) {
                        notMember = left
                        write.input.isEnabled = !left
                        write.enable(!writing && !left && page != null)
                        write.note(if (left) getString(R.string.group_actions_chat_left) else "")
                    }
                } else if (ChatModel.olderNode(reply) && !olderNode) {
                    olderNode = true
                    if (!key.group) { history.post(watch); return@runOnUiThread }
                } else if (!NodeController.running) {
                    person = null
                    members = null
                }
                render()
                if (!key.group || !olderNode) history.postDelayed(watch, REACH_MS)
            }
        }
        when {
            key.group -> NodeController.ask("group_reach", JSONObject().put("group", key.id), done)
            olderNode -> NodeController.askAll("network", JSONObject(), "people", done)
            else -> NodeController.ask("network", JSONObject().put("contact", key.id).put("watching", true), done)
        }
    }

    // What the owner does.

    private val actions = object : ChatActions {
        override fun toggle(id: String) {
            val opening = opened.add(id)
            if (!opening) opened.remove(id)
            render()
            if (opening) {
                val trace = page?.messages?.firstOrNull { it.id == id }?.let { message -> rows.view("trace:${message.author}:${message.id}") }
                trace?.post { trace.requestRectangleOnScreen(Rect(0, 0, trace.width, trace.height), false) }
            }
        }

        override fun report(about: String, id: String) {
            val text = page?.messages?.firstOrNull { it.id == id && it.author != NodeController.publicIdentity.optString("id") }?.text ?: return
            TermsDialogs(this@GroupChatActivity).report(about, text)
        }

        override fun held() {
            val hints = getSharedPreferences(HINTS, MODE_PRIVATE)
            if (hints.getBoolean(HELD, false)) return
            hints.edit().putBoolean(HELD, true).apply()
            // Posted: a menu also closes when its row leaves the list, in the middle of a render.
            scroll.post { if (!isFinishing && !isDestroyed) render() }
        }

        override fun copy(text: String) {
            getSystemService(ClipboardManager::class.java)
                .setPrimaryClip(ClipData.newPlainText(getString(R.string.chat_screen_copy_label), text))
            // From Android 13 on, Android itself says that something was copied.
            if (Build.VERSION.SDK_INT <= Build.VERSION_CODES.S_V2) Toast.makeText(this@GroupChatActivity, R.string.chat_screen_copied, Toast.LENGTH_SHORT).show()
        }

        override fun openLinks(id: String, links: List<LinkText.Link>) {
            if (links.isEmpty() || linkSheets.showing()) return
            if (links.size == 1) routeLink(id, links.single())
            else linkSheets.choose(this@GroupChatActivity, id, links) { routeLink(id, it) }
        }

        override fun retract(id: String) {
            page?.messages?.firstOrNull { it.id == id && it.canRetract }?.let { confirmRetract(it) }
        }

        override fun page(older: Boolean) {
            // Another page that was asked for is still being read: the buttons show that they wait. The 3-second
            // refresh does not hold a page back; the new read takes its place.
            if (paging) return
            seeking = false
            turn(older)
        }

        override fun earlier() {
            if (paging) return
            seeking = true
            seekEarlier()
        }

        override fun reply(id: String, mine: Boolean) {
            if (key.group) return
            val message = rowMessage(id, mine)?.takeIf { it.text != null } ?: return
            val author = if (mine) getString(R.string.group_chat_author)
                else ChatModel.name(key.id, title())
            replyTarget = ReplyTarget(message.id, mine, author, message.text.orEmpty())
            render()
            write.input.requestFocus()
        }

        override fun react(id: String, mine: Boolean, emoji: Int) = setReaction(id, mine, emoji)

        override fun reactions(id: String, mine: Boolean) {
            val message = rowMessage(id, mine) ?: return
            val details = ChatModel.reactionDetails(message.reactions,
                ChatModel.name(key.id, title()), texts)
            if (details.isEmpty()) return
            // A full-screen safe dialog (SafeDialog.kt): its buttons stay on the screen at 200 % text
            // and in landscape, where an AlertDialog's would be pushed off.
            val buttons = mutableListOf<SafeButton>()
            buttons += SafeButton(android.app.Dialog.BUTTON_NEGATIVE, getString(android.R.string.cancel))
            // One button, "Remove mine", when the owner reacted.
            if ((message.reactions?.own ?: 0) != 0) {
                buttons += SafeButton(android.app.Dialog.BUTTON_POSITIVE,
                    getString(R.string.chat_screen_remove_mine)) { setReaction(id, mine, 0) }
            }
            safeDialog(getString(R.string.chat_screen_reactions), listOf(safeText(details)), buttons).show()
        }

        override fun goOriginal(to: String, mine: Boolean) = jumpToOriginal(to, mine)

        override fun openPage(id: String) {
            val item = pageById(id) ?: return
            pageWorker.execute {
                val read = try { PageNodeHolder.node().read(item.pageKey, item.label) } catch (_: Exception) { null }
                val error = PageNodeHolder.node().lastError()
                runOnUiThread {
                    if (isFinishing || isDestroyed) return@runOnUiThread
                    if (read == null || !read.present) {
                        Toast.makeText(this@GroupChatActivity, PageModel.errorText(error ?: "page_not_found", ResourcePageTexts(resources)), Toast.LENGTH_LONG).show()
                    } else {
                        viewerPageId = item.id
                        viewerItem = item
                        startWatchingViewer(read)
                        PageFlow.openViewer(this@GroupChatActivity, item, read)
                    }
                }
            }
        }

        override fun reportPage(id: String) { pageById(id)?.let { reportPageItem(it) } }

        override fun blockPage(id: String) { pageById(id)?.let { blockPageItem(it) } }

        override fun deletePage(id: String) { pageById(id)?.let { deletePageItem(it) } }
    }

    /** The viewer actions work on the item the viewer was opened with, also for a page opened through a page link. */
    private fun reportPageItem(item: PageItem) {
        pageWorker.execute {
            val report = try { PageNodeHolder.node().reportText(item.pageKey, item.label) } catch (_: Exception) { null }
            val error = PageNodeHolder.node().lastError()
            runOnUiThread {
                if (isFinishing || isDestroyed) return@runOnUiThread
                if (report == null) {
                    Toast.makeText(this@GroupChatActivity, PageModel.errorText(error ?: "page_not_found", ResourcePageTexts(resources)), Toast.LENGTH_LONG).show()
                } else {
                    val sender = if (item.mine) null else item.peerName.ifBlank { title() }
                    PageDialogs.report(this@GroupChatActivity, item, report.text, sender)
                }
            }
        }
    }

    private fun blockPageItem(item: PageItem) {
        val senderId = item.authorId.ifEmpty { key.id }
        val senderName = if (item.mine) null else item.peerName.ifBlank { if (key.group) ChatModel.name(senderId, names[senderId]) else title() }
        val contact = !key.group || names.containsKey(senderId)
        PageDialogs.block(this@GroupChatActivity, item, senderName, contact, senderId) {
            loadPages(force = true)
            if (!key.group) read()
        }
    }

    private fun deletePageItem(item: PageItem) {
        PageDialogs.confirmDelete(this@GroupChatActivity, item) {
            loadPages(force = true)
            read()
        }
    }

    private fun passOnPage(item: PageItem) {
        PageDialogs.passTargets(this) { targets ->
            PageDialogs.choosePassOn(this, targets) { target ->
                pageWorker.execute {
                    val ok = try { PageNodeHolder.node().send(item.pageKey, item.label, target.id, target.group) } catch (_: Exception) { false }
                    val error = PageNodeHolder.node().lastError()
                    runOnUiThread {
                        if (isFinishing || isDestroyed) return@runOnUiThread
                        if (ok) {
                            Toast.makeText(this@GroupChatActivity, R.string.pages_pass_on_done, Toast.LENGTH_SHORT).show()
                            val intent = Intent(this@GroupChatActivity, GroupChatActivity::class.java)
                                .putExtra(if (target.group) "group" else EXTRA_CONTACT, target.id)
                                .putExtra("name", target.name)
                            startActivity(intent)
                        } else {
                            Toast.makeText(this@GroupChatActivity, PageModel.errorText(error, ResourcePageTexts(resources)), Toast.LENGTH_LONG).show()
                        }
                    }
                }
            }
        }
    }

    /** Sets (or removes, emoji 0) the owner's reaction on one message of this chat (0.3.23). */
    private fun rowMessage(id: String, mine: Boolean) =
        ChatModel.rowMessage(page, id, mine, NodeController.publicIdentity.optString("id"))

    private fun setReaction(id: String, mine: Boolean, emoji: Int) {
        if (key.group) return
        val message = rowMessage(id, mine) ?: return
        picturePage?.let { fake ->
            val peer = message.reactions?.peer ?: 0
            picturePage = fake.copy(messages = fake.messages.map { row ->
                if (row === message) row.copy(reactions = GroupChat.Reactions(emoji, peer, emoji != 0)) else row
            })
            page = picturePage
            render()
            return
        }
        try {
            NodeController.submit("reaction_set", JSONObject()
                .put("contact", key.id).put("message_id", id)
                .put("mine", mine)
                .put("emoji", emoji)) { answer ->
                runOnUiThread {
                    if (isDestroyed || isFinishing) return@runOnUiThread
                    if (answer.optBoolean("ok")) read()
                    else {
                        val error = answer.optString("error")
                        write.note(ChatModel.reactionRefused(error, texts),
                            attention = true)
                    }
                }
            }
        } catch (_: java.util.concurrent.RejectedExecutionException) {
            write.note(getString(R.string.chat_screen_busy), attention = true)
        }
    }

    /**
     * A tap on a quote (0.3.23): the node returns the page that holds the original; this chat loads that
     * page, scrolls to it and marks it briefly, as a search hit does. Not found: the words say so.
     */
    private fun jumpToOriginal(to: String, mine: Boolean) {
        if (key.group) return
        picturePage?.let { fake ->
            highlightId = to
            highlightStart = 0
            highlightArmed = false
            highlightTriedNewer = false
            highlightTriedOlder = false
            page = fake
            render()
            scroll.post { if (active) seekHighlight(fake) }
            return
        }
        NodeController.readMessagePage(key, to, mine) { answer ->
            runOnUiThread {
                if (!active || isDestroyed || isFinishing) return@runOnUiThread
                val result = answer.optJSONObject("result")
                val loaded = if (answer.optBoolean("ok") && result != null) runCatching {
                    val at = result.optInt("start", 0).coerceAtLeast(0)
                    at to GroupChat.page(result, at)
                }.getOrNull() else null
                if (loaded == null) {
                    Toast.makeText(this, R.string.chat_screen_message_gone, Toast.LENGTH_LONG).show()
                    return@runOnUiThread
                }
                val (at, loadedPage) = loaded
                // A read already under way for the old page must not land afterwards and replace this
                // one: cancel it (its reply then fails the sequence check) and restart the refresh.
                ++reading
                paging = false
                history.removeCallbacks(refresh)
                jumpToPage(at)
                page = loadedPage
                history.removeCallbacks(clearHighlight)
                highlightId = to
                // The neighbouring pages are worked out from the page the original was read on, as for a search hit.
                highlightStart = at
                seeking = false
                highlightArmed = false
                highlightTriedNewer = false
                highlightTriedOlder = false
                opened.clear()
                render()
                history.postDelayed(refresh, READ_MS)
                scroll.post { if (active) seekHighlight(loadedPage) }
            }
        }
    }

    /**
     * One tapped link (design B): a Pathweft invite goes to the invite page in memory only, never
     * to a browser and with no sheet (the page is its own check; a refused one says bad there).
     * Every other link waits for **Open** on its sheet. Nothing is logged.
     */
    private fun routeLink(id: String, link: LinkText.Link) {
        if (isFinishing || isDestroyed) return
        if (link.invite) openInviteLink(InviteLink.parse(link.url))
        else linkSheets.show(this, id, link)
    }

    /** Search in this chat only (0.3.23): the panel takes the place of the messages while it is open. */
    private fun openSearch() {
        scroll.visibility = View.GONE
        searchPanel.open()
    }

    private fun menu() {
        // Mute or Unmute, from the ⋮ menu only (D-99): Mute then Delete chat for a person, Group details then
        // Mute for a group; hidden in a group the person left, where nothing new can arrive.
        val owner = NodeController.publicIdentity.optString("id")
        val muted = owner.isNotEmpty() && MutedChatsStore.isMuted(this, owner, key)
        val mute = Triple(R.id.chat_mute, if (muted) R.string.chat_screen_unmute else R.string.chat_screen_mute) {
            setMuted(!muted)
        }
        val search = Triple(R.id.chat_search, R.string.chat_search_in_chat) { openSearch() }
        val entries = if (key.group) {
            val details = Triple(R.id.chat_group_details, R.string.chat_screen_group_details) {
                startActivity(Intent(this, GroupDetailActivity::class.java)
                    .putExtra(GroupDetailActivity.EXTRA_GROUP, key.id).addFlags(Intent.FLAG_ACTIVITY_CLEAR_TOP))
            }
            if (notMember) listOf(search, details) else listOf(search, details, mute)
        } else listOf(search, mute, Triple(R.id.chat_delete, R.string.chat_delete) { confirmDelete() })
        showChatMenu(header.menu, look, entries)
    }

    /** Mute or unmute this chat on the worker; a failed save says so and changes nothing. */
    private fun setMuted(on: Boolean) {
        NodeController.setMuted(key, on) { saved ->
            runOnUiThread {
                // A failed save is told even when this screen was closed at once.
                if (!saved) {
                    Toast.makeText(applicationContext, R.string.settings_not_saved, Toast.LENGTH_LONG).show()
                    return@runOnUiThread
                }
                if (isDestroyed || isFinishing) return@runOnUiThread
                Toast.makeText(this,
                    if (on) R.string.chat_screen_muted_done else R.string.chat_screen_unmuted_done,
                    Toast.LENGTH_SHORT).show()
            }
        }
    }

    private fun send() {
        val text = write.input.text.toString()
        val problem = GroupChat.textProblem(text)
        if (problem != null) write.input.error = problem
        else if (key.group) write(JSONObject().put("command", "group_send").put("text", text), text)
        else {
            sentReplyTarget = replyTarget
            write(GroupChat.personalRequest(key.id, text, replyTarget), text)
        }
    }

    private fun confirmDelete() {
        AlertDialog.Builder(this).setTitle(R.string.chat_delete_confirm)
            .setMessage(getString(R.string.chat_delete_note, ChatModel.name(key.id, title())))
            .setNegativeButton(android.R.string.cancel, null)
            .setPositiveButton(R.string.chat_delete) { _, _ ->
                try {
                    NodeController.submit("personal_forget", JSONObject().put("contact", key.id)) { reply ->
                        runOnUiThread {
                            if (isDestroyed || isFinishing) return@runOnUiThread
                            if (reply.optBoolean("ok")) finish()
                            else write.note(reply.optString("error", "Could not delete the chat"), attention = true)
                        }
                    }
                } catch (_: java.util.concurrent.RejectedExecutionException) {
                    // 16 requests already wait for the worker: nothing was deleted.
                    write.note(getString(R.string.chat_screen_busy), attention = true)
                }
            }.show()
    }

    private fun confirmRetract(message: GroupChat.Message) {
        if (writing) return
        AlertDialog.Builder(this)
            .setTitle(R.string.group_chat_retract_confirm)
            .setMessage("${message.text}\n\n${getString(R.string.group_chat_retract_note)}")
            .setNegativeButton(android.R.string.cancel, null)
            .setPositiveButton(R.string.group_chat_retract) { _, _ ->
                write(JSONObject().put("command", "group_retract").put("target_msg_id", message.id), null)
            }.show()
    }

    private fun write(request: JSONObject, draft: String?) {
        if (writing) return
        writing = true
        write.enable(false)
        val complete = completion(draft)
        try {
            if (key.group) NodeController.submitGroupPost(request.put("group", key.id), draft, {
                if (!isDestroyed && !isFinishing) showNumberCheck(true)
            }, complete)
            else NodeController.submit("queue", request, complete)
        } catch (_: java.util.concurrent.RejectedExecutionException) {
            complete(JSONObject().put("ok", false).put("error", "Network busy. Try sending again."))
        }
    }

    /** Android built this screen again while a post of this group waited for the number check: wait with it. */
    private fun resumePost() {
        if (!key.group) return
        val waiting = NodeController.resumeGroupPost(key.id, {
            if (!isDestroyed && !isFinishing) showNumberCheck(true)
        }) { draft -> completion(draft) }
        if (waiting) {
            writing = true
            write.enable(false)
        }
    }

    /** A pathweft page link tapped in the viewer: open it if this phone has it, otherwise say so. */
    private fun openPageLink(raw: String) {
        val link = PageModel.parsePageLink(raw) ?: return
        pageWorker.execute {
            val read = try { PageNodeHolder.node().read(link.pageKey, link.label) } catch (_: Exception) { null }
            runOnUiThread {
                if (isFinishing || isDestroyed) return@runOnUiThread
                if (read == null || !read.present) {
                    Toast.makeText(this@GroupChatActivity, R.string.pages_dont_have, Toast.LENGTH_LONG).show()
                } else {
                    val item = PageModel.enrich(listOf(PageItem(
                        id = "link:${link.pageKey}/${link.label}", pageKey = link.pageKey, label = link.label,
                        version = read.version, gone = read.gone, mine = false, authorId = "", peerName = "",
                        title = read.title, name = read.name, publishMs = read.publishMs, endMs = read.endMs,
                        size = read.size, own = read.own, claim = read.claim, claimContact = read.claimContact,
                        conflict = read.conflict, blocked = read.blocked,
                        state = "received", createdMs = read.publishMs,
                    )), key.id, key.group, title(), names, NodeController.publicIdentity.optString("id")).single()
                    viewerPageId = item.id
                    viewerItem = item
                    startWatchingViewer(read)
                    PageFlow.openViewer(this@GroupChatActivity, item, read)
                }
            }
        }
    }

    private fun newVersionPage(item: PageItem) {
        pageWorker.execute {
            val node = PageNodeHolder.node()
            val read = try { node.read(item.pageKey, item.label) } catch (_: Exception) { null }
            val error = node.lastError()
            val shared = try {
                node.ownPages()?.firstOrNull { it.pageKey == item.pageKey && it.label == item.label }?.shared ?: item.shared
            } catch (_: Exception) { item.shared }
            runOnUiThread {
                if (isFinishing || isDestroyed) return@runOnUiThread
                if (read == null || !read.present) {
                    Toast.makeText(this@GroupChatActivity, PageModel.errorText(error ?: "page_not_found", ResourcePageTexts(resources)), Toast.LENGTH_LONG).show()
                    return@runOnUiThread
                }
                startActivityForResult(Intent(this@GroupChatActivity, PageEditorActivity::class.java)
                    .putExtra(PageEditorActivity.EXTRA_NEW_VERSION, true)
                    .putExtra(PageEditorActivity.EXTRA_EXISTING_PAGE_KEY, item.pageKey)
                    .putExtra(PageEditorActivity.EXTRA_EXISTING_LABEL, item.label)
                    .putExtra(PageEditorActivity.EXTRA_EXISTING_TITLE, read.title)
                    .putExtra(PageEditorActivity.EXTRA_EXISTING_NAME, read.name)
                    .putExtra(PageEditorActivity.EXTRA_EXISTING_SHARED, shared)
                    .putExtra(PageEditorActivity.EXTRA_EXISTING_HTML, String(read.html ?: ByteArray(0), Charsets.UTF_8))
                    .putExtra(PageEditorActivity.EXTRA_CHAT_NAME, title()), PageFlow.REQUEST_EDITOR)
            }
        }
    }

    /** Publish for all contacts or stop publishing an own live page from the viewer's menu (E-148 V). */
    private fun sharePage(item: PageItem, on: Boolean) {
        pageWorker.execute {
            val node = PageNodeHolder.node()
            val result = try { node.share(item.label, on) } catch (_: Exception) { null }
            val error = node.lastError()
            runOnUiThread {
                if (isFinishing || isDestroyed) return@runOnUiThread
                if (result != null) {
                    loadPages(force = true)
                } else {
                    Toast.makeText(this@GroupChatActivity, PageModel.errorText(error, ResourcePageTexts(resources)),
                        Toast.LENGTH_LONG).show()
                }
            }
        }
    }

    private fun confirmTakeDown(item: PageItem) {
        AlertDialog.Builder(this)
            .setTitle(R.string.pages_take_down_title)
            .setMessage(R.string.pages_take_down_body)
            .setNegativeButton(R.string.pages_cancel, null)
            .setPositiveButton(R.string.pages_take_down) { _, _ -> takeDownNow(item) }
            .show()
    }

    /** Take down, or repeat it for the chats that did not get the notice (the engine keeps the same notice version). */
    private fun takeDownNow(item: PageItem) {
        pageWorker.execute {
            val result = try { PageNodeHolder.node().takeDown(item.label) } catch (_: Exception) { null }
            val error = PageNodeHolder.node().lastError()
            runOnUiThread {
                if (isFinishing || isDestroyed) return@runOnUiThread
                if (result != null) {
                    loadPages(force = true)
                    read()
                    if (result.failed.isNotEmpty()) {
                        val names = HashMap<String, String>()
                        title()?.takeIf { it.isNotBlank() }?.let { names[key.id] = it }
                        PageDialogs.notSentDialog(this, result.failed, names,
                            onTryAgain = { takeDownNow(item) })
                    }
                } else {
                    Toast.makeText(this@GroupChatActivity, PageModel.errorText(error, ResourcePageTexts(resources)), Toast.LENGTH_LONG).show()
                }
            }
        }
    }

    // Photos (P6): the picker answer opens the full-screen send page; the sending happens here, off the main thread.
    @Deprecated("Plain Activity result API; this app has no AndroidX dependency.")
    override fun onActivityResult(code: Int, resultCode: Int, data: Intent?) {
        @Suppress("DEPRECATION") super.onActivityResult(code, resultCode, data)
        if (code == PageFlow.REQUEST_EDITOR) {
            if (resultCode == RESULT_OK) { loadPages(force = true); read() }
            return
        }
        if (code == PageFlow.REQUEST_VIEWER) {
            stopWatchingViewer()
            val action = data?.getStringExtra(PageViewerActivity.EXTRA_RESULT_ACTION)
            val id = viewerPageId
            val stored = viewerItem
            viewerPageId = null
            viewerItem = null
            val item = stored ?: id?.let { pageById(it) }
            if (action == PageViewerActivity.ACTION_OPEN_LINK) {
                data?.getStringExtra(PageViewerActivity.EXTRA_LINK)?.let { openPageLink(it) }
                return
            }
            if (item != null && action != null) when (action) {
                PageViewerActivity.ACTION_REPORT -> reportPageItem(item)
                PageViewerActivity.ACTION_BLOCK -> blockPageItem(item)
                PageViewerActivity.ACTION_DELETE -> deletePageItem(item)
                PageViewerActivity.ACTION_PASS_ON -> passOnPage(item)
                PageViewerActivity.ACTION_NEW_VERSION -> newVersionPage(item)
                PageViewerActivity.ACTION_TAKE_DOWN -> confirmTakeDown(item)
                PageViewerActivity.ACTION_SHARE -> sharePage(item, true)
                PageViewerActivity.ACTION_UNSHARE -> sharePage(item, false)
            }
            return
        }
        val node = PhotoNodeHolder.node()
        fun sendPrepared(result: PhotoSendResult) {
            if (photoSending || photoSendUnknown) return
            val prepared = result.photo
            val caption = result.caption
            photoSending = true
            render()
            photoWorker.execute {
                val id = try {
                    node.sendPhoto(key.id, key.group, "photo", prepared.thumbnailBytes, prepared.photoBytes,
                        prepared.width, prepared.height, caption = caption.ifEmpty { null })
                } catch (_: Exception) { null }
                if (id != null) NodeController.recordOwnPhoto(key, id, "photo", caption)
                val timedOut = id == null && node.lastError() == "item_timeout"
                runOnUiThread {
                    photoSending = false
                    if (!isFinishing && !isDestroyed) {
                        if (id == null) write.note(
                            PhotoModel.errorText(node.lastError(), ResourcePhotoTexts(resources)), attention = true)
                        // Timed out: the photo may be saved after all; no second send until the list says (point 12).
                        photoSendUnknown = timedOut
                        loadPhotos(force = true)
                    }
                }
            }
        }
        if (PhotoFlow.onPickResult(this, code, resultCode, data,
                peerName = title() ?: ChatModel.name(key.id, null),
                nearby = itemCanSend?.let { if (key.group) it.membersNearby > 0 else it.nearby } == true,
                internetNet = PhotoModel.netMode(NodeController.internet))) return
        if (code == PhotoFlow.REQUEST_SEND) {
            PhotoFlow.takeSendResult(resultCode, data)?.let { sendPrepared(it) }
        }
    }

    private fun completion(draft: String?): (JSONObject) -> Unit = { reply ->
        runOnUiThread {
            if (isDestroyed || isFinishing) return@runOnUiThread
            if (key.group) NodeController.groupPostShown(key.id, reply)
            writing = false
            showNumberCheck(false)
            write.enable(page != null && !notMember)
            val outcome = if (key.group) GroupChat.outcome(reply, retract = draft == null)
                else GroupChat.personalOutcome(reply)
            val sentReply = sentReplyTarget
            sentReplyTarget = null
            // A refused reply link is said plainly, never as the node's code; the typed text stays.
            val plain = if (key.group) null
                else ChatModel.reactionErrorText(outcome.note, texts)
            write.note(plain ?: outcome.resolvedNote(this), attention = !outcome.queued)
            if (!key.group && replyTarget == sentReply &&
                (outcome.note.startsWith("reply_bad_target") || outcome.note.startsWith("message_gone"))) {
                // The original is gone or not in this chat: the next Send goes without the quote.
                replyTarget = null
            }
            if (outcome.queued && draft != null) {
                // A partly sent long text has used the reply: its first part went with the link.
                if (!key.group && replyTarget == sentReply) replyTarget = null
                if (write.input.text.toString() == draft) {
                    // A partly sent long text keeps only the unsent rest as the draft.
                    if (outcome.rest != null) write.input.setText(outcome.rest)
                    else write.input.text.clear()
                }
                previous.clear()
                start = 0
                page = null
            }
            if (outcome.queued && draft == null) opened.clear()
            read()
        }
    }
}
