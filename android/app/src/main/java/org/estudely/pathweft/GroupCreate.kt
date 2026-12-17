package org.estudely.pathweft

import android.app.Activity
import android.app.AlertDialog
import android.text.InputType
import android.widget.EditText
import org.json.JSONObject

/** "New group", from the Chats place and from the Groups page: a name, then the group of the built-in chat. */
internal object GroupCreate {
    /** Asks for the name and creates the group; [created] gets its ID on the main thread. */
    fun ask(activity: Activity, created: (String) -> Unit) {
        val name = EditText(activity).apply {
            id = R.id.group_name
            setHint(R.string.group_name_hint)
            isSingleLine = true
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_CAP_SENTENCES
        }
        val dialog = AlertDialog.Builder(activity)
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
            try {
                NodeController.submitChat(JSONObject().put("command", "group_create").put("name", value)) { reply ->
                    activity.ifOpen {
                        create.isEnabled = true
                        if (!reply.optBoolean("ok")) {
                            name.error = reply.optString("error", "Could not create the group")
                        } else if (dialog.isShowing) {
                            dialog.dismiss()
                            created(reply.getJSONObject("result").getString("group"))
                        }
                    }
                }
            } catch (_: java.util.concurrent.RejectedExecutionException) {
                create.isEnabled = true
                name.error = "Pathweft is busy. Try again."
            }
        }
    }
}
