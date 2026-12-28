package org.estudely.pathweft

import android.app.Dialog
import android.app.Activity
import android.app.AlertDialog
import android.content.Intent
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.view.Gravity
import android.view.View
import android.view.accessibility.AccessibilityNodeInfo
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.widget.Button
import android.widget.LinearLayout
import android.widget.TextView
import android.widget.Toast
import org.json.JSONObject

/**
 * One group (E-7 part 2c, in the new look of D-56): who is in reach, the chat, every member with their dot, the key
 * changes that wait for the owner, the facts, and the owner's destructive actions, each behind a confirmation:
 * blocking the new identity of a key change (kept apart from approve and reject, D-24), forgetting the group (no
 * undo, D-28), and since D-62 (E-66) leaving the group, removing a member (admins) and blocking or unblocking a member
 * who is not a contact, from the member's row. A tap on a member who is a contact opens their page. The facts come
 * from the node's own answers; [GroupPagesModel] and [GroupActionsModel] decide what is shown and offered.
 */
class GroupDetailActivity : Activity() {
    private val handler = Handler(Looper.getMainLooper())
    private val texts by lazy { ResourceChatsTexts(resources) }
    private val actionTexts by lazy { GroupActionsResourceTexts(resources) }
    private val dialogs by lazy { GroupActionsDialogs(this) }
    private lateinit var look: Look
    private lateinit var group: String
    private lateinit var frame: PageFrame
    private lateinit var stopped: LinearLayout
    private lateinit var body: LinearLayout
    private lateinit var reachLine: TextView
    private lateinit var aboutLine: TextView
    private lateinit var internetLimitNote: TextView
    private lateinit var internetOffNote: TextView
    private lateinit var openChat: ActionButton
    private lateinit var invite: ActionButton
    private lateinit var inviteRows: KeyedRows<GroupInviteLine>
    private lateinit var keysHeading: View
    private lateinit var keysNote: TextView
    private lateinit var problem: TextView
    private lateinit var idFact: FactRow
    private lateinit var appFact: FactRow
    private lateinit var gapsFact: FactRow
    private lateinit var placesFact: FactRow
    private lateinit var memberRows: KeyedRows<MemberLine>
    private lateinit var keyRows: KeyedRows<GroupsUse.KeyChange>
    private var detail: GroupsUse.Detail? = null
    private var keysError = ""
    private var moreNotShown = false
    private var pinned = GroupsScreen.Pinned(emptySet(), emptyMap())
    /** The node IDs the person blocked; read with the group. */
    private var blocked = emptySet<String>()
    /** The invitations this phone sent for the group that wait (E-66, D-62 item 5; several since E-74). */
    private var invitations = emptyList<GroupActionsInvitation>()
    /** How many invitations may wait in one group, as the node says (`group_limit`); null when not known. */
    private var groupInviteLimit: Int? = null
    /** How many members and waiting invitations one group may have together (`member_limit`); null when not known. */
    private var groupMemberLimit: Int? = null
    /**
     * When the node last saved an invitation from this page (elapsed time), until a read of the group that started
     * after it has landed; Invite stays off meanwhile, so that it never offers the same person again or misses a limit.
     */
    private var invitedAt = 0L
    private lateinit var leave: Button
    private var reach: GroupReach? = null
    private var loading = false
    private var asking = false
    private var loadedAt = 0L
    private var askedAt = 0L
    private var reachFailedAt = 0L
    private var revision = -1L
    private var generation = 0

