package org.estudely.pathweft

import android.app.Activity
import android.app.AlertDialog
import android.widget.LinearLayout
import android.widget.ScrollView
import org.json.JSONObject

/** Read the revision at the time of the tap. Background relay checks can move it. */
internal fun Activity.internetChange(command: String, body: JSONObject, done: () -> Unit) {
    internetCall("internet_status") { now ->
        internetCall(command, body.put("revision", now.getLong("revision"))) {
            if (body.optBoolean("enabled")) {
                getSharedPreferences("internet", Activity.MODE_PRIVATE).edit().putBoolean("explained", true).apply()
            }
            done()
        }
    }
}

internal fun Activity.explainInternet(enabled: Boolean = false, turnedOn: () -> Unit) {
    val dialog = AlertDialog.Builder(this).setTitle(R.string.internet_explain)
        .setMessage(R.string.internet_explanation).setNegativeButton(android.R.string.cancel, null)
    if (!enabled) dialog.setPositiveButton(R.string.internet_enable) { _, _ ->
        internetChange("internet_configure", JSONObject().put("enabled", true), turnedOn)
    }
    dialog.show()
}

internal fun Activity.activeInvites(invites: List<JSONObject>, refresh: () -> Unit) {
    val list = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
    val dialog = AlertDialog.Builder(this).setTitle(R.string.internet_invites)
        .setView(ScrollView(this).apply { addView(list) }).create()
    for (row in invites) {
        list.addView(GroupsScreen.note(this, getString(R.string.internet_expires, relative(row.getLong("expires")))))
        list.addView(GroupsScreen.button(this, getString(R.string.internet_cancel_invite)) {
            val id = row.getString("id")
            internetCall("internet_invite_revoke", JSONObject().put("id", id)) {
                InviteClipboard.revoked(this, id)
                dialog.dismiss()
                refresh()
            }
        })
    }
    dialog.show()
}
