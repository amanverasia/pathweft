package org.estudely.pathweft

import android.content.Context
import android.content.SharedPreferences
import org.json.JSONObject

/**
 * E-132 clean break on the app side: one marker with the same meaning as the node's
 * `<control>.format`. Checked before anything is read; when the marker is missing or not
 * [FORMAT], every saved preference that points to a contact, chat, group or message starts
 * fresh. Settings that point to no person, the terms, the own name and the identity stay.
 * The marker is written last, so a stop in the middle simply repeats the reset next start.
 */
internal object SavedState {
    const val FORMAT = 1
    private const val MARKER_PREFS = "saved_state"
    private const val MARKER_KEY = "format"
    private const val NOTICE_KEY = "fresh_notice"

    /** The preferences that hold only chats, groups, contacts or messages: cleared whole. */
    private val CLEARED = listOf(
        "chat_read",
        "chat_mutes",
        "photo_arrivals",
        "safety_code_marks",
        "reply_drafts",
        "group_actions",
        "secure_sessions",
        "app_access",
        "app_removals",
    )

    fun prepare(context: Context): Boolean = prepare(provider(context))

    /** Returns true when this call reset the app's state (the caller may cancel stale notices). */
    fun prepare(prefs: (String) -> SharedPreferences): Boolean {
        val marker = prefs(MARKER_PREFS)
        if (marker.getInt(MARKER_KEY, 0) == FORMAT) return false
        // A new install has no old state: it resets the marker but must not tell the person their old chats are gone.
        val hadState = hasOldState(prefs)
        for (name in CLEARED) prefs(name).edit().clear().commit()
        // Contact names point to people; the owner's own name stays.
        prefs("contacts").edit().remove("names").commit()
        clearInternet(prefs("internet"))
        clearNearby(prefs("nearby"))
        clearNodeSettings(prefs("node"))
        marker.edit().putInt(MARKER_KEY, FORMAT).putBoolean(NOTICE_KEY, hadState).commit()
        return true
    }

    private fun hasOldState(prefs: (String) -> SharedPreferences): Boolean {
        if (prefs("terms").getInt("agreed", 0) > 0) return true
        if (CLEARED.any { prefs(it).all.isNotEmpty() }) return true
        if (prefs("contacts").all.isNotEmpty()) return true
        if (prefs("internet").all.isNotEmpty() || prefs("nearby").all.isNotEmpty()) return true
        return prefs("node").getString("settings", null) != null
    }

    /** True after an update cleared old chats and contacts, until the person dismisses the line or adds someone. */
    fun noticePending(prefs: (String) -> SharedPreferences): Boolean =
        prefs(MARKER_PREFS).getBoolean(NOTICE_KEY, false)

    fun noticePending(context: Context): Boolean = noticePending(provider(context))

    fun clearNotice(prefs: (String) -> SharedPreferences) {
        val marker = prefs(MARKER_PREFS)
        if (marker.getBoolean(NOTICE_KEY, false)) marker.edit().remove(NOTICE_KEY).commit()
    }

    fun clearNotice(context: Context) = clearNotice(provider(context))

    private fun provider(context: Context): (String) -> SharedPreferences =
        { name -> context.getSharedPreferences(name, Context.MODE_PRIVATE) }

    private fun clearInternet(prefs: SharedPreferences) {
        val edit = prefs.edit()
        edit.remove("notified_requests")
        for (key in prefs.all.keys) {
            if (key.startsWith("invite_name:")) edit.remove(key)
        }
        edit.commit()
    }

    private fun clearNearby(prefs: SharedPreferences) {
        prefs.edit()
            .remove("met_in_nearby")
            .remove("pending_block_author")
            .remove("pending_block_name")
            .remove("pending_block_signs")
            .remove("pending_block_at")
            .remove("ask_yes_sent")
            .remove("ask_seen_agreed")
            .remove("ask_cards")
            .commit()
    }

    private fun clearNodeSettings(prefs: SharedPreferences) {
        val saved = prefs.getString("settings", null) ?: return
        val settings = try { JSONObject(saved) } catch (_: Exception) { return }
        var changed = false
        for (key in listOf("contacts", "routes", "links", "mailbox_client")) {
            if (settings.has(key)) {
                settings.remove(key)
                changed = true
            }
        }
        if (changed) prefs.edit().putString("settings", settings.toString()).commit()
    }
}