    private val tick = object : Runnable {
        override fun run() {
            refresh()
            handler.postDelayed(this, TICK_MS)
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        NodeController.initialize(this)
        look = Look(this)
        group = intent.getStringExtra(EXTRA_GROUP).orEmpty()
        frame = pageScreen(look, intent.getStringExtra("name")?.let { FeedText.clean(it, GroupsUse.NAME_CAP) } ?: "",
            R.id.group_detail_root)
        frame.title.id = R.id.group_detail_summary
        stopped = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            addView(look.pageNote(this@GroupDetailActivity, getString(R.string.groups_stopped), R.id.groups_stopped))
            addView(look.chatButton(this@GroupDetailActivity, ButtonStyle.QUIET).apply {
                text = texts.text(ChatsMsg.OPEN_NETWORK)
                setOnClickListener { Places.open(this@GroupDetailActivity, NavBar.Place.NETWORK) }
            }, LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { setMargins(look.px(20f), look.px(8f), look.px(20f), 0) })
        }
        body = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        frame.content.addView(stopped)
        frame.content.addView(body)

        // Who is in reach, as the person page says whether the path is open.
        reachLine = look.label(17.5f, look.live, look.semibold).apply {
            id = R.id.group_detail_reach
            setPadding(look.px(20f), look.px(2f), look.px(20f), 0)
            visibility = View.GONE
        }
        aboutLine = look.pageNote(this).apply { setPadding(look.px(20f), 0, look.px(20f), 0); visibility = View.GONE }
        internetLimitNote = look.pageNote(this).apply { setPadding(look.px(20f), 0, look.px(20f), 0); visibility = View.GONE }
        internetOffNote = look.pageNote(this).apply {
            setPadding(look.px(20f), 0, look.px(20f), 0)
            visibility = View.GONE
            // Only this note opens Settings → Internet chat; a tap does nothing else.
            setOnClickListener { startActivity(Intent(this@GroupDetailActivity, InternetSettingsActivity::class.java)) }
            // TalkBack hears what the tap does, as for a row's tap (no "button" role: other notes have none).
            accessibilityDelegate = object : View.AccessibilityDelegate() {
                override fun onInitializeAccessibilityNodeInfo(host: View, info: AccessibilityNodeInfo) {
                    super.onInitializeAccessibilityNodeInfo(host, info)
                    info.addAction(AccessibilityNodeInfo.AccessibilityAction(AccessibilityNodeInfo.ACTION_CLICK,
                        getString(R.string.group_actions_open_internet_settings)))
                }
            }
        }
        problem = look.pageNote(this).apply { setTextColor(look.wait); visibility = View.GONE }
        body.addView(reachLine)
        body.addView(aboutLine)
        body.addView(internetLimitNote)
        body.addView(internetOffNote)
        body.addView(problem)
        openChat = ActionButton(this, look, R.string.group_chat_open, R.drawable.ic_chat).apply {
            id = R.id.group_chat_open
            style(highlighted = true)
            visibility = View.GONE
            setOnClickListener { openChat() }
        }
        body.addView(openChat, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { setMargins(look.px(20f), look.px(14f), look.px(20f), 0) })

        // The members, each with their dot.
        body.addView(look.pageHeading(this, R.string.group_detail_members_title))
        val members = LinearLayout(this).apply { id = R.id.group_detail_members; orientation = LinearLayout.VERTICAL }
        body.addView(members)
        memberRows = KeyedRows(members, { it.id }, { MemberRow(this, look) }, { view, line -> (view as MemberRow).bind(line) })
        invite = ActionButton(this, look, R.string.group_page_invite, R.drawable.ic_plus).apply {
            id = R.id.group_invite_contact
            visibility = View.GONE
            setOnClickListener { detail?.let { pickContact(it) } }
        }
        body.addView(invite, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { setMargins(look.px(20f), look.px(8f), look.px(20f), 0) })
        // One line for each invitation this phone sent that waits (E-74: up to four in a group).
        val waiting = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        body.addView(waiting)
        inviteRows = KeyedRows(waiting, { it.offer }, { look.pageNote(this, "", R.id.group_invite_status) },
            { view, line -> (view as TextView).text = line.text })

        // Key changes, only when there is something to say.
        keysHeading = look.pageHeading(this, R.string.group_detail_keys_title).apply { visibility = View.GONE }
        body.addView(keysHeading)
        val keys = LinearLayout(this).apply { id = R.id.group_detail_keys; orientation = LinearLayout.VERTICAL }
        body.addView(keys)
        keyRows = KeyedRows(keys, { "${it.old}:${it.new}:${it.event}" }, { keyRow() }, { view, change -> bindKey(view, change) })
        keysNote = look.pageNote(this).apply { visibility = View.GONE }
        body.addView(keysNote)

        // The facts, as on the person page.
        val facts = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL; setPadding(0, look.px(16f), 0, 0) }
        idFact = FactRow(this, look, R.string.group_page_id, R.id.group_detail_id)
        appFact = FactRow(this, look, R.string.group_page_app, R.id.group_detail_channel)
        gapsFact = FactRow(this, look, R.string.group_detail_gaps_title, R.id.group_detail_gaps)
        placesFact = FactRow(this, look, R.string.group_page_places, R.id.group_detail_capacity)
        listOf(idFact, appFact, gapsFact, placesFact).forEach { facts.addView(it) }
        body.addView(facts)
        val end = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL; addView(look.chatDivider(this@GroupDetailActivity)) }
        end.addView(textButton(R.string.report_group, R.id.group_report, look.ink) { TermsDialogs(this).report("group $group") })
        leave = textButton(R.string.group_actions_leave, R.id.group_actions_leave, look.wait) { detail?.let { confirmLeave(it) } }
            .apply { visibility = View.GONE }
        end.addView(leave)
        end.addView(textButton(R.string.group_forget, R.id.group_forget, look.wait) { detail?.let { confirmForget(it) } })
        body.addView(end)
        body.visibility = View.GONE
        show()
    }

    /** A button that is only its words, as "Block Anna" on the person page, with a touch area of 48 dp. */
    private fun textButton(label: Int, viewId: Int, color: Int, click: () -> Unit): Button = Button(this).apply {
        id = viewId
        setText(label)
        isAllCaps = false
        stateListAnimator = null
        background = look.chatRipple(null)
        setTextColor(color)
        typeface = look.semibold
        setTextSize(android.util.TypedValue.COMPLEX_UNIT_SP, 16f)
        gravity = Gravity.START or Gravity.CENTER_VERTICAL
        minHeight = look.px(48f)
        minimumHeight = look.px(48f)
        setPadding(look.px(20f), 0, look.px(20f), 0)
        setOnClickListener { click() }
    }

    override fun onResume() {
        super.onResume()
        generation++
        loadedAt = 0
        askedAt = 0
        reachFailedAt = 0
        handler.post(tick)
    }

    override fun onPause() {
        generation++
        loading = false
        asking = false
        handler.removeCallbacks(tick)
        super.onPause()
    }

    // The data.

    private fun refresh() {
        if (group.isEmpty() || !NodeController.running) { detail = null; reach = null; show(); return }
        val now = SystemClock.elapsedRealtime()
        val seq = generation
        val current = NodeController.chatRevision
        // A busy chat changes the revision every second: the group is read again at most every 5 s for that.
        val changed = current != revision && now - loadedAt >= MIN_RELOAD_MS
        if (!loading && (changed || now - loadedAt >= REFRESH_MS)) {
            loading = true
            loadedAt = now
            val busy = { runOnUiThread { if (seq == generation) loading = false } }
            try {
                GroupsScreen.loadPinned(this) { found ->
                    try {
                        NodeController.submit("contact_blocks") { blocks ->
                            val readBlocks = if (blocks.optBoolean("ok")) ContactBlocks.parseBlockedIds(blocks) else null
                            try {
                        NodeController.submit("group_detail", JSONObject().put("group", group)) { response ->
                            runOnUiThread {
                                if (isFinishing || isDestroyed || seq != generation) return@runOnUiThread
                                loading = false
                                revision = current
                                found?.let { pinned = it }
                                readBlocks?.let { blocked = it }
                                if (!response.optBoolean("ok")) {
                                    problem.text = response.optString("error", "The group could not be read")
                                    problem.visibility = View.VISIBLE
                                    body.visibility = View.VISIBLE
                                    return@runOnUiThread
                                }
                                problem.visibility = View.GONE
                                val result = response.getJSONObject("result")
                                detail = GroupsUse.parseDetail(result.getJSONObject("show"), result.optJSONArray("keys"))
                                keysError = result.optString("keys_error")
                                moreNotShown = result.optBoolean("more_not_shown")
                                invitations = GroupActionsModel.parseInvitations(result)
                                groupInviteLimit = result.optInt("group_invitation_limit").takeIf { it > 0 }
                                groupMemberLimit = result.optInt("group_member_limit").takeIf { it > 0 }
                                // A read that started after the last saved invitation knows it: Invite is on again.
                                if (invitedAt != 0L && now >= invitedAt) { invitedAt = 0L; invite.isEnabled = true }
                                show()
                            }
                        }
                            } catch (_: java.util.concurrent.RejectedExecutionException) { busy() }
                        }
                    } catch (_: java.util.concurrent.RejectedExecutionException) { busy() }
                }
            } catch (_: java.util.concurrent.RejectedExecutionException) { busy() }
        }
        // An older node has no group_reach: then the members keep the exchange state, and it is asked rarely.
        if (!asking && now - askedAt >= REACH_MS && now - reachFailedAt >= REACH_FAILED_MS) {
            asking = true
            askedAt = now
            NodeController.ask("group_reach", JSONObject().put("group", group)) { reply ->
                val found = if (reply.optBoolean("ok")) GroupReach.parse(reply.optJSONObject("result")) else null
                runOnUiThread {
                    if (seq != generation) return@runOnUiThread
                    asking = false
                    reach = found
                    if (found == null) reachFailedAt = SystemClock.elapsedRealtime()
                    show()
                }
            }
        }
    }

    private fun show() {
        val running = NodeController.running && group.isNotEmpty()
        stopped.visibility = if (running) View.GONE else View.VISIBLE
        if (!running) { body.visibility = View.GONE; return }
        val shown = detail ?: return
        body.visibility = View.VISIBLE
        val name = shown.name ?: texts.text(ChatsMsg.GROUP_NO_NAME)
        if (frame.title.text.toString() != name) frame.title.text = name
        val owner = NodeController.publicIdentity.optString("id")
        val reachText = GroupPagesModel.reach(reach.takeIf { shown.ownerIsMember }, texts)
        reachLine.showText(reachText?.text)
        reachLine.setTextColor(when (reachText?.ink) { Ink.LIVE -> look.live; Ink.WAIT -> look.wait; else -> look.soft })
        val chat = shown.channel == AppAccessProtocol.CHAT_CHANNEL
        // A group of the built-in chat that the person left stays readable until it is forgotten (E-66).
        aboutLine.showText(GroupsUse.aboutLine(shown)?.let { getString(it) })
        // Notes only when they apply (5E): too many members for internet delivery, or internet chat off with an
        // internet contact in the group. The second opens Settings → Internet chat.
        val internetNotes = GroupPagesModel.internetNotes(shown, reach.takeIf { shown.ownerIsMember }, NodeController.internet, texts,
            actionTexts, blocked = blocked)
        internetLimitNote.showText(internetNotes.firstOrNull { !it.internetSettings }?.text)
        internetOffNote.showText(internetNotes.firstOrNull { it.internetSettings }?.text)
        val builtIn = shown.ownerIsMember && chat
        openChat.visibility = if (chat) View.VISIBLE else View.GONE
        // Who is in reach is asked only of a member: the node reports nobody's reach to somebody who left.
        val lines = GroupPagesModel.members(shown, owner, reach.takeIf { shown.ownerIsMember }, pinned.ids, pinned.names, texts,
            blocked, actionTexts)
        memberRows.show(lines)
        for (line in lines) bindActions(shown, owner, line)
        leave.visibility = if (GroupActionsModel.offersLeave(GroupActionsModel.leave(shown, owner))) View.VISIBLE else View.GONE
        val admin = shown.members.any { it.id == owner && it.role == "admin" }
        // Kept while invitations wait (E-74): at the group's or the phone's limit a tap says why it cannot invite.
        invite.visibility = if (builtIn && admin) View.VISIBLE else View.GONE
        val person = { id: String -> shown.members.firstOrNull { it.id == id }?.let { GroupPagesModel.memberName(it, pinned.ids, pinned.names) }
            ?: pinned.names[id]?.let { FeedText.clean(it, GroupsUse.NAME_CAP) }?.takeIf { it.isNotBlank() } ?: SavedMessages.shortId(id) }
        // An invitation goes only straight between two phones: without a direct link it waits until they meet.
        inviteRows.show(if (builtIn) GroupActionsModel.waitingLines(shown.pendingInvites, invitations, person, actionTexts,
            NodeController.internet.enabled, { id -> NodeController.internet.bound(id) },
            memberCount = shown.members.size) else emptyList())
        keyRows.show(if (keysError.isEmpty()) shown.keyChanges else emptyList())
        val anyKeys = shown.keyChanges.isNotEmpty() || keysError.isNotEmpty()
        keysHeading.visibility = if (anyKeys) View.VISIBLE else View.GONE
        keysNote.showText(keysError.takeIf { it.isNotEmpty() })
        idFact.value.showText(SavedMessages.shortId(shown.id))
        appFact.value.showText(GroupPagesModel.app(shown.channel, shown.channel?.let { appLabel(it) }, texts))
        gapsFact.value.showText(GroupsUse.gapsText(shown) + if (moreNotShown) "\n" + getString(R.string.groups_more_not_shown) else "")
        val places = shown.capacity?.let(GroupsUse::capacityLine)
        placesFact.visibility = if (places == null) View.GONE else View.VISIBLE
        places?.let { placesFact.value.showText(it) }
    }

    /** The name of the app that keeps a group, when Android lets Pathweft see that app; otherwise only its channel. */
    private fun appLabel(channel: String): String? = try {
        packageManager.getApplicationLabel(packageManager.getApplicationInfo(channel, 0)).toString().takeIf { it.isNotBlank() }
    } catch (_: Exception) { null }

    private fun keyRow(): View = LinearLayout(this).apply {
        id = R.id.group_key_row
        orientation = LinearLayout.VERTICAL
        setPadding(look.px(20f), look.px(8f), look.px(20f), look.px(10f))
        isFocusable = true
        addView(look.label(15.5f, look.ink).apply { setLineSpacing(0f, 1.1f) })
    }

    /** The button is in the attention colour only while the change waits for a decision; a decided one can be changed. */
    private fun bindKey(view: View, change: GroupsUse.KeyChange) {
        view as LinearLayout
        val shown = detail ?: return
        val text = GroupsUse.describeKeyChange(change, shown.members, pinned.names, hint = false)
        (view.getChildAt(0) as TextView).text = text
        view.contentDescription = text
        if (view.childCount > 1) view.removeViewAt(1)
        val style = if (GroupPagesModel.keyPending(change)) ButtonStyle.FIX else ButtonStyle.QUIET
        view.addView(look.chatButton(this, style).apply {
            setText(R.string.chats_review)
            setOnClickListener { detail?.let { decide(change) } }
        }, LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { topMargin = look.px(8f) })
    }

    // The member rows and leaving (E-66, D-62).

    /** A tap on a contact opens their page; the three dots, and a tap on somebody who is not a contact, what can be done. */
    private fun bindActions(shown: GroupsUse.Detail, owner: String, line: MemberLine) {
        val row = memberRows.view(line.id) as? MemberRow ?: return
        val member = shown.members.firstOrNull { it.id == line.id }
        val actions = member?.let { GroupActionsModel.memberActions(shown, owner, it, pinned.ids, blocked) }.orEmpty()
        // The questions name a member by their name in short ("Anna"); the menu's title keeps "Anna · 1a2b…".
        val short = if (line.id in pinned.ids) line.name else member?.label ?: SavedMessages.shortId(line.id)
        val told = GroupActionsModel.told(line.id in pinned.ids, line.id in blocked)
        val menu = { dialogs.member(group, groupName(shown), line.id, line.name, short, member?.label, told, actions) { loadedAt = 0 } }
        val contact = !line.self && line.id in pinned.ids
        val open: (() -> Unit)? = when {
            contact -> { -> openPerson(line.id, pinned.names[line.id]) }
            actions.isNotEmpty() -> menu
            else -> null
        }
        val openName = if (contact) getString(R.string.group_actions_open_person) else actionTexts.text(GroupActionsMsg.MEMBER_ACTIONS)
        row.actions(open, openName, menu.takeIf { actions.isNotEmpty() },
            getString(R.string.group_actions_member_menu, line.name).takeIf { actions.isNotEmpty() })
    }

    private fun openPerson(id: String, name: String?) {
        startActivity(Intent(this, PersonActivity::class.java).putExtra(PersonActivity.EXTRA_CONTACT, id)
            .putExtra(PersonActivity.EXTRA_NAME, name?.let { FeedText.clean(it, GroupsUse.NAME_CAP) }))
    }

    private fun groupName(shown: GroupsUse.Detail) = shown.name ?: SavedMessages.shortId(shown.id)

    private fun confirmLeave(shown: GroupsUse.Detail) {
        val owner = NodeController.publicIdentity.optString("id")
        val app = shown.channel?.takeIf { it != AppAccessProtocol.CHAT_CHANNEL }?.let { appLabel(it) ?: it }
        dialogs.leave(GroupActionsModel.leave(shown, owner), group, groupName(shown), app) { loadedAt = 0; reach = null }
    }

    // What the owner does.

    private fun openChat() {
        val shown = detail ?: return
        startActivity(Intent(this, GroupChatActivity::class.java)
            .putExtra(EXTRA_GROUP, shown.id)
            .putExtra("name", shown.name)
            // Alone only while still in it: after leaving, the one member left is somebody else (E-66).
            .putExtra("alone", shown.ownerIsMember && shown.members.size == 1))
    }

    /** Why no more invitations can be sent now, in a dialog with only "OK"; false when they can (E-74). */
    private fun tellFull(detail: GroupsUse.Detail): Boolean {
        val full = GroupActionsModel.inviteFull(detail, groupInviteLimit, groupMemberLimit, actionTexts) ?: return false
        AlertDialog.Builder(this).setTitle(full.title).setMessage(full.message).setPositiveButton(android.R.string.ok, null).show()
        return true
    }

    private fun pickContact(tapped: GroupsUse.Detail) {
        if (tellFull(tapped)) return
        try {
            NodeController.submit("contact_blocks") { response ->
                ifOpen {
                    if (!response.optBoolean("ok")) return@ifOpen toast(response, "Could not read contacts")
                    // The page may have read the group again meanwhile: its latest group and invitations count.
                    val detail = this.detail ?: tapped
                    if (tellFull(detail)) return@ifOpen
                    // People who already have an invitation to the group that waits are left out (E-74).
                    val contacts = GroupActionsModel.invitable(pinned.ids, ContactBlocks.parseBlockedIds(response), detail, invitations)
                        .sortedBy { pinned.names[it]?.lowercase() ?: it }
                    if (contacts.isEmpty()) {
                        Toast.makeText(this, R.string.group_invite_none, Toast.LENGTH_LONG).show()
                        return@ifOpen
                    }
                    val labels = contacts.map { GroupChat.contact(it, pinned.names) }.toTypedArray()
                    AlertDialog.Builder(this).setTitle(R.string.group_page_invite)
                        .setItems(labels) { _, index -> confirmInvite(detail, contacts[index], labels[index]) }
                        .setNegativeButton(android.R.string.cancel, null).show()
                }
            }
        } catch (_: java.util.concurrent.RejectedExecutionException) {
            Toast.makeText(this, "Pathweft is busy. Try again.", Toast.LENGTH_LONG).show()
        }
    }

    private fun confirmInvite(detail: GroupsUse.Detail, contact: String, label: String) {
        AlertDialog.Builder(this)
            .setTitle(getString(R.string.group_invite_confirm, label, detail.name ?: SavedMessages.shortId(group)))
            .setPositiveButton(R.string.group_invite_action) { _, _ ->
                // The page reads the group again while the questions are open: an invitation to the same person, or a
                // limit, that came meanwhile is said instead of sending a request the node refuses (E-74 review L1).
                val name = pinned.names[contact]?.let { FeedText.clean(it, GroupsUse.NAME_CAP) }?.takeIf { it.isNotBlank() }
                    ?: SavedMessages.shortId(contact)
                GroupActionsModel.refuseInvite(this.detail ?: detail, invitations, contact, name, groupInviteLimit,
                    groupMemberLimit, actionTexts)?.let { refused ->
                    AlertDialog.Builder(this).setTitle(refused.title).setMessage(refused.message)
                        .setPositiveButton(android.R.string.ok, null).show()
                    return@setPositiveButton
                }
                invite.isEnabled = false
                try {
                    NodeController.submitChat(JSONObject().put("command", "group_add").put("group", group).put("contact", contact)) { reply ->
                        ifOpen {
                            // Saved: Invite comes back with the next read of the group, which then lists it.
                            if (reply.optBoolean("ok")) invitedAt = SystemClock.elapsedRealtime() else invite.isEnabled = true
                            if (reply.optBoolean("ok")) Toast.makeText(this, R.string.group_invite_saved, Toast.LENGTH_LONG).show()
                            else toast(reply, "Could not invite this contact")
                            loadedAt = 0
                        }
                    }
                } catch (_: java.util.concurrent.RejectedExecutionException) {
                    invite.isEnabled = true
                    Toast.makeText(this, "Pathweft is busy. Try again.", Toast.LENGTH_LONG).show()
                }
            }
            .setNegativeButton(android.R.string.cancel, null).show()
    }

    private fun decide(change: GroupsUse.KeyChange) {
        // A third action, kept apart from the decision: it never happens as a side effect of approve or reject.
        val apart = if (GroupsUse.canBlockNew(change)) {
            SafeButton(Dialog.BUTTON_NEUTRAL, getString(R.string.group_block_new)) { confirmBlockNew(change) }
        } else {
            SafeButton(Dialog.BUTTON_NEUTRAL, getString(R.string.group_key_cancel))
        }
        safeDialog(getString(R.string.group_key_title), listOf(safeText(GroupsUse.decisionMessage(change))), listOf(
            apart,
            SafeButton(Dialog.BUTTON_NEGATIVE, getString(R.string.group_key_reject)) { send("group_key_reject", change) },
            SafeButton(Dialog.BUTTON_POSITIVE, getString(R.string.group_key_approve)) { send("group_key_approve", change) },
        )).show()
    }

    private fun send(operation: String, change: GroupsUse.KeyChange) = request(operation,
        JSONObject().put("group", change.group).put("old", change.old).put("new", change.new).put("event", change.event),
        "Could not record the decision")

    private fun confirmBlockNew(change: GroupsUse.KeyChange) {
        AlertDialog.Builder(this)
            .setTitle(getString(R.string.group_block_new_title, SavedMessages.shortId(change.new)))
            .setMessage(GroupsUse.blockNewMessage(change))
            .setPositiveButton(R.string.group_block_new_action) { _, _ ->
                request("contact_block", JSONObject().put("contact", change.new), "Could not block the identity")
            }
            .setNegativeButton(android.R.string.cancel, null)
            .show()
    }

    private fun confirmForget(detail: GroupsUse.Detail) {
        AlertDialog.Builder(this)
            .setTitle(getString(R.string.group_forget_title, detail.name ?: SavedMessages.shortId(detail.id)))
            .setMessage(GroupsUse.forgetMessage(detail.name))
            .setPositiveButton(R.string.group_forget_action) { _, _ ->
                try {
                    NodeController.submit("group_forget", JSONObject().put("group", detail.id)) { response ->
                        ifOpen {
                            toast(response, "Could not forget the group")
                            if (response.optBoolean("ok")) finish() else loadedAt = 0
                        }
                    }
                } catch (_: java.util.concurrent.RejectedExecutionException) {
                    Toast.makeText(this, "Pathweft is busy. Try again.", Toast.LENGTH_LONG).show()
                }
            }
            .setNegativeButton(android.R.string.cancel, null)
            .show()
    }

    private fun request(operation: String, payload: JSONObject, failure: String) {
        try {
            NodeController.submit(operation, payload) { response -> ifOpen { toast(response, failure); loadedAt = 0 } }
        } catch (_: java.util.concurrent.RejectedExecutionException) {
            Toast.makeText(this, "Pathweft is busy. Try again.", Toast.LENGTH_LONG).show()
        }
    }

    private fun toast(response: JSONObject, failure: String) {
        val message = if (response.optBoolean("ok")) NodeController.lastMessage else response.optString("error", failure)
        Toast.makeText(this, message, Toast.LENGTH_LONG).show()
    }

    companion object {
        const val EXTRA_GROUP = "group"
        private const val TICK_MS = 1_000L
        private const val REFRESH_MS = 10_000L
        /** At least so long between two reads of the group that only a change of the chat asks for. */
        private const val MIN_RELOAD_MS = 5_000L
        private const val REACH_MS = 5_000L
        private const val REACH_FAILED_MS = 60_000L
    }
}
