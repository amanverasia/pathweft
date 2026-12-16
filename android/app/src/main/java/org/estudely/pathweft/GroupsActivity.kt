package org.estudely.pathweft

import android.Manifest
import android.app.Activity
import android.app.AlertDialog
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Bundle
import android.text.InputType
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.TextView
import android.widget.Toast
import org.json.JSONObject

/**
 * The owner can inspect any group and decide invitations. New chats belong to the built-in app.
 */
class GroupsActivity : Activity() {
    private lateinit var root: LinearLayout
    private var renderSeq = 0
    private var draft = ""

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        NodeController.initialize(this)
        root = GroupsScreen.column(this, R.id.groups_screen_root)
        draft = savedInstanceState?.getString(STATE_DRAFT) ?: ""
    }

    override fun onSaveInstanceState(outState: Bundle) {
        super.onSaveInstanceState(outState)
        outState.putString(STATE_DRAFT, currentDraft())
    }

    override fun onResume() {
        super.onResume()
        render()
    }

    private fun currentDraft(): String = root.findViewById<EditText>(R.id.group_invite_input)?.text?.toString() ?: draft

    private fun render() {
        draft = currentDraft()
        val seq = ++renderSeq
        root.removeAllViews()
        root.addView(TextView(this).apply {
            setText(R.string.groups_title)
            textSize = 24f
        })
        root.addView(GroupsScreen.note(this, getString(R.string.groups_intro)))
        if (!NodeController.running) {
            root.addView(GroupsScreen.note(this, getString(R.string.groups_stopped), R.id.groups_stopped))
            return
        }
        root.addView(LinearLayout(this).apply {
            addView(GroupsScreen.button(this@GroupsActivity, getString(R.string.groups_create), R.id.groups_create) {
                createGroup()
            }, LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f))
            addView(GroupsScreen.button(this@GroupsActivity, getString(R.string.groups_refresh), R.id.groups_refresh) {
                render()
            })
        })
        val capacity = GroupsScreen.note(this, "", R.id.groups_capacity)
        val groupList = LinearLayout(this).apply { id = R.id.groups_list; orientation = LinearLayout.VERTICAL }
        val inviteList = LinearLayout(this).apply { id = R.id.group_invitations_list; orientation = LinearLayout.VERTICAL }
        root.addView(capacity)
        root.addView(GroupsScreen.heading(this, R.string.groups_list_title, top = 8))
        root.addView(groupList)
        root.addView(GroupsScreen.heading(this, R.string.groups_invitations_title))
        root.addView(GroupsScreen.note(this, getString(R.string.groups_invitations_intro)))
        root.addView(inviteList)
        addImport()
        GroupsScreen.loadPinned(this) { pinned ->
            NodeController.submit("groups_overview") { response ->
                runOnUiThread {
                    if (isFinishing || isDestroyed || seq != renderSeq) return@runOnUiThread
                    if (!response.optBoolean("ok")) {
                        groupList.addView(TextView(this).apply {
                            text = response.optString("error", "Groups could not be read")
                        })
                        return@runOnUiThread
                    }
                    showOverview(GroupsUse.parseOverview(response.getJSONObject("result")),
                        response.getJSONObject("result").optString("invitations_error"),
                        response.getJSONObject("result").optBoolean("more_not_shown"), pinned,
                        capacity, groupList, inviteList)
                }
            }
        }
    }

    private fun createGroup() {
        val name = EditText(this).apply {
            id = R.id.group_name
            setHint(R.string.group_name_hint)
            isSingleLine = true
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_CAP_SENTENCES
        }
        val dialog = AlertDialog.Builder(this)
            .setTitle(R.string.groups_create)
            .setView(name)
            .setPositiveButton(R.string.group_create_action, null)
            .setNegativeButton(android.R.string.cancel, null)
            .show()
        val create = dialog.getButton(AlertDialog.BUTTON_POSITIVE)
        create.setOnClickListener {
            val value = name.text.toString()
            val problem = GroupChat.nameProblem(value)
            if (problem != null) {
                name.error = problem
                return@setOnClickListener
            }
            create.isEnabled = false
            NodeController.submitChat(JSONObject().put("command", "group_create").put("name", value)) { reply ->
                runOnUiThread {
                    if (isFinishing || isDestroyed) return@runOnUiThread
                    create.isEnabled = true
                    if (!reply.optBoolean("ok")) {
                        name.error = reply.optString("error", "Could not create the group")
                    } else {
                        val group = reply.getJSONObject("result").getString("group")
                        render()
                        if (dialog.isShowing) {
                            dialog.dismiss()
                            startActivity(Intent(this, GroupDetailActivity::class.java)
                                .putExtra(GroupDetailActivity.EXTRA_GROUP, group))
                        }
                    }
                }
            }
        }
    }

    private fun showOverview(
        overview: GroupsUse.Overview,
        invitationsError: String,
        moreNotShown: Boolean,
        pinned: GroupsScreen.Pinned?,
        capacity: TextView,
        groupList: LinearLayout,
        inviteList: LinearLayout,
    ) {
        capacity.text = (overview.capacity?.let(GroupsUse::capacityLine) ?: "") +
            if (moreNotShown) "\n" + getString(R.string.groups_more_not_shown) else ""
        overview.refusedOffers?.let { count ->
            root.findViewById<TextView>(R.id.group_invite_note)?.text =
                getString(R.string.groups_invite_note) + "\n" + GroupsUse.refusedOffersLine(count)
        }
        if (overview.groups.isEmpty()) {
            groupList.addView(TextView(this).apply { id = R.id.groups_empty; setText(R.string.groups_empty) })
        }
        for (group in overview.groups) {
            groupList.addView(GroupsScreen.button(this, GroupsUse.describeGroup(group), R.id.group_row) {
                startActivity(Intent(this, GroupDetailActivity::class.java).putExtra(GroupDetailActivity.EXTRA_GROUP, group.id))
            })
        }
        if (invitationsError.isNotEmpty()) {
            inviteList.addView(TextView(this).apply { text = invitationsError })
        } else if (hasWindowFocus()) {
            ChatNotifications.clear(this, invitation = true)
        }
        if (invitationsError.isEmpty() && overview.invitations.isEmpty()) {
            inviteList.addView(TextView(this).apply { id = R.id.group_invitations_empty; setText(R.string.groups_invitations_empty) })
        }
        val names = pinned?.names ?: emptyMap()
        val now = System.currentTimeMillis()
        for (invitation in overview.invitations) {
            inviteList.addView(GroupsScreen.button(this, GroupsUse.describeInvitation(invitation, names, now), R.id.group_invitation_row) {
                if (GroupsUse.canDecide(invitation)) review(invitation, names)
            })
        }
    }

    private fun review(invitation: GroupsUse.Invitation, names: Map<String, String>) {
        val dialog = AlertDialog.Builder(this)
            .setTitle(R.string.groups_invite_review_title)
            .setMessage(GroupsUse.reviewMessage(invitation, names))
            .setNeutralButton(R.string.groups_invite_close, null)
        if (GroupsUse.canAccept(invitation)) {
            dialog.setPositiveButton(R.string.groups_invite_accept) { _, _ -> decide("group_invite_accept", invitation) }
        }
        if (GroupsUse.canDecline(invitation)) {
            dialog.setNegativeButton(R.string.groups_invite_decline) { _, _ -> decide("group_invite_decline", invitation) }
        }
        dialog.show()
    }

    private fun decide(operation: String, invitation: GroupsUse.Invitation) {
        NodeController.submit(operation, GroupsUse.decisionPayload(operation, invitation)) { response ->
            runOnUiThread {
                if (isFinishing || isDestroyed) return@runOnUiThread
                toast(response, "Could not answer the invitation")
                render()
            }
        }
    }

    private fun addImport() {
        root.addView(GroupsScreen.heading(this, R.string.groups_invite_import_title))
        root.addView(GroupsScreen.note(this, getString(R.string.groups_invite_import_intro)))
        val input = EditText(this).apply {
            id = R.id.group_invite_input
            setHint(R.string.groups_invite_hint)
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
            setText(draft)
        }
        val error = GroupsScreen.note(this, "", R.id.group_invite_error)
        root.addView(input)
        root.addView(error)
        root.addView(GroupsScreen.button(this, getString(R.string.groups_invite_import), R.id.group_invite_import) {
            val problem = GroupInviteReference.problem(input.text.toString())
            error.text = problem ?: ""
            if (problem == null) importReference(GroupInviteReference.clean(input.text.toString()), input)
        })
        root.addView(GroupsScreen.button(this, getString(R.string.groups_invite_scan), R.id.group_invite_scan) { scan() })
        root.addView(GroupsScreen.note(this, getString(R.string.groups_invite_note), R.id.group_invite_note))
    }

    private fun importReference(reference: String, input: EditText) {
        NodeController.submit("group_invite_import", JSONObject().put("reference", reference)) { response ->
            runOnUiThread {
                if (isFinishing || isDestroyed) return@runOnUiThread
                if (response.optBoolean("ok")) {
                    input.setText("")
                    draft = ""
                }
                toast(response, "Could not import the invitation")
                render()
            }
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
            root.findViewById<EditText>(R.id.group_invite_input)?.setText(scanned)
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

    private companion object {
        const val STATE_DRAFT = "draft"
        const val CAMERA_REQUEST = 61
        const val SCAN_REQUEST = 62
    }
}
