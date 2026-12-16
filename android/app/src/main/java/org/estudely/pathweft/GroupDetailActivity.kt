package org.estudely.pathweft

import android.app.Activity
import android.app.AlertDialog
import android.content.Intent
import android.os.Bundle
import android.widget.LinearLayout
import android.widget.TextView
import android.widget.Toast
import org.json.JSONObject

/**
 * One group (E-7 part 2c on Android): its members, the key changes that wait for the owner, the log gaps, and the
 * owner's two destructive actions, each behind a confirmation: blocking the new identity of a key change (kept apart
 * from approve and reject, D-24) and forgetting the group (no undo, D-28). The facts come from the node's own answers.
 */
class GroupDetailActivity : Activity() {
    private lateinit var root: LinearLayout
    private lateinit var group: String
    private var renderSeq = 0

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        NodeController.initialize(this)
        group = intent.getStringExtra(EXTRA_GROUP).orEmpty()
        root = GroupsScreen.column(this, R.id.group_detail_root)
    }

    override fun onResume() {
        super.onResume()
        render()
    }

    private fun render() {
        val seq = ++renderSeq
        root.removeAllViews()
        root.addView(TextView(this).apply {
            setText(R.string.groups_title)
            textSize = 24f
        })
        if (group.isEmpty() || !NodeController.running) {
            root.addView(GroupsScreen.note(this, getString(R.string.groups_stopped), R.id.groups_stopped))
            return
        }
        val summary = GroupsScreen.note(this, "", R.id.group_detail_summary)
        val members = LinearLayout(this).apply { id = R.id.group_detail_members; orientation = LinearLayout.VERTICAL }
        val keys = LinearLayout(this).apply { id = R.id.group_detail_keys; orientation = LinearLayout.VERTICAL }
        val gaps = GroupsScreen.note(this, "", R.id.group_detail_gaps)
        root.addView(summary)
        root.addView(GroupsScreen.heading(this, R.string.group_detail_keys_title, top = 8))
        root.addView(keys)
        root.addView(GroupsScreen.heading(this, R.string.group_detail_members_title))
        root.addView(members)
        root.addView(GroupsScreen.heading(this, R.string.group_detail_gaps_title))
        root.addView(gaps)
        GroupsScreen.loadPinned(this) { pinned ->
            NodeController.submit("group_detail", JSONObject().put("group", group)) { response ->
                runOnUiThread {
                    if (isFinishing || isDestroyed || seq != renderSeq) return@runOnUiThread
                    if (!response.optBoolean("ok")) {
                        summary.text = response.optString("error", "The group could not be read")
                        return@runOnUiThread
                    }
                    val result = response.getJSONObject("result")
                    val detail = GroupsUse.parseDetail(result.getJSONObject("show"), result.optJSONArray("keys"))
                    show(detail, pinned ?: GroupsScreen.Pinned(emptySet(), emptyMap()),
                        result.optString("keys_error"), result.optBoolean("more_not_shown"), summary, keys, members, gaps)
                }
            }
        }
    }

    private fun show(
        detail: GroupsUse.Detail,
        pinned: GroupsScreen.Pinned,
        keysError: String,
        moreNotShown: Boolean,
        summary: TextView,
        keys: LinearLayout,
        members: LinearLayout,
        gaps: TextView,
    ) {
        summary.text = buildString {
            append(detail.name ?: "Group (name not available)")
            append("\nID ${SavedMessages.shortId(detail.id)}")
            detail.channel?.let { append("\nApp channel: $it") }
            if (!detail.ownerIsMember) append("\n").append(getString(R.string.group_detail_not_member))
            detail.capacity?.let { append("\n").append(GroupsUse.capacityLine(it)) }
            if (detail.membersWithoutRoute > 0) {
                append("\n${detail.membersWithoutRoute} members have no direct route yet.")
            }
        }
        if (detail.ownerIsMember && detail.channel == AppAccessProtocol.CHAT_CHANNEL) {
            val actions = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
            root.addView(actions, root.indexOfChild(summary) + 1)
            actions.addView(GroupsScreen.button(this, getString(R.string.group_chat_open), R.id.group_chat_open) {
                startActivity(Intent(this, GroupChatActivity::class.java)
                    .putExtra(EXTRA_GROUP, detail.id)
                    .putExtra("name", detail.name)
                    .putExtra("alone", detail.members.size == 1))
            })
            val owner = NodeController.publicIdentity.optString("id")
            if (detail.pendingInvite != null) {
                val line = if (detail.pendingInvite == "delivered") R.string.group_invite_delivered
                    else R.string.group_invite_waiting
                actions.addView(GroupsScreen.note(this, getString(line)))
                actions.addView(GroupsScreen.button(this, getString(R.string.groups_refresh), R.id.groups_refresh) {
                    render()
                })
            } else if (detail.members.any { it.id == owner && it.role == "admin" }) {
                actions.addView(GroupsScreen.button(this, getString(R.string.group_invite_contact), R.id.group_invite_contact) {
                    pickContact(detail, pinned)
                })
            }
        }
        if (keysError.isNotEmpty()) keys.addView(TextView(this).apply { text = keysError })
        else if (detail.keyChanges.isEmpty()) {
            keys.addView(TextView(this).apply { setText(R.string.group_detail_keys_none) })
        }
        for (change in detail.keyChanges) {
            keys.addView(GroupsScreen.button(this, GroupsUse.describeKeyChange(change, detail.members, pinned.names), R.id.group_key_row) {
                decide(change, detail)
            })
        }
        for (member in detail.members) {
            members.addView(GroupsScreen.note(this, GroupsUse.describeMember(member, detail.members, pinned.ids, pinned.names)))
        }
        gaps.text = GroupsUse.gapsText(detail) + if (moreNotShown) "\n" + getString(R.string.groups_more_not_shown) else ""
        root.addView(GroupsScreen.button(this, getString(R.string.report_group), R.id.group_report) { TermsDialogs(this).report("group $group") })
        root.addView(GroupsScreen.button(this, getString(R.string.group_forget), R.id.group_forget) { confirmForget(detail) })
    }

    private fun pickContact(detail: GroupsUse.Detail, pinned: GroupsScreen.Pinned) {
        NodeController.submit("contact_blocks") { response ->
            runOnUiThread {
                if (isFinishing || isDestroyed) return@runOnUiThread
                if (!response.optBoolean("ok")) {
                    toast(response, "Could not read contacts")
                    return@runOnUiThread
                }
                val excluded = ContactBlocks.parseBlockedIds(response) + detail.members.map { it.id }
                val contacts = (pinned.ids - excluded).sortedBy { pinned.names[it]?.lowercase() ?: it }
                if (contacts.isEmpty()) {
                    Toast.makeText(this, R.string.group_invite_none, Toast.LENGTH_LONG).show()
                    return@runOnUiThread
                }
                val labels = contacts.map { GroupChat.contact(it, pinned.names) }.toTypedArray()
                AlertDialog.Builder(this).setTitle(R.string.group_invite_contact)
                    .setItems(labels) { _, index -> confirmInvite(detail, contacts[index], labels[index]) }
                    .setNegativeButton(android.R.string.cancel, null).show()
            }
        }
    }

    private fun confirmInvite(detail: GroupsUse.Detail, contact: String, label: String) {
        AlertDialog.Builder(this)
            .setTitle(getString(R.string.group_invite_confirm, label, detail.name ?: SavedMessages.shortId(group)))
            .setPositiveButton(R.string.group_invite_action) { _, _ ->
                root.findViewById<android.widget.Button>(R.id.group_invite_contact)?.isEnabled = false
                NodeController.submitChat(JSONObject().put("command", "group_add").put("group", group)
                    .put("contact", contact)) { reply ->
                    runOnUiThread {
                        if (isFinishing || isDestroyed) return@runOnUiThread
                        if (reply.optBoolean("ok")) Toast.makeText(this, R.string.group_invite_saved, Toast.LENGTH_LONG).show()
                        else toast(reply, "Could not invite this contact")
                        render()
                    }
                }
            }
            .setNegativeButton(android.R.string.cancel, null).show()
    }

    private fun decide(change: GroupsUse.KeyChange, detail: GroupsUse.Detail) {
        val dialog = AlertDialog.Builder(this)
            .setTitle(R.string.group_key_title)
            .setMessage(GroupsUse.decisionMessage(change))
            .setPositiveButton(R.string.group_key_approve) { _, _ -> send("group_key_approve", change) }
            .setNegativeButton(R.string.group_key_reject) { _, _ -> send("group_key_reject", change) }
        if (GroupsUse.canBlockNew(change)) {
            // A third action, kept apart from the decision: it never happens as a side effect of approve or reject.
            dialog.setNeutralButton(R.string.group_block_new) { _, _ -> confirmBlockNew(change) }
        } else {
            dialog.setNeutralButton(R.string.group_key_cancel, null)
        }
        dialog.show()
    }

    private fun send(operation: String, change: GroupsUse.KeyChange) {
        NodeController.submit(operation, JSONObject().put("group", change.group).put("old", change.old)
            .put("new", change.new).put("event", change.event)) { response ->
            finished(response, "Could not record the decision")
        }
    }

    private fun confirmBlockNew(change: GroupsUse.KeyChange) {
        AlertDialog.Builder(this)
            .setTitle(getString(R.string.group_block_new_title, SavedMessages.shortId(change.new)))
            .setMessage(GroupsUse.blockNewMessage(change))
            .setPositiveButton(R.string.group_block_new_action) { _, _ ->
                NodeController.submit("contact_block", JSONObject().put("contact", change.new)) { response ->
                    finished(response, "Could not block the identity")
                }
            }
            .setNegativeButton(android.R.string.cancel, null)
            .show()
    }

    private fun confirmForget(detail: GroupsUse.Detail) {
        AlertDialog.Builder(this)
            .setTitle(getString(R.string.group_forget_title, detail.name ?: SavedMessages.shortId(detail.id)))
            .setMessage(GroupsUse.forgetMessage(detail.name))
            .setPositiveButton(R.string.group_forget_action) { _, _ ->
                NodeController.submit("group_forget", JSONObject().put("group", detail.id)) { response ->
                    runOnUiThread {
                        if (isFinishing || isDestroyed) return@runOnUiThread
                        toast(response, "Could not forget the group")
                        if (response.optBoolean("ok")) finish() else render()
                    }
                }
            }
            .setNegativeButton(android.R.string.cancel, null)
            .show()
    }

    private fun finished(response: JSONObject, failure: String) {
        runOnUiThread {
            if (isFinishing || isDestroyed) return@runOnUiThread
            toast(response, failure)
            render()
        }
    }

    private fun toast(response: JSONObject, failure: String) {
        val message = if (response.optBoolean("ok")) NodeController.lastMessage else response.optString("error", failure)
        Toast.makeText(this, message, Toast.LENGTH_LONG).show()
    }

    companion object {
        const val EXTRA_GROUP = "group"
    }
}
