package org.estudely.pathweft

import android.app.Activity
import android.app.AlertDialog
import android.content.Intent
import android.text.InputFilter
import android.text.InputType
import android.view.inputmethod.EditorInfo
import android.view.View
import android.widget.EditText
import android.widget.LinearLayout
import org.json.JSONObject

internal fun queuePendingInternetRevoke(activity: Activity, key: String) {
    val prefs = activity.getSharedPreferences("internet", Activity.MODE_PRIVATE)
    if (prefs.getString("pending:$key", null) == "block") return
    prefs.edit().putString("pending:$key", "revoke").commit()
}

internal fun clearPendingInternetRevoke(activity: Activity, key: String) {
    val prefs = activity.getSharedPreferences("internet", Activity.MODE_PRIVATE)
    if (prefs.getString("pending:$key", null) != "revoke") return
    prefs.edit().remove("pending:$key").apply()
}

/** The own card's name and legacy QR code, still used by older-version pairing. */
class ContactDialogs(private val activity: Activity) {
    private fun request(operation: String, payload: JSONObject, action: (JSONObject) -> Unit) {
        NodeController.submit(operation, payload) { response ->
            activity.ifOpen {
                if (response.optBoolean("ok")) action(response.getJSONObject("result"))
                else android.widget.Toast.makeText(activity, response.optString("error", "Operation failed"),
                    android.widget.Toast.LENGTH_LONG).show()
            }
        }
    }

    private fun nameInput(value: String) = EditText(activity).apply {
        id = R.id.contact_name
        setHint(R.string.contact_name_hint)
        isSingleLine = true
        filters = arrayOf(InputFilter.LengthFilter(Contacts.MAX_NAME))
        protectInput()
        setText(value)
    }

    /** Ask for the name to put on the own card; [done] runs after it is saved and sent to the node. */
    fun askOwnName(done: () -> Unit, cancelled: () -> Unit = {}) {
        val input = nameInput(ContactNames.own(activity).orEmpty())
        var answered = false
        val dialog = AlertDialog.Builder(activity).setTitle(R.string.own_name_title).setMessage(R.string.own_name_note)
            .setView(LinearLayout(activity).apply { orientation = LinearLayout.VERTICAL; setPadding(48, 24, 48, 24); addView(input) })
            .setNegativeButton(android.R.string.cancel, null)
            .setPositiveButton(R.string.own_name_show, null).show()
        dialog.setOnDismissListener { if (!answered) { answered = true; cancelled() } }
        dialog.getButton(AlertDialog.BUTTON_POSITIVE).setOnClickListener {
            val name = Contacts.cardName(input.text.toString())
            if (Contacts.cardNameAllowed(name)) {
                answered = true
                ContactNames.saveOwn(activity, name)
                dialog.dismiss()
                NodeController.pairSetOwnName(name, done)
            } else input.error = activity.getString(R.string.own_name_problem)
        }
    }

    /** The own legacy card's QR rows, asking for the name on the card first when there is none. */
    fun requestMyCard(done: () -> Unit, card: (JSONObject) -> Unit) {
        val name = ContactNames.own(activity)
        if (name == null) askOwnName(done) else request("contact_card",
            JSONObject().apply { if (name.isNotEmpty()) put("name", name) }, card)
    }
}

internal fun EditText.protectInput(multiLine: Boolean = false) {
    isSaveEnabled = false
    importantForAutofill = View.IMPORTANT_FOR_AUTOFILL_NO
    // A pasted card or invite is long: keep it readable on several lines before Check.
    inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS or
        (if (multiLine) InputType.TYPE_TEXT_FLAG_MULTI_LINE else 0)
    imeOptions = imeOptions or EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING
}
