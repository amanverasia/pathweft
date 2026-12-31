package org.estudely.pathweft

import android.app.Activity
import android.app.AlertDialog
import android.app.NotificationManager
import android.content.Intent
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.provider.Settings
import android.text.format.DateFormat
import android.view.Gravity
import android.view.View
import android.widget.ImageView
import android.widget.LinearLayout
import org.json.JSONObject
import java.time.ZoneId
import java.util.Locale

/**
 * The Chats place (D-56): the personal chats and the groups of the built-in chat, newest first, with who each one
 * reaches now; invitations at the top; "New chat", "New group" and "Join a group". The inbox is a view of saved chat,
 * not a log of notifications. Who is in reach comes from `network` without `watching` and from `group_reach`, so this
 * list never makes the node look for anyone. [ChatsModel] decides what is shown.
 */
class InboxActivity : Activity() {
    private val handler = Handler(Looper.getMainLooper())
    private val texts by lazy { ResourceChatsTexts(resources) }
    private val nearbyTexts by lazy { ResourceNearbyTexts(resources) }
    private val networkTexts by lazy { ResourceTexts(resources) }
    private lateinit var look: Look
    private lateinit var nav: NavBar
    private lateinit var rows: ChatRowList
    private lateinit var rowsBox: LinearLayout
    private lateinit var searchPanel: ChatSearchPanel
    private lateinit var newChat: HeaderButton
    private var shown: ChatsScreen? = null

    // What the screen was told last. Everything is read again where it lives; nothing here is a second memory.
    private var snapshot: ChatInbox.Snapshot? = null
    private var failed = false
    private var names = emptyMap<String, String>()
    /** Unblocked contacts, also while the network is off; null until read. */
    private var contacts: List<String>? = null
    private var contactsKey: String? = null
    /** "New chat" was tapped before the names were read: the list opens when they are. */
    private var choosing = false
    private var contactsRetryAt = 0L
    private var people: Map<String, Boolean>? = null
    private val reach = HashMap<String, GroupReach>()
    /** When each group may be asked about again; a failed answer waits longer (an older node lacks the request). */
    private val reachDue = HashMap<String, Long>()
    private var appsAsking = 0
    private var notificationsOff = false
    private var revision = -1L
    private var inboxAt = 0L
    private var networkAt = 0L
    private var slowAt = 0L
    private var loadingInbox = false
    /** The Nearby row's last answer; null hides the row (an older node, or Nearby off there). */
    private var nearbyRow: NearbyRow? = null
    private var nearbyAt = 0L
    private var askingNearby = false
    /** Ask to chat state: hidden on an older node, refreshed on open, resume, event revision and poll. */
    private var freshNotice = false
    private var nearbyAsksSupported = false
    private var nearbyAsksAllowed = true
    private var nearbyAsksWaiting = 0
    private var nearbyAsks: List<NearbyAskRow> = emptyList()
    private var nearbyMessages: List<NearbyMessage> = emptyList()
    private var nearbyAsksLoadedRev = -1L
    private var nearbyAsksAt = 0L
    private var askingNearbyAsks = false
    private var pendingReviewAsks = false
    private var openRequestHandle: NearbyAskRequestHandle? = null
    private var openAgreedHandle: NearbyAskAgreedHandle? = null
    private var openReportHandle: NearbyAskReportHandle? = null
    private var openListDialog: android.app.Dialog? = null
    private var restoreAskSheet: Bundle? = null
    private var askingNetwork = false
    private var askingReach = false
    /** Grows whenever the screen comes to the front or leaves it; an answer that belongs to an earlier one is dropped. */
    private var generation = 0

