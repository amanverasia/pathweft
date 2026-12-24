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
        private const val READ_MS = 3_000L
        /** The node looks for the person while it is asked at least every 15 s; this is well inside. */
        private const val REACH_MS = 4_000L
        private const val MOST_PAGES_BACK = 63
        private const val OPENED = "opened"
        /** E-63: whether the person using this device has held a message once, in any chat. Kept on an identity reset. */
        private const val HINTS = "chat_hints"
        private const val HELD = "held"
        private const val EARLIER_SINCE = "earlier_since"
        private const val EARLIER_SEEN = "earlier_seen"
    }

    private lateinit var key: ChatKey
    private lateinit var look: Look
    private val texts by lazy { ResourceChatTexts(resources) }
    private lateinit var header: ChatHeaderView
    private lateinit var history: LinearLayout
    private lateinit var scroll: ScrollView
    private lateinit var rows: ChatRows
    private lateinit var write: ChatWriteBar
    private lateinit var returnNote: TextView
    /** The one link sheet (or chooser) of this chat; dismissed on destroy and on retraction. */
    private val linkSheets by lazy { LinkSheets(look) }
    private var names = emptyMap<String, String>()
    private var page: GroupChat.Page? = null
    private val opened = mutableSetOf<String>()
    /** The received messages on the page that were not marked read yet, by the view of their text. */
    private var unreadViews = mutableMapOf<TextView, String>()
    private val marked = mutableSetOf<String>()
    private val previous = ArrayDeque<Int>()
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
        // What was open stays open when Android builds the screen again (night mode, text size), and so does what the
        // earlier messages are counted from.
        savedInstanceState?.getStringArrayList(OPENED)?.let { opened += it }
        savedInstanceState?.let { state ->
            above = GroupChat.Earlier(state.getString(EARLIER_SINCE), state.getStringArrayList(EARLIER_SEEN).orEmpty())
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
        rows = ChatRows(history, look, ChatColors(this), actions)
        write = ChatWriteBar(this, look)
        write.input.addTextChangedListener(object : TextWatcher {
            override fun beforeTextChanged(s: CharSequence?, start: Int, before: Int, after: Int) {}
            override fun onTextChanged(s: CharSequence?, start: Int, before: Int, after: Int) {}
            override fun afterTextChanged(s: Editable?) {
                val size = s.toString().toByteArray().size
                write.length(if (size == 0) "" else getString(R.string.chat_screen_bytes, size, GroupChat.MAX_BYTES))
            }
        })
        write.send.setOnClickListener { send() }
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
            addView(scroll, LinearLayout.LayoutParams(MATCH_PARENT, 0, 1f))
            addView(write, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        }
        setScreen(root, keyboard = true, bottomBar = { write.setBottomInset(it) })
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
        active = true
        named = false
        fillKeptReply()
        loadNames(thenRead = true)
        askReach()
    }

    override fun onDestroy() {
        if (::look.isInitialized) linkSheets.dismiss()
        super.onDestroy()
    }

    override fun onPause() {
        active = false
        ++reading
        ++watching
        ++naming
        paging = false
        seeking = false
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
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (::scroll.isInitialized) visibleMessages()
    }

    // What is shown.

    private fun title(): String? = if (key.group) intent.getStringExtra("name") else names[key.id] ?: intent.getStringExtra("name")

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
        ), texts)
        header.bind(screen.header)
        if (write.input.hint?.toString() != screen.hint) write.input.hint = screen.hint
        rows.show(screen.items)
        // A sheet whose message was retracted (or paged away) closes with it; a failed page
        // read (page null) keeps it, because the message may still be there.
        linkSheets.messageId?.let { sheetFor ->
            if (sheetMessageGone(page, sheetFor)) linkSheets.dismiss()
        }
        unreadViews = rows.unread().filterValues { it !in marked }.toMutableMap()
    }

    /** Do not mark an entire page read just because it loaded, or suppress a new-message
     * alert while the owner is reading older history, in a dialog or on the lock screen. */
    private fun visibleMessages() {
        val looking = active && hasWindowFocus() && page != null
        if (looking && start == 0 && !scroll.canScrollVertically(1)) ChatNotifications.focused = key
        else if (ChatNotifications.focused == key) ChatNotifications.focused = null
        if (!looking || unreadViews.isEmpty()) return
        val visible = Rect()
        val viewed = unreadViews.filterKeys { body ->
            body.isShown && body.getLocalVisibleRect(visible) && visible.height() * 2 >= minOf(body.height, scroll.height)
        }
        if (viewed.isNotEmpty() && NodeController.markRead(key, viewed.values.toSet())) {
            marked += viewed.values
            unreadViews.keys.removeAll(viewed.keys)
            // One of the earlier messages came on screen: the note says how many are left, or goes.
            if (key.group && above.viewed(page, viewed.values)) render()
        }
    }

    private fun read() {
        if (!active) return
        history.removeCallbacks(refresh)
        val seq = ++reading
        val since = if (key.group && !sinceRefused) above.since else null
        NodeController.readChat(key, start, since) { reply ->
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
                    // The page goes, as before; what was open stays open for when it is back (a busy worker is brief).
                    page = null
                    render()
                    visibleMessages()
                    write.enable(false)
                    readFailed = true
                    write.note(reply.optString("error", "Conversation unavailable"), attention = true)
                    history.postDelayed(refresh, READ_MS)
                    return@runOnUiThread
                }
                val next = GroupChat.page(reply.getJSONObject("result"), start)
                if (key.group && !sinceRefused) above.read(next, marked)
                if (readFailed) {
                    readFailed = false
                    write.note("")
                }
                write.enable(!writing && !notMember)
                if (notMember) write.note(getString(R.string.group_actions_chat_left))
                val follow = page == null || !scroll.canScrollVertically(1)
                val changed = page != next
                page = next
                opened.retainAll(next.messages.map { it.id }.toSet())
                render()
                // After a successful read (and every later one): a kept reply text whose identity was not
                // known at first, or that arrived while this chat was open, fills the still-empty box.
                fillKeptReply()
                if (!named) loadNames(thenRead = false)
                if (changed) {
                    scroll.post {
                        if (seq != reading || !active) return@post
                        if (follow) scroll.scrollTo(0, history.height)
                        if (seeking) seekEarlier()
                        visibleMessages()
                    }
                } else {
                    if (seeking) seekEarlier()
                    visibleMessages()
                }
                history.postDelayed(refresh, READ_MS)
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

    /** Another page, older or newer; what was open closes. */
    private fun turn(older: Boolean) {
        if (older) {
            val next = page?.older ?: return
            previous.addLast(start)
            start = next
        } else {
            start = previous.removeLastOrNull() ?: 0
        }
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

    private fun menu() {
        // Mute or Unmute, from the ⋮ menu only (D-99): Mute then Delete chat for a person, Group details then
        // Mute for a group; hidden in a group the person left, where nothing new can arrive.
        val owner = NodeController.publicIdentity.optString("id")
        val muted = owner.isNotEmpty() && MutedChatsStore.isMuted(this, owner, key)
        val mute = Triple(R.id.chat_mute, if (muted) R.string.chat_screen_unmute else R.string.chat_screen_mute) {
            setMuted(!muted)
        }
        val entries = if (key.group) {
            val details = Triple(R.id.chat_group_details, R.string.chat_screen_group_details) {
                startActivity(Intent(this, GroupDetailActivity::class.java)
                    .putExtra(GroupDetailActivity.EXTRA_GROUP, key.id).addFlags(Intent.FLAG_ACTIVITY_CLEAR_TOP))
            }
            if (notMember) listOf(details) else listOf(details, mute)
        } else listOf(mute, Triple(R.id.chat_delete, R.string.chat_delete) { confirmDelete() })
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
        else write(JSONObject().put("to", key.id).put("message", text).put("ttl_ms", GroupChat.PERSONAL_TTL_MS), text)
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

    private fun completion(draft: String?): (JSONObject) -> Unit = { reply ->
        runOnUiThread {
            if (isDestroyed || isFinishing) return@runOnUiThread
            if (key.group) NodeController.groupPostShown(key.id, reply)
            writing = false
            showNumberCheck(false)
            write.enable(page != null && !notMember)
            val outcome = if (key.group) GroupChat.outcome(reply, retract = draft == null)
                else GroupChat.personalOutcome(reply)
            write.note(outcome.note, attention = !outcome.queued)
            if (outcome.queued && draft != null) {
                if (write.input.text.toString() == draft) write.input.text.clear()
                previous.clear()
                start = 0
                page = null
            }
            if (outcome.queued && draft == null) opened.clear()
            read()
        }
    }
}
