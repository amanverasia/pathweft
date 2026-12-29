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

    override fun onConfigurationChanged(newConfig: android.content.res.Configuration) {
        super.onConfigurationChanged(newConfig)
        fitHeader()
    }

    override fun onResume() {
        super.onResume()
        if (::searchPanel.isInitialized) searchPanel.onHostResume()
        NodeController.internetSync()
        generation++
        contactsKey = null
        inboxAt = 0; networkAt = 0; slowAt = 0; nearbyAt = 0
        reachDue.clear()
        handler.post(tick)
    }

    override fun onPause() {
        generation++
        // The search results are dropped while this screen is away; the typed query stays for the return.
        if (::searchPanel.isInitialized) searchPanel.onHostPause()
        choosing = false
        loadingInbox = false
        askingNearby = false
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
        if (!NearbyPrefs.nearbyOn(this)) {
            // Switched off: the row goes at once, with no wait for the next ask.
            nearbyRow = null
        } else if (!running) {
            // The off row shows only once this node has answered nearby_status successfully (N1).
            nearbyRow = NearbyModel.row(
                NearbyRowInput(false, null, nodeAnswered = NearbyPrefs.nodeAnswered(this)), nearbyTexts)
        } else if (!askingNearby && now - nearbyAt >= INBOX_MS) {
            askingNearby = true
            nearbyAt = now
            NearbyNodes.get().status { answer ->
                runOnUiThread {
                    if (seq != generation) return@runOnUiThread
                    askingNearby = false
                    // Only a definitive failure hides the row; a busy worker keeps the last answer.
                    if (answer is NearbyAnswer.Ok) NearbyPrefs.setNodeAnswered(this, true)
                    if (answer is NearbyAnswer.Failed && answer.definitive) NearbyPrefs.setNodeAnswered(this, false)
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
        if (::searchPanel.isInitialized) searchPanel.dispose()
        super.onDestroy()
    }

    private val actions = object : ChatsActions {
        override fun open(chat: ChatKey, name: String) = this@InboxActivity.open(chat, name)

        override fun run(action: ChatAction) {
            when (action) {
                ChatAction.REVIEW_INVITATIONS -> startActivity(Intent(this@InboxActivity, GroupsActivity::class.java)
                    .putExtra(GroupsActivity.EXTRA_REVIEW, true))
                ChatAction.REVIEW_INTERNET_REQUESTS ->
                    startActivity(Intent(this@InboxActivity, InternetRequestsActivity::class.java))
                ChatAction.OPEN_NETWORK -> Places.open(this@InboxActivity, NavBar.Place.NETWORK)
                ChatAction.ADD_PERSON -> startActivity(Intent(this@InboxActivity, AddPersonActivity::class.java))
                ChatAction.NOTIFICATION_SETTINGS -> startActivity(Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS)
                    .putExtra(Settings.EXTRA_APP_PACKAGE, packageName))
            }
        }

        override fun newGroup() = GroupCreate.ask(this@InboxActivity) { group ->
            inboxAt = 0
            startActivity(Intent(this@InboxActivity, GroupDetailActivity::class.java).putExtra(GroupDetailActivity.EXTRA_GROUP, group))
        }

        override fun joinGroup() = startActivity(Intent(this@InboxActivity, GroupsActivity::class.java))

        override fun openNearby() = startActivity(Intent(this@InboxActivity, NearbyActivity::class.java))
    }

    private companion object {
        const val TICK_MS = 1_000L
        const val INBOX_MS = 15_000L
        const val INBOX_RETRY_MS = 3_000L
        /** Who has a path changes slowly; the list is not the place to follow it by the second. */
        const val NETWORK_MS = 4_000L
        const val REACH_MS = 10_000L
        const val REACH_GONE_MS = 60_000L
        const val SLOW_MS = 2_000L
    }
}