    private val tick = object : Runnable {
        override fun run() {
            refresh()
            show()
            handler.postDelayed(this, TICK_MS)
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        pendingReviewAsks = intent?.getBooleanExtra(EXTRA_REVIEW_NEARBY_ASKS, false) == true
        restoreAskSheet = savedInstanceState?.getBundle("inbox_ask_sheet")
        NodeController.initialize(this)
        look = Look(this)
        val list = LinearLayout(this).apply {
            id = R.id.inbox_root
            orientation = LinearLayout.VERTICAL
            setPadding(0, 0, 0, look.px(16f))
        }
        newChat = HeaderButton(this, look, R.string.chats_new_chat, R.drawable.ic_plus).apply {
            id = R.id.inbox_new_chat
            setOnClickListener { chooseContact() }
        }
        val searchButton = ImageView(this).apply {
            id = R.id.inbox_search
            setImageResource(R.drawable.ic_search)
            imageTintList = android.content.res.ColorStateList.valueOf(look.ink)
            scaleType = ImageView.ScaleType.CENTER
            background = look.chatRipple(null)
            contentDescription = getString(R.string.chat_search_open)
            isClickable = true
            isFocusable = true
            setOnClickListener { openSearch() }
        }
        val barActions = LinearLayout(this).apply {
            gravity = Gravity.CENTER_VERTICAL
            addView(searchButton, LinearLayout.LayoutParams(look.px(48f), look.px(48f)))
            addView(newChat)
        }
        rowsBox = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        searchPanel = ChatSearchPanel(this, look,
            scanChats = { scanChats() },
            nameChats = { nameChats() },
            names = { names },
            ownId = { NodeController.publicIdentity.optString("id") },
            onChat = { chat -> open(chat.key, chat.name) },
            onMessage = { hit -> open(hit.message.chat, hit.message.chatName, hit) },
            onClosed = { rowsBox.visibility = View.VISIBLE; shown = null; show() },
            scrolls = false)
        list.addView(searchPanel)
        list.addView(rowsBox)
        nav = placeScreen(look, NavBar.Place.CHATS, texts.text(ChatsMsg.TITLE), list, barActions)
        rows = ChatRowList(rowsBox, look, actions)
        if (android.os.Build.VERSION.SDK_INT >= 33) {
            onBackInvokedDispatcher.registerOnBackInvokedCallback(
                android.window.OnBackInvokedDispatcher.PRIORITY_DEFAULT) { if (!closeSearchIfOpen()) finish() }
        }
        fitHeader()
        show()
    }

    /** On a narrow phone with large text the title and the label do not both fit: then the button keeps its plus. */
    private fun fitHeader() {
        val title = look.label(25f, look.ink, look.bold).paint.measureText(texts.text(ChatsMsg.TITLE))
        newChat.iconOnly(false)
        newChat.measure(View.MeasureSpec.UNSPECIFIED, View.MeasureSpec.UNSPECIFIED)
        val room = resources.displayMetrics.widthPixels - look.px(20f + 12f + 12f) - look.px(48f) - title
        newChat.iconOnly(newChat.measuredWidth > room)
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        if (intent.getBooleanExtra(EXTRA_REVIEW_NEARBY_ASKS, false)) {
            pendingReviewAsks = true
            nearbyAsksAt = 0
            refresh()
        }
    }

    override fun onSaveInstanceState(outState: Bundle) {
        super.onSaveInstanceState(outState)
        val sheet = Bundle()
        when {
            openRequestHandle?.dialog?.isShowing == true -> {
                sheet.putString("kind", "request")
                sheet.putString("row_id", openRequestHandle!!.rowId)
            }
            openAgreedHandle?.dialog?.isShowing == true -> {
                sheet.putString("kind", "agreed")
                sheet.putString("row_id", openAgreedHandle!!.rowId)
                sheet.putString("draft", openAgreedHandle!!.currentDraft())
            }
            openReportHandle?.dialog?.isShowing == true -> {
                sheet.putString("kind", "report")
                sheet.putString("row_id", openReportHandle!!.rowId)
                sheet.putString("draft", openReportHandle!!.currentDraft())
            }
            openListDialog?.isShowing == true -> {
                sheet.putString("kind", "list")
            }
            else -> return
        }
        outState.putBundle("inbox_ask_sheet", sheet)
    }

    override fun onConfigurationChanged(newConfig: android.content.res.Configuration) {
        super.onConfigurationChanged(newConfig)
        fitHeader()
        resizeNearbyDialogs()
    }

    override fun onResume() {
        super.onResume()
        if (::searchPanel.isInitialized) searchPanel.onHostResume()
        NodeController.internetSync()
        generation++
        freshNotice = SavedState.noticePending(this)
        contactsKey = null
        inboxAt = 0; networkAt = 0; slowAt = 0; nearbyAt = 0; nearbyAsksAt = 0
        reachDue.clear()
        NearbyPrefs.takePendingBlock(this)?.let { (author, name, signs) ->
            showNearbyBlock(look, nearbyTexts, name, signs, author, askBlockActions(author, name, signs)) { ok ->
                if (ok) { nearbyAsksAt = 0; fetchNearbyAsks(generation, force = true) }
            }
        }
        handler.post(tick)
    }

    override fun onPause() {
        generation++
        // The search results are dropped while this screen is away; the typed query stays for the return.
        if (::searchPanel.isInitialized) searchPanel.onHostPause()
        choosing = false
        loadingInbox = false
        askingNearby = false
        askingNearbyAsks = false
        askingNetwork = false
        askingReach = false
        handler.removeCallbacks(tick)
        super.onPause()
    }

    // The data.

    private fun refresh() {
        val now = SystemClock.elapsedRealtime()
        val seq = generation
        val running = NodeController.running
        if (!running) { snapshot = null; failed = false; people = null; reach.clear(); revision = -1 }
        val current = NodeController.chatRevision
        // Events make the list current at once; an occasional full read also covers expiry, membership changes and
        // arrivals that fell out of the bounded native event buffer.
        val every = if (snapshot?.incomplete == false && !failed) INBOX_MS else INBOX_RETRY_MS
        if (running && !loadingInbox && (current != revision || now - inboxAt >= every)) {
            loadingInbox = true
            inboxAt = now
            NodeController.loadInbox { read ->
                runOnUiThread {
                    if (seq != generation) return@runOnUiThread
                    loadingInbox = false
                    revision = current
                    failed = read == null
                    if (read != null) snapshot = read
                    if (read != null && !read.incomplete && revision == NodeController.chatRevision) {
                        ChatNotifications.clear(this, invitation = false)
                    }
                    show()
                }
            }
        }
        if (running && !askingNetwork && now - networkAt >= NETWORK_MS) {
            askingNetwork = true
            networkAt = now
            // Never with "watching": opening the list must not make the node look for anyone (D-56, D-57).
            NodeController.askAll("network", JSONObject(), "people") { reply ->
                val found = if (reply.optBoolean("ok")) ChatsModel.people(reply.optJSONObject("result")) else null
                runOnUiThread {
                    if (seq != generation) return@runOnUiThread
                    askingNetwork = false
                    // A busy worker keeps what was known a moment ago rather than taking every dot away.
                    if (found != null) people = found
                    show()
                }
            }
        }
        if (running && !askingReach) askReach(seq, now)
        // The Nearby row, asked at the inbox's rhythm while Chats is in front (never while it is away).
        // An older node or Nearby off there hides the row; nothing crashes.
        val nearbyLive = running || NearbyNodes.override != null
        if (!NearbyPrefs.nearbyOn(this)) {
            // Switched off: the row goes at once, with no wait for the next ask.
            nearbyRow = null
            nearbyAsksSupported = false; nearbyAsksWaiting = 0; nearbyAsks = emptyList()
            NearbyAskNotify.clear(this)
        } else if (!nearbyLive) {
            // The off row shows only once this node has answered nearby_status successfully (N1).
            nearbyRow = NearbyModel.row(
                NearbyRowInput(false, null, nodeAnswered = NearbyPrefs.nodeAnswered(this)), nearbyTexts)
            nearbyAsksWaiting = 0
        } else {
            val statusInterval = if (NearbyNodes.override != null) ASKS_POLL_MS else INBOX_MS
            if (!askingNearby && now - nearbyAt >= statusInterval) {
                askingNearby = true
                nearbyAt = now
                NearbyNodes.get().status { answer ->
                    runOnUiThread {
                        if (seq != generation) return@runOnUiThread
                        askingNearby = false
                        // Only a definitive failure hides the row; a busy worker keeps the last answer.
                        if (answer is NearbyAnswer.Ok) {
                            NearbyPrefs.setNodeAnswered(this, true)
                            nearbyAsksSupported = answer.value.asksSupported
                            nearbyAsksAllowed = answer.value.asksAllowed
                            val prevWaiting = nearbyAsksWaiting
                            nearbyAsksWaiting = if (answer.value.asksSupported) answer.value.asksWaiting else 0
                            if (!answer.value.asksSupported) {
                                nearbyAsks = emptyList(); nearbyAsksLoadedRev = -1L
                            } else if (nearbyAsksWaiting != prevWaiting || nearbyAsksLoadedRev < 0) {
                                fetchNearbyAsks(seq, force = true)
                            }
                        }
                        if (answer is NearbyAnswer.Failed && answer.definitive) {
                            NearbyPrefs.setNodeAnswered(this, false)
                            nearbyAsksSupported = false; nearbyAsksWaiting = 0; nearbyAsks = emptyList()
                        }
                        nearbyRow = when (answer) {
                            is NearbyAnswer.Ok -> NearbyModel.row(NearbyRowInput(true, answer.value,
                                switchedOn = NearbyPrefs.nearbyOn(this)), nearbyTexts)
                            is NearbyAnswer.Failed -> if (answer.definitive)
                                NearbyModel.row(NearbyRowInput(true, null, answer.error,
                                    switchedOn = NearbyPrefs.nearbyOn(this)), nearbyTexts) else nearbyRow
                        }
                        if (answer is NearbyAnswer.Ok && answer.value.unread > 0)
                            NearbyNotify.maybePost(this, answer.value.unread)
                        show()
                    }
                }
            }
            if (nearbyAsksSupported) fetchNearbyAsks(seq, force = false)
        }
        if (now - slowAt >= SLOW_MS) {
            slowAt = now
            appsAsking = try { AppAccessRegistry.summarize(AppAccess.list(this)).pending } catch (_: Exception) { 0 }
            notificationsOff = !getSystemService(NotificationManager::class.java).areNotificationsEnabled()
        }
        val key = NodeController.contactSettings() + ContactNames.read(this) + running
        if (key != contactsKey && now >= contactsRetryAt) { contactsKey = key; loadContacts(seq) }
    }

    /** One group at a time, so that this list never fills the worker's queue that sending also needs. */
    private fun askReach(seq: Int, now: Long) {
        // A group the person left has nobody to count (the node answers "not a member of this group").
        val groups = snapshot?.rows?.filter { it.key.group && it.member }?.map { it.key.id }.orEmpty()
        reach.keys.retainAll(groups.toSet())
        val next = groups.firstOrNull { (reachDue[it] ?: 0L) <= now } ?: return
        askingReach = true
        reachDue[next] = now + REACH_MS
        NodeController.ask("group_reach", JSONObject().put("group", next)) { reply ->
            val answer = GroupReach.answer(reply)
            runOnUiThread {
                if (seq != generation) return@runOnUiThread
                askingReach = false
                when (answer) {
                    is ChatsReachAnswer.Known -> reach[next] = answer.reach
                    // Left, removed or forgotten: no dots, and no need to ask often.
                    ChatsReachAnswer.Gone -> { reach.remove(next); reachDue[next] = SystemClock.elapsedRealtime() + REACH_GONE_MS }
                    // Busy or starting: the dots of a moment ago stay, and the group is asked again at the usual time.
                    ChatsReachAnswer.Unknown -> Unit
                }
                show()
            }
        }
    }

    private fun loadContacts(seq: Int) {
        fun failed() = runOnUiThread { if (seq == generation) { contactsKey = null; contactsRetryAt = SystemClock.elapsedRealtime() + SLOW_MS } }
        try {
            GroupsScreen.loadPinned(this) { pinned ->
                if (pinned == null) return@loadPinned failed()
                try {
                    NodeController.submit("contact_blocks") { blocks ->
                        if (!blocks.optBoolean("ok")) return@submit failed()
                        val blocked = ContactBlocks.parseBlockedIds(blocks)
                        runOnUiThread {
                            if (seq != generation) return@runOnUiThread
                            names = pinned.names
                            contacts = pinned.ids.filter { it !in blocked }
                            if (!contacts.isNullOrEmpty() && freshNotice) {
                                SavedState.clearNotice(this@InboxActivity)
                                freshNotice = false
                            }
                            show()
                            if (choosing) { choosing = false; chooseContact() }
                        }
                    }
                } catch (_: java.util.concurrent.RejectedExecutionException) { failed() }
            }
        } catch (_: java.util.concurrent.RejectedExecutionException) { failed() }
    }

    private fun show() {
        val internet = NodeController.internet
        val reviewList = if (nearbyAsksSupported && NearbyPrefs.nearbyOn(this))
            NearbyAskModel.reviewRows(nearbyAsks, NearbyPrefs.yesSentIds(this), NearbyPrefs.seenAgreedIds(this))
            else emptyList()
        val asksNotice = if (nearbyAsksWaiting == 0) reviewList.firstOrNull()?.let {
            NearbyAskModel.stateText(it, nearbyTexts, NearbyPrefs.yesSentIds(this))
        } else null
        val screen = ChatsModel.build(ChatsInput(
            running = NodeController.running,
            snapshot = snapshot,
            failed = failed,
            names = names,
            people = people,
            reach = reach.toMap(),
            contacts = contacts,
            notificationsOff = notificationsOff,
            internet = ChatsInternet(internet,
                resources.getQuantityString(R.plurals.internet_waiting, internet.requests, internet.requests),
                getString(R.string.network_internet_review)),
            notMember = getString(R.string.group_actions_chats_not_member),
            nearby = nearbyRow,
            // Search takes the place of the list, so the fixed Nearby row goes with it.
            nearbyHidden = ::searchPanel.isInitialized && searchPanel.isOpen(),
            nearbyAsksWaiting = if (nearbyAsksSupported && NearbyPrefs.nearbyOn(this)) nearbyAsksWaiting else 0,
            nearbyAsksNotice = asksNotice,
            freshNotice = freshNotice,
            nowMs = System.currentTimeMillis(),
            times = NetworkTimes(ZoneId.systemDefault(), Locale.getDefault(), DateFormat.is24HourFormat(this)),
        ), texts)
        nav.showCounts(screen.unread, appsAsking, networkTexts)
        if (screen == shown) return
        shown = screen
        rows.show(screen.items)
    }

    // What the owner does.

    private fun chooseContact() {
        // Without the names the list would show bare IDs: wait for them, they come within a moment.
        if (contacts == null) { choosing = true; return }
        val choices = (shown?.contacts ?: contacts.orEmpty()).distinct()
            .sortedWith(compareBy({ GroupChat.contact(it, names).lowercase() }, { it }))
        if (choices.isEmpty()) return startActivity(Intent(this@InboxActivity, AddPersonActivity::class.java))
        AlertDialog.Builder(this).setTitle(texts.text(ChatsMsg.WRITE_TO))
            .setItems(choices.map { id ->
                val name = GroupChat.contact(id, names)
                if (people?.get(id) == false && NodeController.internet.reaches(id))
                    listOf(name, getString(R.string.chats_link_internet)).joinToString(" · ") else name
            }.toTypedArray()) { _, index ->
                open(ChatKey(choices[index], false), GroupChat.contact(choices[index], names))
            }.setNegativeButton(android.R.string.cancel, null).show()
    }

    private fun open(key: ChatKey, name: String?, hit: MessageHit? = null) {
        val extra = if (key.group) GroupDetailActivity.EXTRA_GROUP else GroupChatActivity.EXTRA_CONTACT
        val intent = Intent(this, GroupChatActivity::class.java).putExtra(extra, key.id).putExtra("name", name)
        if (hit != null) {
            intent.putExtra(GroupChatActivity.EXTRA_HIGHLIGHT_ID, hit.message.id)
            intent.putExtra(GroupChatActivity.EXTRA_HIGHLIGHT_AUTHOR, hit.message.author)
            intent.putExtra(GroupChatActivity.EXTRA_HIGHLIGHT_START, hit.message.pageStart)
        }
        startActivity(intent)
    }

    // Search (0.3.23): the panel takes the place of the list; its texts live only while it is open.

    private fun scanChats(): List<SearchChat> =
        snapshot?.rows?.map { SearchChat(it.key, ChatsModel.name(it, names)) }.orEmpty()

    /** Chats with a row, plus the people without one, so a name finds them too. */
    private fun nameChats(): List<SearchChat> {
        val chats = scanChats()
        val known = chats.map { it.key }.toSet()
        val people = (snapshot?.contacts ?: contacts.orEmpty())
            .filter { ChatKey(it, false) !in known }
            .map { id -> SearchChat(ChatKey(id, false), ChatModel.name(id, names[id])) }
        return chats + people
    }

    private fun openSearch() {
        rowsBox.visibility = View.GONE
        searchPanel.open()
    }

    private fun closeSearchIfOpen(): Boolean =
        if (::searchPanel.isInitialized && searchPanel.isOpen()) { searchPanel.close(); true } else false

    @android.annotation.SuppressLint("GestureBackNavigation") // API 33+ uses the platform callback registered in onCreate.
    @Deprecated("Back before Android 13")
    override fun onBackPressed() {
        if (!closeSearchIfOpen()) finish()
    }

    override fun onDestroy() {
        NearbyAskNotify.reviewOpen = false
        dismissNearbyDialogs()
        if (::searchPanel.isInitialized) searchPanel.dispose()
        super.onDestroy()
    }

    // Ask to chat requests & sheets.

    private fun fetchNearbyAsks(seq: Int, force: Boolean) {
        if (askingNearbyAsks || !nearbyAsksSupported) return
        val now = SystemClock.elapsedRealtime()
        val interval = if (openRequestHandle?.dialog?.isShowing == true || NearbyNodes.override != null)
            ASKS_POLL_MS else INBOX_MS
        if (!NearbyAskModel.shouldRefresh(
                loadedRevision = nearbyAsksLoadedRev,
                eventRevision = NearbyAskBridge.eventRevision,
                lastFetchMs = nearbyAsksAt,
                nowMs = now,
                pollMs = interval,
                force = force,
            )) return
        askingNearbyAsks = true
        nearbyAsksAt = now
        NearbyNodes.get().asks { answer ->
            runOnUiThread {
                if (seq != generation) return@runOnUiThread
                askingNearbyAsks = false
                when (answer) {
                    is NearbyAnswer.Ok -> {
                        val page = answer.value
                        val asks = NearbyPrefs.withAskCards(this@InboxActivity, page.asks)
                        nearbyAsks = asks
                        nearbyAsksWaiting = page.waiting
                        nearbyAsksLoadedRev = page.revision
                        NearbyAskBridge.handlePage(this@InboxActivity, NearbyAsksPage(asks, page.waiting, page.revision),
                            asksAllowed = nearbyAsksAllowed)
                        openRequestHandle?.let { handle ->
                            val row = NearbyAskModel.rowForSheet(nearbyAsks, handle.rowId, handle.author)
                            // No row left for them: the sheet closes rather than answer into nothing.
                            if (row != null) handle.update(row) else handle.dialog.dismiss()
                        }
                        if (nearbyAsks.any { it.direction == NearbyAskDirection.IN && it.state == NearbyAskState.WAITING } &&
                            nearbyMessages.isEmpty()) {
                            NearbyNodes.get().read(null, NearbyModel.READ_LIMIT) { read ->
                                runOnUiThread {
                                    if (seq == generation && read is NearbyAnswer.Ok) {
                                        nearbyMessages = read.value.first
                                    }
                                }
                            }
                        }
                        show()
                        maybeRestoreAskSheet()
                        if (pendingReviewAsks) {
                            pendingReviewAsks = false
                            openNearbyAskReview()
                        }
                    }
                    is NearbyAnswer.Failed -> {
                        if (answer.definitive) {
                            nearbyAsksSupported = false
                            nearbyAsksWaiting = 0
                            nearbyAsks = emptyList()
                            nearbyAsksLoadedRev = -1L
                            show()
                        }
                    }
                }
            }
        }
    }

    private fun maybeRestoreAskSheet() {
        val state = restoreAskSheet ?: return
        val kind = state.getString("kind") ?: run { restoreAskSheet = null; return }
        val rowId = state.getString("row_id").orEmpty()
        val draft = state.getString("draft").orEmpty()
        when (kind) {
            "request" -> {
                val row = nearbyAsks.firstOrNull { it.id == rowId } ?: return
                restoreAskSheet = null
                openRequestSheet(row)
            }
            "agreed" -> {
                val row = nearbyAsks.firstOrNull { it.id == rowId } ?: return
                restoreAskSheet = null
                openAgreedSheet(row, draft.takeIf { it.isNotEmpty() })
            }
            "report" -> {
                val row = nearbyAsks.firstOrNull { it.id == rowId } ?: return
                restoreAskSheet = null
                NearbyNodes.get().askReportText(row.id) { ans ->
                    runOnUiThread {
                        if (ans is NearbyAnswer.Ok) openAskReportSheet(row, ans.value, draft)
                    }
                }
            }
            "list" -> {
                restoreAskSheet = null
                openNearbyAskReview()
            }
            else -> restoreAskSheet = null
        }
    }

    private fun openNearbyAskReview() {
        if (!nearbyAsksSupported) return
        val review = NearbyAskModel.reviewRows(nearbyAsks, NearbyPrefs.yesSentIds(this), NearbyPrefs.seenAgreedIds(this))
        if (review.size == 1) {
            val single = review.single()
            if (single.state == NearbyAskState.AGREED) openAgreedSheet(single)
            else openRequestSheet(single)
        } else {
            NearbyAskNotify.reviewOpen = true
            openListDialog = showNearbyAskRequestsListSheet(look, nearbyTexts, review, onPick = { picked ->
                if (picked.state == NearbyAskState.AGREED) openAgreedSheet(picked)
                else openRequestSheet(picked)
            }, onDismissed = {
                openListDialog = null
                if (openRequestHandle?.dialog?.isShowing != true) NearbyAskNotify.reviewOpen = false
            })
        }
    }

    private fun openRequestSheet(row: NearbyAskRow) {
        NearbyAskNotify.reviewOpen = true
        lateinit var handle: NearbyAskRequestHandle
        handle = showNearbyAskRequestSheet(look, nearbyTexts, row, askHost) {
            if (openRequestHandle === handle) openRequestHandle = null
            NearbyAskNotify.reviewOpen = false
        }
        openRequestHandle = handle
    }

    private fun openAgreedSheet(row: NearbyAskRow, draftName: String? = null) {
        NearbyAskBridge.saver(this).saveIfNeeded(row)
        val handle = showNearbyAskAgreedSheet(look, nearbyTexts, row, askHost, draftName) {
            if (openAgreedHandle?.rowId == row.id) openAgreedHandle = null
        }
        openAgreedHandle = handle
    }

    private fun openAskReportSheet(row: NearbyAskRow, report: NearbyAskReport, draftExtra: String = "") {
        val handle = showNearbyAskReportSheet(look, nearbyTexts, row, report, askHost, draftExtra) {
            if (openReportHandle?.rowId == row.id) openReportHandle = null
        }
        openReportHandle = handle
    }

    /** What the name step needs, when it is opened over Chats. */
    private val nameActions = object : NearbyActions by NearbyNoActions {
        override fun agreeRules(name: String, done: (NearbyError?) -> Unit) = changeName(name) { error ->
            if (error == null) NearbyPrefs.agreeRules(this@InboxActivity)
            done(error)
        }
        override fun changeName(name: String, done: (NearbyError?) -> Unit) {
            NearbyNodes.get().setName(name) { answer -> done((answer as? NearbyAnswer.Failed)?.error) }
        }
        override fun openTerms() { TermsDialogs(this@InboxActivity).showTerms() }
    }

    private fun askBlockActions(author: String, name: String, signs: String) = object : NearbyActions {
        override fun openPerson(line: NearbyMessageLine) = Unit
        override fun copy(text: String) = Unit
        override fun report(line: NearbyMessageLine) = Unit
        override fun confirmBlock(line: NearbyMessageLine) = Unit
        override fun agreeRules(name: String, done: (NearbyError?) -> Unit) = Unit
        override fun changeName(name: String, done: (NearbyError?) -> Unit) = Unit
        override fun openTerms() = Unit
        override fun seenNewDay() = Unit
        override fun sendReport(report: NearbyReport, extra: String, blockAfter: Boolean, mailStarted: () -> Unit, done: (Boolean) -> Unit) = done(false)
        override fun contactWarning(name: String): String? = null
        override fun block(author: String, done: (Boolean) -> Unit) = askHost.blockAskAuthor(author, name, signs, done)
    }

    private val askHost = object : NearbyAskHost {
        override fun onNeedsName(why: NearbyError, onNamed: (String) -> Unit) {
            showNearbyNameStepForAsk(look, nearbyTexts, "", nameActions, why, onNamed)
        }

        override fun openAskSettings() {
            startActivity(Intent(this@InboxActivity, NearbySettingsActivity::class.java))
        }

        override fun answerAsk(id: String, answer: String, done: (NearbyAnswer<String>) -> Unit) {
            NearbyNodes.get().askAnswer(id, answer) { res ->
                runOnUiThread {
                    if (res is NearbyAnswer.Ok) {
                        nearbyAsksAt = 0
                        fetchNearbyAsks(generation, force = true)
                    }
                    done(res)
                }
            }
        }

        override fun dismissAsk(id: String, done: (NearbyAnswer<Unit>) -> Unit) {
            NearbyNodes.get().askDismiss(id) { res ->
                runOnUiThread {
                    if (res is NearbyAnswer.Ok) {
                        nearbyAsksAt = 0
                        fetchNearbyAsks(generation, force = true)
                    }
                    done(res)
                }
            }
        }

        override fun blockAskAuthor(author: String, name: String, signs: String, done: (Boolean) -> Unit) {
            NearbyNodes.get().block(author) { res ->
                // Not saved: the block holds all the same, as in the channel.
                val notSaved = res is NearbyAnswer.Failed && res.error == NearbyError.NOT_SAVED
                val ok = res is NearbyAnswer.Ok || notSaved
                runOnUiThread {
                    if (notSaved) android.widget.Toast.makeText(this@InboxActivity,
                        nearbyTexts.text(NearbyMsg.BLOCK_NOT_SAVED), android.widget.Toast.LENGTH_LONG).show()
                    if (!ok) {
                        val msg = if (res is NearbyAnswer.Failed && res.error == NearbyError.BLOCK_FULL)
                            nearbyTexts.text(NearbyMsg.BLOCK_FULL) else nearbyTexts.text(NearbyMsg.TRY_AGAIN)
                        android.widget.Toast.makeText(this@InboxActivity, msg, android.widget.Toast.LENGTH_SHORT).show()
                    } else {
                        nearbyAsksAt = 0
                        fetchNearbyAsks(generation, force = true)
                    }
                    done(ok)
                }
            }
        }

        override fun reportAsk(row: NearbyAskRow) {
            NearbyNodes.get().askReportText(row.id) { res ->
                runOnUiThread {
                    when (res) {
                        is NearbyAnswer.Ok -> openAskReportSheet(row, res.value)
                        is NearbyAnswer.Failed -> android.widget.Toast.makeText(
                            this@InboxActivity, nearbyTexts.text(NearbyMsg.TRY_AGAIN), android.widget.Toast.LENGTH_SHORT
                        ).show()
                    }
                }
            }
        }

        override fun sendAskReport(
            report: NearbyAskReport,
            extra: String,
            blockAfter: Boolean,
            mailStarted: () -> Unit,
            done: (Boolean) -> Unit,
        ) {
            val clock = NearbyClock(ZoneId.systemDefault(), DateFormat.is24HourFormat(this@InboxActivity))
            val timeText = report.askedAtMs?.let { clock.time(it) }.orEmpty()
            val handed = NearbyReports.submitAsk(this@InboxActivity, report, extra, blockAfter, timeText, mailStarted)
            if (handed && NearbyReports.askConnector != null) {
                android.widget.Toast.makeText(this@InboxActivity, nearbyTexts.text(NearbyMsg.REPORT_SENT),
                    android.widget.Toast.LENGTH_SHORT).show()
            }
            done(handed)
        }

        override fun stashPendingBlock(author: String, name: String, signs: String) {
            NearbyPrefs.stashPendingBlock(this@InboxActivity, author, name, signs)
        }

        override fun savedContactKeys(): List<String> {
            NearbyAskBridge.contactStoreOverride?.let { return it.savedContactKeys() }
            return try {
                val arr = JSONObject(NodeController.contactSettings()).optJSONArray("contacts")
                if (arr == null) emptyList() else List(arr.length()) { arr.optString(it) }.filter { it.isNotEmpty() }
            } catch (_: Exception) { emptyList() }
        }

        override fun contactNames(): Map<String, String> {
            NearbyAskBridge.contactStoreOverride?.let { return it.contactNames() }
            return try { ContactNames.read(this@InboxActivity) } catch (_: Exception) { emptyMap() }
        }

        override fun ownCardName(): String? {
            NearbyAskBridge.contactStoreOverride?.let { return it.ownName() }
            return try { ContactNames.own(this@InboxActivity) } catch (_: Exception) { null }
        }

        override fun saveContactName(publicKey: String, name: String): Boolean {
            NearbyAskBridge.contactStoreOverride?.let { return it.saveContactName(publicKey, name) }
            return try { ContactNames.save(this@InboxActivity, publicKey, name, now = true) } catch (_: Exception) { false }
        }

        override fun lookupVerificationCode(publicKey: String, done: (PersonSafetyCode) -> Unit) {
            NearbyAskBridge.verificationCodeOverride?.let { fn ->
                val value = fn(publicKey)
                done(if (value.isNullOrEmpty()) PersonSafetyCode.Unknown else PersonSafetyCode.Shown(value))
                return
            }
            try {
                NodeController.submit("verification_code", JSONObject().put("peer", publicKey)) { answer ->
                    done(if (answer.optBoolean("ok"))
                        PersonSafetyCode.Shown(answer.optJSONObject("result")?.optString("code").orEmpty())
                    else PersonSafetyCode.Failed(answer.optString("error", "unavailable")))
                }
            } catch (_: Exception) { done(PersonSafetyCode.Unknown) }
        }

        override fun openChat(contactId: String, name: String) = open(ChatKey(contactId, false), name)

        override fun onAskAgreed(row: NearbyAskRow) {
            openAgreedSheet(row)
        }

        override fun onAsksChanged() {
            nearbyAsksAt = 0
            fetchNearbyAsks(generation, force = true)
        }

        override fun quoteForAuthor(author: String): Pair<String, Long?>? =
            nearbyMessages.lastOrNull { it.author == author && !NearbySafe.nameEndsWithSigns(it.name) }
                ?.let { it.text to it.writtenAtMs }
    }

    private val actions = object : ChatsActions {
        override fun open(chat: ChatKey, name: String) = this@InboxActivity.open(chat, name)

        override fun run(action: ChatAction) {
            when (action) {
                ChatAction.REVIEW_INVITATIONS -> startActivity(Intent(this@InboxActivity, GroupsActivity::class.java)
                    .putExtra(GroupsActivity.EXTRA_REVIEW, true))
                ChatAction.REVIEW_INTERNET_REQUESTS ->
                    startActivity(Intent(this@InboxActivity, InternetRequestsActivity::class.java))
                ChatAction.REVIEW_NEARBY_ASKS -> openNearbyAskReview()
                ChatAction.OPEN_NETWORK -> Places.open(this@InboxActivity, NavBar.Place.NETWORK)
                ChatAction.ADD_PERSON -> startActivity(Intent(this@InboxActivity, AddPersonActivity::class.java))
                ChatAction.NOTIFICATION_SETTINGS -> startActivity(Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS)
                    .putExtra(Settings.EXTRA_APP_PACKAGE, packageName))
                ChatAction.DISMISS_FRESH_NOTICE -> {
                    SavedState.clearNotice(this@InboxActivity)
                    freshNotice = false
                    show()
                }
            }
        }

        override fun newGroup() = GroupCreate.ask(this@InboxActivity) { group ->
            inboxAt = 0
            startActivity(Intent(this@InboxActivity, GroupDetailActivity::class.java).putExtra(GroupDetailActivity.EXTRA_GROUP, group))
        }

        override fun joinGroup() = startActivity(Intent(this@InboxActivity, GroupsActivity::class.java))

        override fun openNearby() = startActivity(Intent(this@InboxActivity, NearbyActivity::class.java))
    }

    companion object {
        const val EXTRA_REVIEW_NEARBY_ASKS = "review_nearby_asks"
        private const val TICK_MS = 1_000L
        private const val INBOX_MS = 15_000L
        private const val INBOX_RETRY_MS = 3_000L
        private const val ASKS_POLL_MS = 3_000L
        /** Who has a path changes slowly; the list is not the place to follow it by the second. */
        private const val NETWORK_MS = 4_000L
        private const val REACH_MS = 10_000L
        private const val REACH_GONE_MS = 60_000L
        private const val SLOW_MS = 2_000L
    }
}
