package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject
import java.util.concurrent.RejectedExecutionException

internal class InternetSave {
    private val saving = mutableSetOf<String>()

    fun clear() = synchronized(saving) { saving.clear() }

    fun enqueue(key: String, submit: (done: (JSONObject) -> Unit) -> Unit) {
        if (!synchronized(saving) { saving.add(key) }) return
        // A refused save (for example a full contact list) stays in the set until the next start or settings
        // change clears it (review D-78 L2), so it is not retried on every status update.
        try {
            submit { if (it.optBoolean("ok")) synchronized(saving) { saving.remove(key) } }
        } catch (_: RejectedExecutionException) {
            synchronized(saving) { saving.remove(key) }
        }
    }

    /**
     * The worker's half of [enqueue], run after any delete or block queued before it. Skipped (ok, so the key leaves
     * the set) when the connection is no longer active or the network is stopped; refused (kept in the set) when the
     * contact is blocked, the block list cannot be read, or the settings could not be written, so a block whose
     * internet revoke failed is never undone (review D-78 M1, L3).
     */
    fun save(
        key: String,
        running: Boolean,
        read: (String) -> JSONObject,
        addContact: (String) -> JSONObject,
        settings: () -> String,
    ): JSONObject {
        val skipped = JSONObject().put("ok", true).put("result", JSONObject().put("added", false))
        val status = if (running) read("internet_status").optJSONObject("result") else null
        val row = status?.let { InternetModel(it).active(key) } ?: return skipped
        val blocks = read("contact_blocks")
        if (!blocks.optBoolean("ok") || row.optString("contact") in ContactBlocks.parseBlockedIds(blocks))
            return JSONObject().put("ok", false).put("error", "blocked or block list unavailable")
        val added = addContact(key)
        val contacts = JSONObject(settings()).optJSONArray("contacts") ?: JSONArray()
        if (added.optBoolean("ok") && (0 until contacts.length()).none { contacts.optString(it) == key })
            return JSONObject().put("ok", false).put("error", "settings not saved")
        return added
    }
}
