package org.estudely.pathweft

import android.app.Activity
import android.app.AlertDialog
import android.widget.Toast
import org.json.JSONObject
import java.util.concurrent.RejectedExecutionException

/**
 * The questions of the group actions (D-62, E-66) and what follows a yes: every action asks first, in the words of
 * [GroupActionsModel], and nothing happens on Cancel or Back. [done] runs on the main thread after the node answered,
 * whatever it answered, so that the screen reads everything again.
 */
internal class GroupActionsDialogs(private val activity: Activity) {
    private val texts = GroupActionsResourceTexts(activity.resources)

    /**
     * The menu of one member: their [name] as the page shows it ("Anna · 1a2b…", so that nobody can pass as somebody
     * else), and what the person can do about them, said with their [short] name. [told]: whether they learn of a removal.
     */
    fun member(group: String, groupName: String, member: String, name: String, short: String, keptName: String?,
               told: GroupActionsTold, actions: List<GroupMemberAction>, done: () -> Unit) {
        if (actions.isEmpty()) return
        AlertDialog.Builder(activity).setTitle(name)
            .setItems(actions.map { GroupActionsModel.label(it, short, texts) }.toTypedArray()) { _, index ->
                val action = actions[index]
                ask(GroupActionsModel.ask(action, short, groupName, told, texts)) { run(action, group, member, short, keptName, done) }
            }
            .setNegativeButton(android.R.string.cancel, null)
            .show()
    }

    private fun run(action: GroupMemberAction, group: String, member: String, name: String, keptName: String?, done: () -> Unit) {
        val (operation, payload) = when (action) {
            GroupMemberAction.PROMOTE -> "group_promote" to JSONObject().put("group", group).put("member", member)
            GroupMemberAction.REMOVE -> "group_remove" to JSONObject().put("group", group).put("member", member)
            GroupMemberAction.BLOCK -> "contact_block" to JSONObject().put("contact", member)
            GroupMemberAction.UNBLOCK -> "contact_unblock" to JSONObject().put("contact", member)
        }
        // Blocked people can then name somebody who is no contact by the name they had in the group. Kept before the block
        // is sent, so also when the page closes before the answer (E-66 review L5), and taken back if the block fails.
        val keeps = action == GroupMemberAction.BLOCK && keptName != null
        if (keeps) runCatching { GroupActionsNames.remember(activity, member, keptName) }
        submit(operation, payload, done, failed = { if (keeps) runCatching { GroupActionsNames.remember(activity, member, null) } }) {
            GroupActionsModel.done(action, name, texts)
        }
    }

    /**
     * Leaving [group]: the question, or why it is not possible yet. [app] names another app that keeps the group, null
     * for the built-in chat.
     */
    fun leave(state: GroupLeave, group: String, groupName: String, app: String?, done: () -> Unit) {
        val ask = GroupActionsModel.askLeave(state, groupName, app, texts) ?: return
        if (state == GroupLeave.ONLY_ADMIN) {
            AlertDialog.Builder(activity).setTitle(ask.title).setMessage(ask.message)
                .setPositiveButton(android.R.string.ok, null).show()
            return
        }
        ask(ask) {
            submit("group_leave", JSONObject().put("group", group), done) { texts.text(GroupActionsMsg.LEFT, groupName) }
        }
    }

    /** Deleting a contact, from their page (D-62 item 4); [deleted] runs after the node deleted it, to close the page. */
    fun deleteContact(id: String, name: String, deleted: () -> Unit) {
        ask(GroupActionsModel.askDeleteContact(name, texts)) {
            val shown = { reply: JSONObject ->
                activity.ifOpen {
                    val ok = reply.optBoolean("ok")
                    Toast.makeText(activity, if (ok) texts.text(GroupActionsMsg.DELETE_CONTACT_DONE, name)
                        else plainPairError(activity.resources, reply.optString("error", texts.text(GroupActionsMsg.BUSY))), Toast.LENGTH_LONG).show()
                    if (ok) deleted()
                }
            }
            try { NodeController.deleteContact(id) { shown(it) } }
            catch (_: RejectedExecutionException) { shown(JSONObject().put("ok", false).put("error", texts.text(GroupActionsMsg.BUSY))) }
        }
    }

    private fun ask(ask: GroupActionsAsk, yes: () -> Unit) {
        AlertDialog.Builder(activity).setTitle(ask.title).setMessage(ask.message)
            .setPositiveButton(ask.confirm) { _, _ -> yes() }
            .setNegativeButton(android.R.string.cancel, null)
            .show()
    }

    /** [failed] runs when the node refused, also after the page closed; the rest only while the page is open. */
    private fun submit(operation: String, payload: JSONObject, done: () -> Unit, failed: () -> Unit = {}, said: (JSONObject) -> String) {
        val answer = { reply: JSONObject ->
            if (!reply.optBoolean("ok")) failed()
            activity.ifOpen {
                val message = if (reply.optBoolean("ok")) said(reply) else plainPairError(activity.resources, reply.optString("error", texts.text(GroupActionsMsg.BUSY)))
                Toast.makeText(activity, message, Toast.LENGTH_LONG).show()
                done()
            }
        }
        try { NodeController.submit(operation, payload) { answer(it) } }
        catch (_: RejectedExecutionException) { answer(JSONObject().put("ok", false).put("error", texts.text(GroupActionsMsg.BUSY))) }
    }
}
