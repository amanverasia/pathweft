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

/** The own card name and confirmation dialogs for Add a person. */
class ContactDialogs(private val activity: Activity) {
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
}

internal fun EditText.protectInput(multiLine: Boolean = false) {
    isSaveEnabled = false
    importantForAutofill = View.IMPORTANT_FOR_AUTOFILL_NO
    // A pasted card or invite is long: keep it readable on several lines before Check.
    inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS or
        (if (multiLine) InputType.TYPE_TEXT_FLAG_MULTI_LINE else 0)
    imeOptions = imeOptions or EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING
}
