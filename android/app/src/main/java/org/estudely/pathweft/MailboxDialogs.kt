package org.estudely.pathweft

import android.app.Activity
import android.app.AlertDialog
import android.content.ClipData
import android.content.ClipboardManager
import android.graphics.Typeface
import android.view.View
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import android.widget.Toast
import org.json.JSONObject

/**
 * Offline mailbox account management: redeem a one-time invite card (by QR scan or paste),
 * inspect active relay status, sync per-contact deposit labels, or copy/remove individual labels.
 */
class MailboxDialogs(private val activity: Activity, private val scan: () -> Unit) {
    private var current: AlertDialog? = null

    private fun request(operation: String, payload: JSONObject = JSONObject(), done: (JSONObject) -> Unit) {
        try {
            NodeController.submit(operation, payload) { response -> activity.ifOpen { done(response) } }
        } catch (_: java.util.concurrent.RejectedExecutionException) {
            Toast.makeText(activity, "Pathweft is busy. Try again in a moment.", Toast.LENGTH_SHORT).show()
        }
    }

    private fun errorText(response: JSONObject) = FeedText.clean(response.optString("error", "Operation failed"), 200)

    private fun column(): LinearLayout = LinearLayout(activity).apply {
        orientation = LinearLayout.VERTICAL
        setPadding(48, 24, 48, 24)
    }

    private fun text(
        column: LinearLayout,
        value: String,
        mono: Boolean = false,
        selectable: Boolean = true,
    ): TextView = TextView(activity).apply {
        text = value
        setPadding(0, 12, 0, 12)
        if (selectable) setTextIsSelectable(true)
        if (mono) typeface = Typeface.MONOSPACE
        column.addView(this)
    }

    private fun builder(title: String, column: LinearLayout): AlertDialog.Builder {
        current?.dismiss()
        return AlertDialog.Builder(activity).setTitle(title).setView(ScrollView(activity).apply { addView(column) })
    }

    private fun present(dialog: AlertDialog): AlertDialog {
        current = dialog
        dialog.show()
        return dialog
    }

    private fun savedNames(): Map<String, String> {
        val raw = activity.getSharedPreferences("contacts", 0).getString("names", "{}") ?: "{}"
        return try {
            val json = JSONObject(raw)
            json.keys().asSequence().associateWith { json.optString(it, "") }
        } catch (_: Exception) {
            emptyMap()
        }
    }

    fun show() {
        if (!NodeController.running) {
            val column = column()
            text(column, "Start the network first. Your mailbox connects through the running Pathweft network.")
                .id = R.id.mailbox_notice
            present(builder("Mailbox", column).setNegativeButton("Close", null).create())
            return
        }
        val view = MailboxAccount.parse(NodeController.snapshot.optJSONObject("mailbox_client"))
        val column = column()
        if (!view.configured) {
            text(column, "No offline mailbox configured yet. Scan or paste a one-time invite card from your relay owner.")
                .id = R.id.mailbox_empty
            present(builder("Mailbox", column)
                .setNegativeButton("Close", null)
                .setNeutralButton("Mailbox key") { _, _ -> showMailboxKey() }
                .setPositiveButton("Redeem invite") { _, _ -> showRedeem() }
                .create())
            return
        }
        text(column, MailboxAccount.summaryLines(view).joinToString("\n"), mono = false).id = R.id.mailbox_status
        val names = savedNames()
        val mapped = NodeController.contactMailboxLabels()
        if (view.labels.isEmpty()) {
            text(column, "No deposit labels yet. Tap Add contact or Sync labels to create per-contact labels.")
        } else {
            text(column, "Deposit labels (tap a row to copy or remove)").setTypeface(null, Typeface.BOLD)
            for (label in view.labels) {
                val contactKey = MailboxLabels.contactForLabel(label, mapped)
                val ownerLabel = if (contactKey != null) {
                    val friendly = names[contactKey]?.takeIf { it.isNotEmpty() }
                    if (friendly != null) "$friendly · ${SavedMessages.shortId(contactKey)}"
                    else "Contact ${SavedMessages.shortId(contactKey)}"
                } else {
                    "Extra label"
                }
                // Clickable rows must not be selectable; setTextIsSelectable(true) consumes the first tap for text selection.
                text(column, "$ownerLabel\n$label", mono = true, selectable = false).apply {
                    id = R.id.mailbox_label_row
                    isClickable = true
                    setOnClickListener { showLabelActions(ownerLabel, label, view.redeemed) }
                }
            }
        }
        if (view.redeemed) {
            // Leave sits in the column: the dialog's three buttons are taken.
            android.widget.Button(activity).apply {
                id = R.id.mailbox_leave
                text = "Leave this mailbox…"
                isAllCaps = false
                setOnClickListener { confirmLeave() }
                column.addView(this)
            }
        }
        val dialog = builder("Mailbox", column).setNegativeButton("Close", null)
        if (view.redeemed) {
            dialog.setNeutralButton("Add label") { _, _ -> addExtraLabel() }
            dialog.setPositiveButton("Sync labels") { _, _ -> syncLabels() }
        } else {
            dialog.setPositiveButton("Mailbox key") { _, _ -> showMailboxKey() }
        }
        present(dialog.create())
    }

