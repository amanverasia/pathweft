package org.estudely.pathweft

import android.app.Activity
import android.app.AlertDialog
import android.text.InputType
import android.view.View
import android.widget.Button
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import org.json.JSONObject

internal class ContactMailboxDropDialog(
    private val activity: Activity,
    private val entry: ContactBlocks.Entry,
) {
    private lateinit var dialog: AlertDialog
    private lateinit var status: TextView
    private lateinit var problem: TextView
    private lateinit var actions: LinearLayout
    private val buttons = mutableMapOf<ContactMailboxDrop.Action, Button>()

    fun show() {
        val column = column()
        text(column, ContactBlocks.displayName(entry))
        status = text(column, "Reading mailbox drop-off status…").apply {
            id = R.id.contact_mailbox_drop_status
            setTextIsSelectable(true)
        }
        problem = text(column, "").apply { visibility = View.GONE }
        actions = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            visibility = View.GONE
            column.addView(this)
        }
        for (action in ContactMailboxDrop.Action.entries) {
            val button = Button(activity).apply {
                text = action.title
                isAllCaps = false
                isEnabled = false
                setOnClickListener {
                    when (action) {
                        ContactMailboxDrop.Action.SET -> editTarget()
                        ContactMailboxDrop.Action.MANUAL_ONLY -> confirmManualOnly()
                        else -> change(action)
                    }
                }
            }
            actions.addView(button)
            text(actions, action.explanation)
            buttons[action] = button
        }
        dialog = builder(ContactMailboxDrop.TITLE, column)
            .setNegativeButton("Close", null)
            .show()
        load()
    }

    private fun load() {
        buttons.values.forEach { it.isEnabled = false }
        if (!NodeController.running) {
            render(ContactMailboxDrop.status(null, running = false, protectedLinks = null), showActions = false)
            return
        }
        request("mailbox_drop_status") { response, running, protectedLinks ->
            render(ContactMailboxDrop.status(response, running, protectedLinks), response.optBoolean("ok") && running)
        }
    }

    private fun render(view: ContactMailboxDrop.View, showActions: Boolean) {
        status.text = view.lines.joinToString("\n\n")
        actions.visibility = if (showActions) View.VISIBLE else View.GONE
        buttons.forEach { (action, button) -> button.isEnabled = action in view.enabledActions }
    }

    private fun change(action: ContactMailboxDrop.Action) {
        showProblem("")
        buttons.values.forEach { it.isEnabled = false }
        request(action.command) { response, _, _ ->
            if (!response.optBoolean("ok")) showProblem(errorText(response))
            load()
        }
    }

    private fun confirmManualOnly() {
        AlertDialog.Builder(activity)
            .setTitle(ContactMailboxDrop.Action.MANUAL_ONLY.title)
            .setMessage(ContactMailboxDrop.MANUAL_ONLY_WARNING)
            .setNegativeButton("Cancel", null)
            .setPositiveButton("Use manual-only") { _, _ -> change(ContactMailboxDrop.Action.MANUAL_ONLY) }
            .show()
    }

    private fun editTarget() {
        val column = column()
        text(column, "Enter the relay and deposit label your contact gave you. Leave the address blank " +
            "only if you already configured a discovery route to this relay.")
        val key = input(column, R.id.contact_mailbox_drop_relay_key, "Relay public key")
        val address = input(column, R.id.contact_mailbox_drop_address, "Relay address and port")
        val label = input(column, R.id.contact_mailbox_drop_label, "Deposit label")
        val error = text(column, "").apply { visibility = View.GONE }
        fun showError(message: String) {
            error.text = message
            error.visibility = View.VISIBLE
            error.announceForAccessibility(message)
        }

        val edit = builder(ContactMailboxDrop.Action.SET.title, column)
            .setNegativeButton("Cancel", null)
            .setPositiveButton("Save", null)
            .show()
        val save = edit.getButton(AlertDialog.BUTTON_POSITIVE)
        val cancel = edit.getButton(AlertDialog.BUTTON_NEGATIVE)
        fun setEditing(enabled: Boolean) {
            listOf(key, address, label, save, cancel).forEach { it.isEnabled = enabled }
            edit.setCancelable(enabled)
            edit.setCanceledOnTouchOutside(enabled)
        }
        save.setOnClickListener {
            when (val target = ContactMailboxDrop.manualTarget(
                key.text.toString(), address.text.toString(), label.text.toString(),
            )) {
                is ContactMailboxDrop.ManualTarget.Invalid -> showError(target.message)
                is ContactMailboxDrop.ManualTarget.Valid -> {
                    setEditing(false)
                    request(ContactMailboxDrop.Action.SET.command, target.payload) { response, _, _ ->
                        if (response.optBoolean("ok")) {
                            edit.dismiss()
                            showProblem("")
                            load()
                        } else if (edit.isShowing) {
                            showError(errorText(response))
                            setEditing(true)
                        }
                    }
                }
            }
        }
    }

    private fun request(
        command: String,
        payload: JSONObject = JSONObject(),
        complete: (JSONObject, Boolean, Boolean?) -> Unit,
    ) {
        NodeController.submit(command, payload.put("contact", entry.id)) { response ->
            val running = NodeController.running
            val protectedLinks = NodeController.snapshot.opt("protected_links") as? Boolean
            activity.runOnUiThread {
                if (!activity.isFinishing && !activity.isDestroyed && dialog.isShowing) {
                    complete(response, running, protectedLinks)
                }
            }
        }
    }

    private fun showProblem(message: String) {
        problem.text = message
        problem.visibility = if (message.isEmpty()) View.GONE else View.VISIBLE
    }

    private fun errorText(response: JSONObject) = response.optString("error", "Could not change mailbox drop-off.")

    private fun column() = LinearLayout(activity).apply {
        orientation = LinearLayout.VERTICAL
        setPadding(48, 24, 48, 24)
    }

    private fun builder(title: String, column: LinearLayout) = AlertDialog.Builder(activity)
        .setTitle(title)
        .setView(ScrollView(activity).apply { addView(column) })

    private fun text(column: LinearLayout, value: String) = TextView(activity).apply {
        text = value
        setPadding(0, 12, 0, 12)
        column.addView(this)
    }

    private fun input(column: LinearLayout, id: Int, label: String) = EditText(activity).apply {
        this.id = id
        hint = label
        inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
        isSingleLine = true
        column.addView(this)
    }
}
