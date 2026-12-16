package org.estudely.pathweft

import android.app.Activity
import android.app.AlertDialog
import android.os.Bundle
import android.widget.Button
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import android.widget.Toast
import org.json.JSONArray
import org.json.JSONObject

/** Owner-only review of requests originating from installed Android apps. */
class AppApprovalsActivity : Activity() {
    private lateinit var list: LinearLayout

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        NodeController.initialize(this)
        list = LinearLayout(this).apply {
            // Approval rows sit directly in this list and inbox rows in app_inbox_space, so tests can tell
            // apart two rows that both start with the same package name.
            id = R.id.app_access_list
            orientation = LinearLayout.VERTICAL
            val padding = (16 * resources.displayMetrics.density).toInt()
            setPadding(padding, padding, padding, padding)
        }
        setScreen(ScrollView(this).apply { addView(list) })
    }

    override fun onResume() {
        super.onResume()
        render()
    }

    private fun render() {
        list.removeAllViews()
        list.addView(TextView(this).apply {
            setText(R.string.app_access_title)
            textSize = 24f
        })
        var approvedNames = emptySet<String>()
        try {
            val grants = AppAccessRegistry.sortForDisplay(AppAccess.list(this))
            approvedNames = grants.filter { it.contacts != null }.map { it.caller.packageName }.toSet()
            if (grants.isEmpty()) list.addView(TextView(this).apply { setText(R.string.app_access_empty) })
            for (grant in grants) {
                list.addView(Button(this).apply {
                    isAllCaps = false
                    val approved = grant.contacts
                    val status = if (approved == null) {
                        getString(R.string.app_access_pending)
                    } else {
                        resources.getQuantityString(R.plurals.app_access_approved_contacts, approved.size, approved.size)
                    }
                    text = getString(R.string.app_access_row, grant.caller.packageName,
                        AppGroups.rowStatus(status, grant.groups))
                    setOnClickListener { review(grant) }
                })
            }
        } catch (error: Exception) {
            list.addView(TextView(this).apply { text = error.message })
        }
        renderInboxSpace(approvedNames)
    }

    /** E-15: each app name's share of the inbox, read from the running node; names nobody approved included. */
    private fun renderInboxSpace(approvedNames: Set<String>) {
        list.addView(TextView(this).apply {
            setText(R.string.app_inbox_title)
            textSize = 20f
            setPadding(0, (24 * resources.displayMetrics.density).toInt(), 0, 0)
        })
        list.addView(TextView(this).apply { setText(R.string.app_inbox_intro) })
        val space = LinearLayout(this).apply {
            id = R.id.app_inbox_space
            orientation = LinearLayout.VERTICAL
        }
        list.addView(space)
        NodeController.submit("inbox") { response ->
            runOnUiThread {
                if (isFinishing || isDestroyed) return@runOnUiThread
                space.removeAllViews()
                if (!response.optBoolean("ok")) {
                    space.addView(TextView(this).apply { setText(R.string.app_inbox_stopped) })
                    return@runOnUiThread
                }
                val listing = response.getJSONObject("result")
                val limits = AppInboxUse.limits(listing)
                space.addView(TextView(this).apply { text = AppInboxUse.summary(limits) })
                val shares = AppInboxUse.shares(listing)
                if (shares.isEmpty()) space.addView(TextView(this).apply { setText(R.string.app_inbox_none) })
                for (share in shares) {
                    space.addView(Button(this).apply {
                        isAllCaps = false
                        text = AppInboxUse.describe(share, limits, share.channel in approvedNames)
                        isEnabled = share.messages > 0
                        setOnClickListener { confirmClear(share) }
                    })
                }
            }
        }
    }

    private fun confirmClear(share: AppInboxUse.Share) {
        AlertDialog.Builder(this)
            .setTitle(getString(R.string.app_inbox_clear_title, share.channel))
            .setMessage(getString(R.string.app_inbox_clear_message, share.messages))
            .setPositiveButton(R.string.app_inbox_clear) { _, _ ->
                NodeController.submit("inbox_forget_app", JSONObject().put("channel", share.channel)) { response ->
                    runOnUiThread {
                        Toast.makeText(this, NodeController.lastMessage, Toast.LENGTH_LONG).show()
                        if (response.optBoolean("ok")) render()
                    }
                }
            }
            .setNegativeButton(android.R.string.cancel, null)
            .show()
    }

    private fun review(grant: AppGrant) {
        val editing = grant.contacts != null
        val dialog = AlertDialog.Builder(this)
            .setTitle(grant.caller.packageName)
            .setMessage(if (editing) R.string.app_access_manage_message else R.string.app_access_review_message)
            .setPositiveButton(if (editing) R.string.app_access_edit else R.string.app_access_choose) { _, _ ->
                chooseContacts(grant)
            }
            .setNeutralButton(if (editing) R.string.app_access_revoke else R.string.app_access_deny) { _, _ ->
                // D-16: revoking an approved app also cancels its waiting outbox entries. Denying a pending
                // request has none to cancel.
                if (change { AppAccess.revoke(this, grant.caller) } && editing) {
                    NodeController.noteAppRevoked(grant.caller.packageName)
                }
            }
            .setNegativeButton(android.R.string.cancel, null)
        // D-39: only an approved app has the Groups switch. It is off until the owner turns it on, and it changes at once.
        if (editing) dialog.setView(groupsSwitch(grant))
        dialog.show()
    }

    private fun groupsSwitch(grant: AppGrant): LinearLayout {
        val density = resources.displayMetrics.density
        return LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding((24 * density).toInt(), (8 * density).toInt(), (24 * density).toInt(), 0)
            addView(android.widget.Switch(this@AppApprovalsActivity).apply {
                id = R.id.app_groups_switch
                setText(R.string.app_groups_switch)
                isChecked = grant.groups
                setOnCheckedChangeListener { _, enabled ->
                    try {
                        AppAccess.setGroups(this@AppApprovalsActivity, grant.caller, enabled)
                        render()
                    } catch (error: Exception) {
                        Toast.makeText(this@AppApprovalsActivity, error.message, Toast.LENGTH_LONG).show()
                    }
                }
            })
            addView(TextView(this@AppApprovalsActivity).apply { setText(R.string.app_groups_intro) })
        }
    }

    private fun chooseContacts(grant: AppGrant) {
        val keys = JSONObject(NodeController.settings()).optJSONArray("contacts") ?: JSONArray()
        // Node IDs come from the Rust side (they are derived from both keys of the identity); never computed here.
        NodeController.submit("contact_ids", JSONObject().put("keys", keys)) { response ->
            ifOpen {
                if (!response.optBoolean("ok")) {
                    Toast.makeText(this, response.optString("error", "Contacts could not be read"), Toast.LENGTH_LONG).show()
                    return@ifOpen
                }
                val found = response.getJSONObject("result").getJSONArray("contacts")
                val split = ContactChoices.split(List(found.length()) {
                    val item = found.getJSONObject(it)
                    ContactChoices.Entry(item.getString("key"), item.optString("id").ifEmpty { null },
                        item.optString("error").ifEmpty { null })
                })
                // A saved contact the Rust side refuses (for example an old 64-character key) shows its message.
                split.problem?.let { Toast.makeText(this, it, Toast.LENGTH_LONG).show() }
                if (split.usable.isEmpty() && split.problem != null) return@ifOpen
                showContactChoices(grant, split.usable)
            }
        }
    }

    private fun showContactChoices(grant: AppGrant, contacts: List<ContactChoices.Entry>) {
        val names = JSONObject(getSharedPreferences("contacts", MODE_PRIVATE).getString("names", "{}")!!)
        val ids = contacts.map { it.id!! }
        val labels = Array(contacts.size) { index ->
            val fingerprint = ids[index].take(12)
            val name = names.optString(contacts[index].key)
            if (name.isEmpty()) getString(R.string.app_access_contact, fingerprint)
            else getString(R.string.app_access_named_contact, name, fingerprint)
        }
        val checked = BooleanArray(ids.size) { index -> grant.contacts?.contains(ids[index]) == true }
        fun selectionTitle() = getString(R.string.app_access_selected, checked.count { it }, AppAccess.MAX_CONTACTS)
        val dialog = AlertDialog.Builder(this)
            .setTitle(selectionTitle())
            .setMultiChoiceItems(labels, checked) { picker, index, selected ->
                val choices = picker as AlertDialog
                checked[index] = selected
                if (selected && checked.count { it } > AppAccess.MAX_CONTACTS) {
                    checked[index] = false
                    choices.listView.setItemChecked(index, false)
                    Toast.makeText(this, getString(R.string.app_access_limit, AppAccess.MAX_CONTACTS), Toast.LENGTH_SHORT).show()
                }
                choices.setTitle(selectionTitle())
            }
            .setPositiveButton(if (grant.contacts == null) R.string.app_access_approve else R.string.app_access_save, null)
            .setNegativeButton(android.R.string.cancel, null)
            .create()
        dialog.show()
        dialog.getButton(AlertDialog.BUTTON_POSITIVE).setOnClickListener {
            val chosen = ids.filterIndexed { index, _ -> checked[index] }
            if (change { AppAccess.approve(this, grant.caller, chosen) }) dialog.dismiss()
        }
    }

    private fun change(operation: () -> Unit): Boolean = try {
        operation()
        render()
        true
    } catch (error: Exception) {
        Toast.makeText(this, error.message, Toast.LENGTH_LONG).show()
        false
    }
}