    private fun showLabelActions(ownerLabel: String, label: String, canMutate: Boolean) {
        val column = column()
        text(column, ownerLabel)
        text(column, label, mono = true)
        val dialog = builder("Deposit label", column)
            .setNegativeButton("Back") { _, _ -> show() }
            .setPositiveButton("Copy label") { _, _ ->
                activity.getSystemService(ClipboardManager::class.java)
                    .setPrimaryClip(ClipData.newPlainText("Pathweft deposit label", label))
                Toast.makeText(activity, "Deposit label copied", Toast.LENGTH_SHORT).show()
                show()
            }
        if (canMutate) {
            dialog.setNeutralButton("Remove label") { _, _ -> confirmRemoveLabel(label) }
        }
        present(dialog.create())
    }

    private fun confirmRemoveLabel(label: String) {
        present(AlertDialog.Builder(activity).setTitle("Remove deposit label?")
            .setMessage("Contacts using this label will no longer be able to deposit copies for you on the relay, and waiting copies on this label will be deleted.")
            .setNegativeButton("Cancel") { _, _ -> show() }
            .setPositiveButton("Remove") { _, _ ->
                request("mailbox_remove_label", JSONObject().put("label", label)) { response ->
                    if (response.optBoolean("ok")) {
                        Toast.makeText(activity, "Deposit label removed", Toast.LENGTH_SHORT).show()
                        show()
                    } else {
                        Toast.makeText(activity, errorText(response), Toast.LENGTH_LONG).show()
                        show()
                    }
                }
            }.create())
    }

    private fun addExtraLabel() = request("mailbox_add_label") { response ->
        if (response.optBoolean("ok")) {
            Toast.makeText(activity, "Deposit label added", Toast.LENGTH_SHORT).show()
        } else {
            Toast.makeText(activity, errorText(response), Toast.LENGTH_LONG).show()
        }
        show()
    }

    private fun syncLabels() = request("mailbox_sync_labels") { response ->
        if (response.optBoolean("ok")) {
            val res = response.getJSONObject("result")
            val overCap = res.optJSONArray("over_cap")?.length() ?: 0
            val summary = buildString {
                append("Synced (${res.optInt("added")} added, ${res.optInt("removed")} removed)")
                if (overCap > 0) append("; $overCap contact(s) over relay label cap")
            }
            Toast.makeText(activity, summary, Toast.LENGTH_LONG).show()
        } else {
            Toast.makeText(activity, errorText(response), Toast.LENGTH_LONG).show()
        }
        show()
    }

