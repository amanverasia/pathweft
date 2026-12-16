package org.estudely.pathweft

import android.app.Activity
import android.app.AlertDialog
import android.graphics.Typeface
import android.widget.Button
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.Switch
import android.widget.TextView
import android.widget.Toast
import org.json.JSONArray
import org.json.JSONObject

/**
 * The Secure sessions screen (forward secrecy, slice 4b): per-contact strict mode, the approve/reject prompt for
 * a waiting restart request, `peer_silent`, unconfirmed restarts and the restart history. Everything shown is
 * read back from the node's `sessions` rows after each change; a switch never shows a value the node did not
 * report. With forward secrecy off it only says so.
 */
class SecureSessionDialogs(private val activity: Activity) {
    private var dialog: AlertDialog? = null

    fun show() {
        if (!NodeController.running) {
            // Stored notices can still be read and cleared while the network is stopped.
            if (NodeController.restartState.notices.isNotEmpty()) render(SessionsView.DISABLED)
            else Toast.makeText(activity, "Start the network first", Toast.LENGTH_SHORT).show()
            return
        }
        NodeController.submit("sessions") { response ->
            activity.ifOpen {
                if (response.optBoolean("ok")) render(SecureSessions.parse(response.optJSONObject("result")))
                else Toast.makeText(activity, response.optString("error", "Operation failed"), Toast.LENGTH_LONG).show()
            }
        }
    }

    /** Draws [view] and the stored notices. Public for the UI test, which feeds rows shaped like the node's. */
    fun render(view: SessionsView, notices: List<Notice> = NodeController.restartState.notices) {
        val column = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(32, 16, 32, 16)
        }
        fun text(value: String, bold: Boolean = false) = TextView(activity).apply {
            text = value
            setPadding(0, 12, 0, 8)
            setTextIsSelectable(true)
            if (bold) setTypeface(null, Typeface.BOLD)
            column.addView(this)
        }
        if (notices.isNotEmpty()) {
            text("Notices", bold = true)
            notices.asReversed().forEach { text(it.text) }
            column.addView(Button(activity).apply {
                id = R.id.restart_notices_clear
                text = "Clear notices"
                setOnClickListener {
                    NodeController.submit("dismiss_restart_notices") { activity.ifOpen { render(NodeController.sessions) } }
                }
            })
        }
        if (!view.enabled) text(if (NodeController.running) RestartWording.DISABLED else RestartWording.STOPPED)
            .id = R.id.secure_sessions_disabled
        else if (view.rows.isEmpty()) text("No contacts yet.")
        for (row in view.rows) {
            text(SecureSessions.rowLines(row).joinToString("\n")).apply { tag = "row:${row.id}" }
            column.addView(Switch(activity).apply {
                text = "Ask me before a new session starts (strict)"
                isChecked = row.strict
                tag = "strict:${row.id}"
                // A click (not a checked-change listener) so that putting the node's value back is not a new request.
                setOnClickListener {
                    val wanted = isChecked
                    // Show the node's value until the node confirms the change.
                    isChecked = row.strict
                    if (!wanted && row.waitingForAnswer) confirm("Turn strict mode off?",
                        RestartWording.STRICT_OFF_WITH_REQUEST, "Turn off") { setStrict(row.id, false) }
                    else setStrict(row.id, wanted)
                }
            })
            if (row.waitingForAnswer) column.addView(Button(activity).apply {
                id = R.id.restart_request_review
                text = "Answer restart request"
                tag = "answer:${row.id}"
                setOnClickListener { showRequest(row) }
            })
            if (row.restarts.isNotEmpty()) {
                text("History", bold = true)
                row.restarts.asReversed().forEach { text(SecureSessions.markText(it)) }
            }
        }
        dialog?.dismiss()
        dialog = AlertDialog.Builder(activity).setTitle("Secure sessions")
            .setView(ScrollView(activity).apply { addView(column) })
            .setNegativeButton("Close", null).show()
    }

    private fun setStrict(contact: String, strict: Boolean) =
        act("set_strict_restart", JSONObject().put("contact", contact).put("strict", strict))

    /** Runs one restart operation, then redraws from the rows the node reports afterwards. */
    private fun act(operation: String, payload: JSONObject) {
        NodeController.submit(operation, payload) { response ->
            activity.ifOpen {
                if (response.optBoolean("ok")) Toast.makeText(activity, NodeController.lastMessage, Toast.LENGTH_LONG).show()
                else Toast.makeText(activity, response.optString("error", "Operation failed"), Toast.LENGTH_LONG).show()
                render(NodeController.sessions)
            }
        }
    }

    /** The approve/reject prompt. Never opens by itself (owner decision, 21 Nov 2026); neither button is a default. */
    fun showRequest(row: SessionRow) {
        val contact = SavedMessages.shortId(row.id)
        // Approve and Reject name this request, so one that replaces it while the prompt is open is refused, not
        // answered unseen (security review N-3). The node then shows the new request.
        val answer = JSONObject().put("contact", row.id).put("received_ms", row.request?.receivedMs ?: 0L)
        val column = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(48, 16, 48, 16)
        }
        fun text(value: String, mono: Boolean = false) = TextView(activity).apply {
            text = value
            setPadding(0, 12, 0, 8)
            setTextIsSelectable(true)
            if (mono) typeface = Typeface.MONOSPACE
            column.addView(this)
        }
        text(RestartWording.approveMessage(contact)).id = R.id.restart_request_message
        row.request?.takeIf { it.firstFlight == "fallback" }?.let { text(RestartWording.FALLBACK_NOTE) }
        val code = text("Verification code: looking it up…", mono = true).apply { id = R.id.restart_request_code }
        lookUpCode(row.id) { code.text = it }
        AlertDialog.Builder(activity).setTitle(RestartWording.APPROVE_TITLE)
            .setView(ScrollView(activity).apply { addView(column) })
            .setNeutralButton("Later", null)
            .setNegativeButton("Reject…") { _, _ ->
                confirm(RestartWording.REJECT_TITLE, RestartWording.REJECT_MESSAGE, "Reject") {
                    act("reject_restart", answer)
                }
            }
            .setPositiveButton("Approve") { _, _ -> act("approve_restart", answer) }
            .show()
    }

    /** The contact's verification code, found through its pinned key (the rows carry only node ids). */
    private fun lookUpCode(contact: String, show: (String) -> Unit) {
        val keys = JSONObject(NodeController.settings()).optJSONArray("contacts") ?: JSONArray()
        NodeController.submit("contact_ids", JSONObject().put("keys", keys)) { response ->
            val list = response.optJSONObject("result")?.optJSONArray("contacts")
            val key = (0 until (list?.length() ?: 0)).mapNotNull { list?.optJSONObject(it) }
                .firstOrNull { it.optString("id") == contact }?.optString("key")
            if (key == null) {
                activity.ifOpen { show("Verification code: not found (the contact is not pinned in settings).") }
                return@submit
            }
            NodeController.submit("verification_code", JSONObject().put("peer", key)) { code ->
                activity.ifOpen {
                    show(if (code.optBoolean("ok")) "Verification code\n${code.getJSONObject("result").optString("code")}"
                        else "Verification code: ${code.optString("error", "unavailable")}")
                }
            }
        }
    }

    private fun confirm(title: String, message: String, action: String, onConfirm: () -> Unit) {
        AlertDialog.Builder(activity).setTitle(title).setMessage(message)
            .setNegativeButton("Cancel", null)
            .setPositiveButton(action) { _, _ -> onConfirm() }.show()
    }
}
