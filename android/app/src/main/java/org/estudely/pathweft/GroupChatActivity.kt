package org.estudely.pathweft

import android.app.Activity
import android.app.AlertDialog
import android.content.Intent
import android.graphics.Rect
import android.graphics.drawable.GradientDrawable
import android.os.Bundle
import android.text.Editable
import android.text.InputType
import android.text.TextWatcher
import android.view.Gravity
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.widget.Button
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import org.json.JSONObject
import java.text.DateFormat
import java.util.Date

/** One page at a time. Both types of chat share the screen; only group chat can retract. */
class GroupChatActivity : Activity() {
    companion object {
        const val EXTRA_CONTACT = "contact"
        /** D-54: as long as the node allows. */
        private const val PERSONAL_TTL_MS = 7 * 24 * 60 * 60 * 1_000
    }
    private lateinit var key: ChatKey
    private lateinit var titleView: TextView
    private lateinit var history: LinearLayout
    private lateinit var scroll: ScrollView
    private lateinit var status: TextView
    private lateinit var input: EditText
    private lateinit var send: Button
    private lateinit var older: Button
    private lateinit var newer: Button
    private var names = emptyMap<String, String>()
    private var page: GroupChat.Page? = null
    private val expanded = mutableSetOf<String>()
    private val unreadViews = mutableMapOf<TextView, String>()
    private val previous = ArrayDeque<Int>()
    private var start = 0
    private var active = false
    private var reading = 0
    private var readFailed = false
    private var writing = false
    private val refresh = Runnable { read() }
    private val stamp = DateFormat.getDateTimeInstance(DateFormat.SHORT, DateFormat.SHORT)

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        NodeController.initialize(this)
        val group = intent.getStringExtra(GroupDetailActivity.EXTRA_GROUP)
        key = ChatKey(group ?: intent.getStringExtra(EXTRA_CONTACT).orEmpty(), group != null)
        if (key.id.isEmpty()) { finish(); return }
        val root = GroupsScreen.column(this, R.id.group_chat_root, scroll = false)
        titleView = TextView(this).apply {
            text = intent.getStringExtra("name") ?: SavedMessages.shortId(key.id)
            textSize = 22f
        }
        val header = LinearLayout(this).apply { gravity = Gravity.CENTER_VERTICAL }
        header.addView(titleView, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f))
        if (key.group) {
            header.addView(GroupsScreen.button(this, getString(R.string.chat_details)) {
                startActivity(Intent(this, GroupDetailActivity::class.java)
                    .putExtra(GroupDetailActivity.EXTRA_GROUP, key.id).addFlags(Intent.FLAG_ACTIVITY_CLEAR_TOP))
            })
        } else {
            header.addView(GroupsScreen.button(this, getString(R.string.chat_delete), R.id.chat_delete) { confirmDelete() })
        }
        root.addView(header)
        older = GroupsScreen.button(this, getString(R.string.group_chat_older), R.id.group_chat_older) {
            page?.older?.let {
                previous.addLast(start)
                start = it
                read()
            }
        }
        newer = GroupsScreen.button(this, getString(R.string.group_chat_newer), R.id.group_chat_newer) {
            start = previous.removeLastOrNull() ?: 0
            read()
        }
        older.visibility = View.GONE
        newer.visibility = View.GONE
        root.addView(LinearLayout(this).apply {
            addView(older, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f))
            addView(newer, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f))
        })
        history = LinearLayout(this).apply { id = R.id.group_chat_history; orientation = LinearLayout.VERTICAL }
        scroll = ScrollView(this).apply {
            addView(history)
            setOnScrollChangeListener { _, _, _, _, _ -> visibleMessages() }
        }
        root.addView(scroll, LinearLayout.LayoutParams(MATCH_PARENT, 0, 1f))
        status = GroupsScreen.note(this, "", R.id.group_chat_status).apply {
            accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
        }
        root.addView(status)
        val count = TextView(this).apply { gravity = Gravity.END }
        input = EditText(this).apply {
            id = R.id.group_chat_input
            setHint(R.string.group_chat_message)
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_CAP_SENTENCES or
                InputType.TYPE_TEXT_FLAG_MULTI_LINE
            maxLines = 4
            addTextChangedListener(object : TextWatcher {
                override fun beforeTextChanged(s: CharSequence?, start: Int, before: Int, after: Int) {}
                override fun onTextChanged(s: CharSequence?, start: Int, before: Int, after: Int) {}
                override fun afterTextChanged(s: Editable?) {
                    val size = s.toString().toByteArray().size
                    count.text = if (size == 0) "" else "$size / ${GroupChat.MAX_BYTES} bytes"
                }
            })
        }
        send = GroupsScreen.button(this, getString(R.string.group_chat_send), R.id.group_chat_send) {
            val text = input.text.toString()
            val problem = GroupChat.textProblem(text)
            if (problem != null) input.error = problem
            else if (key.group) write(JSONObject().put("command", "group_send").put("text", text), text)
            else write(JSONObject().put("to", key.id).put("message", text).put("ttl_ms", PERSONAL_TTL_MS), text)
        }
        send.isEnabled = false
        root.addView(LinearLayout(this).apply {
            gravity = Gravity.CENTER_VERTICAL
            addView(input, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f))
            addView(send)
        })
        root.addView(count)
    }

    override fun onResume() {
        super.onResume()
        active = true
        val seq = ++reading
        GroupsScreen.loadPinned(this) { pinned ->
            runOnUiThread {
                if (seq != reading || !active) return@runOnUiThread
                names = pinned?.names.orEmpty()
                if (!key.group) titleView.text = GroupChat.contact(key.id, names)
                read()
            }
        }
    }

    override fun onPause() {
        active = false
        ++reading
        if (ChatNotifications.focused == key) ChatNotifications.focused = null
        history.removeCallbacks(refresh)
        super.onPause()
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (::scroll.isInitialized) visibleMessages()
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
            body.getLocalVisibleRect(visible) && visible.height() * 2 >= minOf(body.height, scroll.height)
        }
        if (viewed.isNotEmpty() && NodeController.markRead(key, viewed.values.toSet())) {
            unreadViews.keys.removeAll(viewed.keys)
        }
    }

    private fun read() {
        if (!active) return
        history.removeCallbacks(refresh)
        val seq = ++reading
        older.isEnabled = false
        newer.isEnabled = false
        NodeController.readChat(key, start) { reply ->
            runOnUiThread {
                if (seq != reading || !active) return@runOnUiThread
                if (!reply.optBoolean("ok")) {
                    history.removeAllViews()
                    unreadViews.clear()
                    page = null
                    visibleMessages()
                    send.isEnabled = false
                    readFailed = true
                    status.text = reply.optString("error", "Conversation unavailable")
                    history.postDelayed(refresh, 3_000L)
                    return@runOnUiThread
                }
                val next = GroupChat.page(reply.getJSONObject("result"), start)
                if (readFailed) {
                    readFailed = false
                    status.text = ""
                }
                send.isEnabled = !writing
                older.visibility = if (next.older != null && previous.size < 63) View.VISIBLE else View.GONE
                newer.visibility = if (previous.isNotEmpty()) View.VISIBLE else View.GONE
                older.isEnabled = true
                newer.isEnabled = true
                if (page != next) {
                    val follow = page == null || !scroll.canScrollVertically(1)
                    page = next
                    show(next)
                    scroll.post {
                        if (seq != reading || !active) return@post
                        if (follow) scroll.scrollTo(0, history.height)
                        visibleMessages()
                    }
                } else {
                    visibleMessages()
                }
                history.postDelayed(refresh, 3_000L)
            }
        }
    }

    private fun show(next: GroupChat.Page) {
        history.removeAllViews()
        unreadViews.clear()
        expanded.retainAll(next.messages.map { it.id }.toSet())
        if (next.messages.isEmpty()) {
            val empty = if (intent.getBooleanExtra("alone", false)) R.string.group_chat_no_peers
                else R.string.group_chat_empty
            history.addView(GroupsScreen.note(this, getString(empty)))
        }
        val pad = (12 * resources.displayMetrics.density).toInt()
        for (message in next.messages) {
            val mine = message.author == NodeController.publicIdentity.optString("id")
            val author = if (mine) getString(R.string.group_chat_author) else GroupChat.contact(message.author, names)
            val bubble = LinearLayout(this).apply {
                orientation = LinearLayout.VERTICAL
                setPadding(pad, pad, pad, pad)
                background = GradientDrawable().apply {
                    cornerRadius = pad.toFloat()
                    setColor(if (mine) 0xffd9f2ee.toInt() else 0xffeff1f4.toInt())
                }
            }
            val line = if (message.timeMs > 0) "$author  ·  ${stamp.format(Date(message.timeMs))}" else author
            bubble.addView(GroupsScreen.note(this, line))
            for (warning in message.warnings) {
                bubble.addView(GroupsScreen.note(this, warning).apply { setTextColor(0xff9c261b.toInt()) })
            }
            val body = TextView(this).apply {
                id = R.id.group_chat_row
                text = message.text ?: getString(R.string.group_chat_retracted)
                textSize = 17f
            }
            bubble.addView(body)
            if (message.text != null) {
                if (mine) addDelivery(bubble, message)
                else {
                    unreadViews[body] = message.id
                    // The screen reader announces it: hold the message to report it.
                    bubble.setOnLongClickListener {
                        val place = if (key.group) " in group ${key.id}" else ""
                        TermsDialogs(this).report("person ${message.author}$place", message.text)
                        true
                    }
                }
            }
            if (key.group && message.canRetract) {
                bubble.addView(GroupsScreen.button(this, getString(R.string.group_chat_retract), R.id.group_chat_retract) {
                    confirmRetract(message)
                }, LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { gravity = Gravity.END })
            }
            history.addView(bubble, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply {
                bottomMargin = pad
                if (mine) marginStart = 3 * pad else marginEnd = 3 * pad
            })
        }
    }

    private fun addDelivery(bubble: LinearLayout, message: GroupChat.Message) {
        val copies = message.deliveries
        val summary = if (key.group) GroupChat.deliverySummary(copies)
            else GroupChat.stateLabel(message.state.orEmpty())
        if (!key.group || copies.isNullOrEmpty()) {
            bubble.addView(GroupsScreen.note(this, summary, R.id.chat_delivery))
            return
        }
        val details = GroupsScreen.note(this, copies.joinToString("\n") {
            "${GroupChat.contact(it.member, names)}: ${GroupChat.stateLabel(it.state)}"
        } + "\n\n" + getString(R.string.chat_receipts))
        val toggle = GroupsScreen.button(this, "$summary  ·  ${getString(R.string.chat_details)}", R.id.chat_delivery) {
            if (!expanded.add(message.id)) expanded.remove(message.id)
            details.visibility = if (message.id in expanded) View.VISIBLE else View.GONE
        }
        details.visibility = if (message.id in expanded) View.VISIBLE else View.GONE
        bubble.addView(toggle)
        bubble.addView(details)
    }

    private fun confirmDelete() {
        AlertDialog.Builder(this).setTitle(R.string.chat_delete_confirm)
            .setMessage(getString(R.string.chat_delete_note, GroupChat.contact(key.id, names)))
            .setNegativeButton(android.R.string.cancel, null)
            .setPositiveButton(R.string.chat_delete) { _, _ ->
                NodeController.submit("personal_forget", JSONObject().put("contact", key.id)) { reply ->
                    runOnUiThread {
                        if (isDestroyed || isFinishing) return@runOnUiThread
                        if (reply.optBoolean("ok")) finish()
                        else status.text = reply.optString("error", "Could not delete the chat")
                    }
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
        send.isEnabled = false
        val complete: (JSONObject) -> Unit = { reply ->
            runOnUiThread {
                if (isDestroyed || isFinishing) return@runOnUiThread
                writing = false
                send.isEnabled = page != null
                val outcome = if (key.group) GroupChat.outcome(reply, retract = draft == null)
                    else GroupChat.personalOutcome(reply)
                status.text = outcome.note
                if (outcome.queued && draft != null) {
                    if (input.text.toString() == draft) input.text.clear()
                    previous.clear()
                    start = 0
                    page = null
                }
                read()
            }
        }
        try {
            if (key.group) NodeController.submitChat(request.put("group", key.id), complete)
            else NodeController.submit("queue", request, complete)
        } catch (_: java.util.concurrent.RejectedExecutionException) {
            complete(JSONObject().put("ok", false).put("error", "Network busy. Try sending again."))
        }
    }
}