    private fun showMailboxKey() = request("mailbox_identity") { response ->
        if (!response.optBoolean("ok")) {
            Toast.makeText(activity, errorText(response), Toast.LENGTH_LONG).show()
            return@request
        }
        val key = response.getJSONObject("result").getString("public_key")
        present(AlertDialog.Builder(activity).setTitle("Mailbox public key")
            .setMessage("Your separate mailbox pickup key:\n\n$key")
            .setNegativeButton("Close", null)
            .setPositiveButton("Copy key") { _, _ ->
                activity.getSystemService(ClipboardManager::class.java)
                    .setPrimaryClip(ClipData.newPlainText("Pathweft mailbox public key", key))
                Toast.makeText(activity, "Mailbox key copied", Toast.LENGTH_SHORT).show()
            }.create())
    }

    /** Leaving forgets the mailbox; the owner confirms after reading what it does (PENDING S-25). */
    private fun confirmLeave() {
        present(AlertDialog.Builder(activity).setTitle("Leave this mailbox?")
            .setMessage(MailboxChoice.LEAVE_WARNING)
            .setNegativeButton("Cancel") { _, _ -> show() }
            .setPositiveButton("Leave") { _, _ ->
                request("mailbox_leave") { response ->
                    if (response.optBoolean("ok")) {
                        Toast.makeText(activity, MailboxChoice.leftSummary(response.optJSONObject("result") ?: JSONObject()),
                            Toast.LENGTH_LONG).show()
                    } else {
                        Toast.makeText(activity, errorText(response), Toast.LENGTH_LONG).show()
                    }
                    show()
                }
            }.create())
    }

    /**
     * Shows which relay the invite names before redeeming exactly that card (PENDING S-25). Scan and
     * paste both come here; Cancel returns to the paste box with the card kept.
     */
    private fun confirmRedeem(card: String) {
        request("mailbox_invite_parse", JSONObject().put("card", card)) { parsed ->
            if (!parsed.optBoolean("ok")) {
                showRedeem(card, errorText(parsed))
                return@request
            }
            present(AlertDialog.Builder(activity).setTitle("Redeem this invite?")
                .setMessage(MailboxChoice.redeemText(parsed.optJSONObject("result") ?: JSONObject()))
                .setNegativeButton("Cancel") { _, _ -> showRedeem(card) }
                .setPositiveButton("Redeem") { _, _ ->
                    request("mailbox_redeem", JSONObject().put("card", card)) { response ->
                        if (response.optBoolean("ok")) {
                            Toast.makeText(activity, "Mailbox invite redeemed", Toast.LENGTH_SHORT).show()
                            show()
                        } else {
                            showRedeem(card, errorText(response))
                        }
                    }
                }.create())
        }
    }

    /** Paste or scan a mailbox invite card. Keeps dialog open with error text if redemption fails. */
    fun showRedeem(prefill: String = "", message: String? = null) {
        val column = column()
        text(column, "Scan the relay owner's QR code, or paste their single-use mailbox invite card.")
        val input = EditText(activity).apply {
            id = R.id.mailbox_invite_input
            hint = "pathweft:mailbox-invite/1/…"
            typeface = Typeface.MONOSPACE
            textSize = 12f
            setText(prefill)
        }
        column.addView(input)
        val problem = text(column, message.orEmpty()).apply {
            id = R.id.mailbox_error
            visibility = if (message == null) View.GONE else View.VISIBLE
            setTextColor(activity.getColor(R.color.pw_wait))
        }
        val dialog = present(builder("Redeem mailbox invite", column)
            .setNegativeButton("Cancel", null)
            .setNeutralButton("Scan") { _, _ -> scan() }
            .setPositiveButton("Redeem", null)
            .create())
        dialog.getButton(AlertDialog.BUTTON_POSITIVE).setOnClickListener {
            val card = input.text.toString().trim()
            if (card.isEmpty()) {
                problem.setText(R.string.mailbox_invite_card_required)
                problem.visibility = View.VISIBLE
                return@setOnClickListener
            }
            dialog.dismiss()
            confirmRedeem(card)
        }
    }

    fun handleScanned(card: String) {
        if (!NodeController.running) {
            showRedeem(card, "Start the network first before redeeming an invite.")
            return
        }
        confirmRedeem(card)
    }
}
