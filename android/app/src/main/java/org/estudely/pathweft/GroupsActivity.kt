package org.estudely.pathweft

import android.app.Dialog
import android.Manifest
import android.app.Activity
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.text.InputType
import android.util.TypedValue
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.TextView
import android.widget.Toast
import org.json.JSONObject

/**
 * The Groups page above Chats (D-56): the invitations, which only the owner decides here and never an app; joining
 * with an invitation reference; and every group on this phone, also those of other apps, which move to that app's page
 * later. "Join a group" on Chats and the invitation rows of Chats and Network lead here.
 */
class GroupsActivity : Activity() {
    private val handler = Handler(Looper.getMainLooper())
    private val texts by lazy { ResourceChatsTexts(resources) }
    private lateinit var look: Look
    private lateinit var stopped: LinearLayout
    private lateinit var body: LinearLayout
    private lateinit var invitationsEmpty: TextView
    private lateinit var invitationsError: TextView
    private lateinit var input: EditText
    private lateinit var error: TextView
    private lateinit var note: TextView
    private lateinit var groupsEmpty: TextView
    private lateinit var capacity: TextView
    private lateinit var invitationRows: KeyedRows<InvitationLine>
    private lateinit var groupRows: KeyedRows<GroupLine>
    private var overview: GroupsUse.Overview? = null
    private var names = emptyMap<String, String>()
    private var loading = false
    private var loadedAt = 0L
    private var revision = -1L
    private var generation = 0
    /** Opened from an invitation row: with exactly one invitation to decide, its review opens by itself, once. */
    private var reviewAsked = false
    private var reviewing: Dialog? = null
    private var draft = ""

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
        draft = savedInstanceState?.getString(STATE_DRAFT) ?: ""
        reviewAsked = savedInstanceState?.getBoolean(STATE_REVIEWED) ?: !intent.getBooleanExtra(EXTRA_REVIEW, false)
        val frame = pageScreen(look, getString(R.string.groups_title), R.id.groups_screen_root, keyboard = true)
        stopped = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            addView(look.pageNote(this@GroupsActivity, getString(R.string.groups_stopped), R.id.groups_stopped))
            addView(look.chatButton(this@GroupsActivity, ButtonStyle.QUIET).apply {
                text = texts.text(ChatsMsg.OPEN_NETWORK)
                setOnClickListener { Places.open(this@GroupsActivity, NavBar.Place.NETWORK) }
            }, LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { setMargins(look.px(20f), look.px(8f), look.px(20f), 0) })
        }
        body = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        frame.content.addView(stopped)
        frame.content.addView(body)

        // Invitations.
        body.addView(look.pageHeading(this, R.string.groups_invitations_title, line = false))
        body.addView(look.pageNote(this, getString(R.string.groups_invitations_intro)))
        val invitationList = LinearLayout(this).apply { id = R.id.group_invitations_list; orientation = LinearLayout.VERTICAL }
        body.addView(invitationList)
        invitationsEmpty = look.pageNote(this, getString(R.string.groups_invitations_empty), R.id.group_invitations_empty)
            .apply { visibility = View.GONE }
        invitationsError = look.pageNote(this).apply { setTextColor(look.wait); visibility = View.GONE }
        body.addView(invitationsEmpty)
        body.addView(invitationsError)
        invitationRows = KeyedRows(invitationList, { it.key }, { InvitationRow(this, look) { line -> review(line) } },
            { view, line -> (view as InvitationRow).bind(line) })

        // Joining with a reference. A scan only fills the box: nothing is imported by looking at a code.
        body.addView(look.pageHeading(this, R.string.groups_invite_import_title))
        body.addView(look.pageNote(this, getString(R.string.group_page_join_intro)))
        input = EditText(this).apply {
            id = R.id.group_invite_input
            setHint(R.string.groups_invite_hint)
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
            isSingleLine = true
            setText(draft)
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 16.5f)
            setTextColor(look.ink)
            setHintTextColor(look.soft)
            typeface = look.text
            minHeight = look.px(50f)
            background = look.chatShape(look.bar)
            setPadding(look.px(15f), look.px(8f), look.px(15f), look.px(8f))
        }
        body.addView(input, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { setMargins(look.px(20f), look.px(8f), look.px(20f), 0) })
        val buttons = LinearLayout(this).apply { setPadding(look.px(20f), look.px(10f), look.px(20f), 0) }
        buttons.addView(look.chatButton(this, ButtonStyle.GO).apply {
            id = R.id.group_invite_import
            setText(R.string.groups_invite_import)
            setOnClickListener { importReference() }
        }, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f).apply { marginEnd = look.px(5f) })
        buttons.addView(look.chatButton(this, ButtonStyle.QUIET).apply {
            id = R.id.group_invite_scan
            setText(R.string.groups_invite_scan)
            setOnClickListener { scan() }
        }, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f).apply { marginStart = look.px(5f) })
        body.addView(buttons)
        error = look.pageNote(this, "", R.id.group_invite_error).apply { setTextColor(look.wait); visibility = View.GONE }
        body.addView(error)
        note = look.pageNote(this, getString(R.string.groups_invite_note), R.id.group_invite_note, size = 14f)
        body.addView(note)

        // Every group on this phone.
        body.addView(look.pageHeading(this, R.string.group_page_on_this_phone))
        val groupList = LinearLayout(this).apply { id = R.id.groups_list; orientation = LinearLayout.VERTICAL }
        body.addView(groupList)
        groupsEmpty = look.pageNote(this, getString(R.string.groups_empty), R.id.groups_empty).apply { visibility = View.GONE }
        body.addView(groupsEmpty)
        groupRows = KeyedRows(groupList, { it.id }, { GroupRow(this, look) { line -> openGroup(line.id) } },
            { view, line -> (view as GroupRow).bind(line) })
        body.addView(ActionButton(this, look, R.string.groups_create, R.drawable.ic_plus).apply {
            id = R.id.groups_create
            setOnClickListener { GroupCreate.ask(this@GroupsActivity) { group -> loadedAt = 0; openGroup(group) } }
        }, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { setMargins(look.px(20f), look.px(10f), look.px(20f), 0) })
        capacity = look.pageNote(this, "", R.id.groups_capacity, size = 14f).apply { setPadding(look.px(20f), look.px(16f), look.px(20f), 0) }
        body.addView(capacity)
        show()
    }

    override fun onSaveInstanceState(outState: Bundle) {
        super.onSaveInstanceState(outState)
        outState.putString(STATE_DRAFT, input.text.toString())
        outState.putBoolean(STATE_REVIEWED, reviewAsked)
    }

    override fun onResume() {
        super.onResume()
        generation++
        loadedAt = 0
        handler.post(tick)
    }

    override fun onPause() {
        generation++
        loading = false
        handler.removeCallbacks(tick)
        super.onPause()
    }

    private fun refresh() {
        if (!NodeController.running) { overview = null; show(); return }
        val now = SystemClock.elapsedRealtime()
        val current = NodeController.chatRevision
        // A busy chat changes the revision every second; each read here reads every group's file (E-66 review).
        if (loading || now - loadedAt < MIN_RELOAD_MS || (current == revision && now - loadedAt < REFRESH_MS)) return
        loading = true
        loadedAt = now
        val seq = generation
        val busy = { runOnUiThread { if (seq == generation) loading = false } }
        try {
            GroupsScreen.loadPinned(this) { pinned ->
                try {
                    NodeController.submit("groups_overview") { response ->
                        runOnUiThread {
                            if (isFinishing || isDestroyed || seq != generation) return@runOnUiThread
                            loading = false
                            revision = current
                            names = pinned?.names ?: names
                            if (!response.optBoolean("ok")) {
                                invitationsError.text = response.optString("error", "Groups could not be read")
                                invitationsError.visibility = View.VISIBLE
                                return@runOnUiThread
                            }
                            val result = response.getJSONObject("result")
                            overview = GroupsUse.parseOverview(result)
                            show(result.optString("invitations_error"), result.optBoolean("more_not_shown"))
                        }
                    }
                } catch (_: java.util.concurrent.RejectedExecutionException) { busy() }
            }
        } catch (_: java.util.concurrent.RejectedExecutionException) { busy() }
    }

    private fun show(invitationsProblem: String = "", moreNotShown: Boolean = false) {
        val running = NodeController.running
        stopped.visibility = if (running) View.GONE else View.VISIBLE
        body.visibility = if (running) View.VISIBLE else View.GONE
        val shown = overview ?: return
        val now = System.currentTimeMillis()
        val invitations = GroupPagesModel.invitations(shown.invitations, names, now, texts,
            shown.groups.mapNotNull { group -> group.name?.let { group.id to it } }.toMap())
        invitationRows.show(invitations)
        invitationsError.text = invitationsProblem
        invitationsError.visibility = if (invitationsProblem.isEmpty()) View.GONE else View.VISIBLE
        invitationsEmpty.visibility = if (invitationsProblem.isEmpty() && invitations.isEmpty()) View.VISIBLE else View.GONE
        if (invitationsProblem.isEmpty() && hasWindowFocus()) ChatNotifications.clear(this, invitation = true)
        val groups = GroupPagesModel.groups(shown.groups, texts)
        groupRows.show(groups)
        groupsEmpty.visibility = if (groups.isEmpty()) View.VISIBLE else View.GONE
        capacity.text = listOfNotNull(shown.capacity?.let(GroupsUse::capacityLine),
            getString(R.string.groups_more_not_shown).takeIf { moreNotShown }).joinToString("\n")
        note.text = getString(R.string.groups_invite_note) + (shown.refusedOffers?.let { "\n" + GroupsUse.refusedOffersLine(it) } ?: "")
        if (!reviewAsked) {
            reviewAsked = true
            shown.invitations.singleOrNull { GroupsUse.canDecide(it) }?.let { only ->
                invitations.firstOrNull { it.key == "invitation:${only.group}:${only.offer}" }?.let { review(it) }
            }
        }
    }

    private fun openGroup(group: String) =
        startActivity(Intent(this, GroupDetailActivity::class.java).putExtra(GroupDetailActivity.EXTRA_GROUP, group))

    private fun review(line: InvitationLine) {
        val invitation = overview?.invitations?.firstOrNull { "invitation:${it.group}:${it.offer}" == line.key } ?: return
        if (!GroupsUse.canDecide(invitation) || reviewing?.isShowing == true) return
        val buttons = mutableListOf(SafeButton(Dialog.BUTTON_NEUTRAL, getString(R.string.groups_invite_close)))
        if (GroupsUse.canDecline(invitation)) {
            buttons.add(SafeButton(Dialog.BUTTON_NEGATIVE, getString(R.string.groups_invite_decline)) {
                decide("group_invite_decline", invitation)
            })
        }
        if (GroupsUse.canAccept(invitation)) {
            buttons.add(SafeButton(Dialog.BUTTON_POSITIVE, getString(R.string.groups_invite_accept)) {
                decide("group_invite_accept", invitation)
            })
        }
        reviewing = safeDialog(getString(R.string.groups_invite_review_title),
            listOf(safeText(GroupsUse.reviewMessage(invitation, names))), buttons).apply { show() }
    }

    private fun decide(operation: String, invitation: GroupsUse.Invitation) {
        try {
            NodeController.submit(operation, GroupsUse.decisionPayload(operation, invitation)) { response ->
                ifOpen { toast(response, "Could not answer the invitation"); loadedAt = 0 }
            }
        } catch (_: java.util.concurrent.RejectedExecutionException) {
            Toast.makeText(this, "Pathweft is busy. Try again.", Toast.LENGTH_LONG).show()
        }
    }

    private fun importReference() {
        val problem = GroupInviteReference.problem(input.text.toString())
        error.text = problem ?: ""
        error.visibility = if (problem == null) View.GONE else View.VISIBLE
        if (problem != null) return
        try {
            NodeController.submit("group_invite_import", JSONObject().put("reference", GroupInviteReference.clean(input.text.toString()))) { response ->
                ifOpen {
                    if (response.optBoolean("ok")) { input.setText(""); draft = "" }
                    toast(response, "Could not import the invitation")
                    loadedAt = 0
                }
            }
        } catch (_: java.util.concurrent.RejectedExecutionException) {
            Toast.makeText(this, "Pathweft is busy. Try again.", Toast.LENGTH_LONG).show()
        }
    }

    private fun toast(response: JSONObject, failure: String) {
        val message = if (response.optBoolean("ok")) NodeController.lastMessage else response.optString("error", failure)
        Toast.makeText(this, message, Toast.LENGTH_LONG).show()
    }

    private fun scan() {
        if (checkSelfPermission(Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED) {
            @Suppress("DEPRECATION") startActivityForResult(
                Intent(this, ScannerActivity::class.java).putExtra(ScannerActivity.EXTRA_KIND, ScannerActivity.KIND_GROUP_INVITE),
                SCAN_REQUEST)
        } else requestPermissions(arrayOf(Manifest.permission.CAMERA), CAMERA_REQUEST)
    }

    @Deprecated("Plain Activity result API; this app has no AndroidX dependency.")
    override fun onActivityResult(code: Int, resultCode: Int, data: Intent?) {
        @Suppress("DEPRECATION") super.onActivityResult(code, resultCode, data)
        val scanned = data?.getStringExtra(ScannerActivity.EXTRA_CARD)
        if (code == SCAN_REQUEST && resultCode == RESULT_OK && scanned != null) {
            // The scan fills the box. The owner presses Import, so nothing is imported by looking at a code.
            draft = scanned
            input.setText(scanned)
        }
    }

    override fun onRequestPermissionsResult(code: Int, permissions: Array<out String>, results: IntArray) {
        super.onRequestPermissionsResult(code, permissions, results)
        when {
            code == CAMERA_REQUEST && results.firstOrNull() == PackageManager.PERMISSION_GRANTED -> scan()
            code == CAMERA_REQUEST && results.isNotEmpty() ->
                Toast.makeText(this, R.string.groups_camera_denied, Toast.LENGTH_LONG).show()
        }
    }

    companion object {
        /** Open the review of the only invitation that waits for the owner, if there is exactly one. */
        const val EXTRA_REVIEW = "review"
        private const val STATE_DRAFT = "draft"
        private const val STATE_REVIEWED = "reviewed"
        private const val CAMERA_REQUEST = 61
        private const val SCAN_REQUEST = 62
        private const val TICK_MS = 1_000L
        private const val REFRESH_MS = 10_000L
        /** At least so long between two reads that only a change of a chat asks for. */
        private const val MIN_RELOAD_MS = 5_000L
    }
}
