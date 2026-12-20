package org.estudely.pathweft

import android.app.AlertDialog
import android.app.NotificationManager
import android.os.Bundle
import org.json.JSONObject

internal class InternetRequestsActivity : InternetPage() {
    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        if (intent.getBooleanExtra("changes", false)) {
            title(R.string.internet_change)
            internetCall("internet_relay_changes") { changes ->
                val rows = changes.rows("changes")
                if (rows.isEmpty()) finish() else {
                    val names = ContactNames.read(this)
                    for (row in rows) {
                        val name = ChatModel.name(row.getString("contact"), names[row.getString("public_key")])
                        column.addView(GroupsScreen.button(this, name) { change(row, name) })
                        if (rows.size == 1) change(row, name)
                    }
                }
            }
        } else {
            getSystemService(NotificationManager::class.java).cancel(5)
            requests()
        }
    }

    private fun requests() {
        internetCall("internet_requests") {
            column.removeAllViews()
            title(R.string.internet_incoming)
            val rows = it.rows("requests")
            if (rows.isEmpty()) note(getString(R.string.internet_empty))
            for (row in rows) {
                val title = getString(R.string.internet_someone)
                val line = getString(R.string.internet_short, row.getString("code").take(10), relative(row.getLong("expires")))
                column.addView(GroupsScreen.button(this, listOf(title, line).joinToString("\n")) {
                    internetCall("internet_status") { data -> showApproval(row, InternetModel(data), null) { requests() } }
                }.apply { contentDescription = listOf(title, line).joinToString(", ") })
            }
        }
    }

    private fun change(row: JSONObject, name: String) {
        fun decide(approve: Boolean) {
            internetCall("internet_relay_change_decide",
                JSONObject().put("public_key", row.getString("public_key")).put("approve", approve)) { finish() }
        }
        val message = listOfNotNull(getString(R.string.internet_change_help, name, row.hosts()),
            getString(R.string.internet_new).takeIf { row.getJSONArray("new_relays").length() > 0 })
        AlertDialog.Builder(this).setTitle(R.string.internet_change).setMessage(message.joinToString("\n\n"))
            .setPositiveButton(R.string.internet_agree) { _, _ -> decide(true) }
            .setNegativeButton(R.string.internet_refuse) { _, _ -> decide(false) }.show()
    }
}
