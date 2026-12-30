package org.estudely.pathweft

import android.content.Context
import org.json.JSONObject

/**
 * D-142 local safety-code mark per contact (by contact Node ID): null for contacts from before this
 * version, UNCHECKED for a contact made by link until the person compares the code, CHECKED after
 * they confirm it or for people added in person with the 6 digits. Never sent; cleared on delete.
 */
internal object SafetyCodeMarks {
    enum class State { UNCHECKED, CHECKED }

    private fun prefs(context: Context) = context.getSharedPreferences("safety_code_marks", Context.MODE_PRIVATE)

    fun state(context: Context, contact: String): State? = when (prefs(context).getString("mark:$contact", null)) {
        "checked" -> State.CHECKED
        "unchecked" -> State.UNCHECKED
        else -> null
    }

    /** Contact of a successful pair_decide or internet_request_decide reply; empty for any other reply. */
    fun approvedContact(reply: JSONObject, fallback: String = ""): String {
        if (!reply.optBoolean("ok")) return ""
        val contact = reply.optJSONObject("result")?.optString("contact").orEmpty()
        return contact.ifEmpty { fallback }
    }

    fun markUncheckedIfAbsent(context: Context, contact: String) {
        if (contact.isEmpty() || state(context, contact) != null) return
        prefs(context).edit().putString("mark:$contact", "unchecked").apply()
    }

    fun markChecked(context: Context, contact: String) {
        if (contact.isEmpty()) return
        prefs(context).edit().putString("mark:$contact", "checked").apply()
    }

    fun chatDismissed(context: Context, contact: String): Boolean =
        prefs(context).getBoolean("dismissed:$contact", false)

    fun dismissChat(context: Context, contact: String) {
        if (contact.isEmpty()) return
        prefs(context).edit().putBoolean("dismissed:$contact", true).apply()
    }

    fun remove(context: Context, contact: String) {
        if (contact.isEmpty()) return
        prefs(context).edit().remove("mark:$contact").remove("dismissed:$contact").apply()
    }

    /** The one-line chat reminder: direct chat, link-made mark still unchecked, not closed for good. */
    fun chatLineVisible(state: State?, dismissed: Boolean, group: Boolean): Boolean =
        !group && state == State.UNCHECKED && !dismissed

    /** A contact made in person with the 6 digits counts as checked; a repair finish did not check them; a link finish is unchecked. */
    fun stateForPairingKind(kind: String): State? = when (kind) {
        "local" -> State.CHECKED
        "local_finished" -> null
        "internet_finished" -> State.UNCHECKED
        else -> null
    }
}
