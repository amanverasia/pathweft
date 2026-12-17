package org.estudely.pathweft

import android.app.Application
import org.json.JSONArray
import org.json.JSONObject

/** Runs on NodeController's worker. The only durable UI state is the IDs the owner saw;
 * never save previews, a second copy of a conversation or a remote read receipt. */
internal class ChatCenter(
    private val app: Application,
    private val personal: () -> JSONObject,
    private val scoped: (JSONObject) -> JSONObject,
    private val invitations: () -> JSONObject,
) {
    private val prefs = app.getSharedPreferences("chat_read", 0)
    @Volatile var revision = 0L
        private set

    private fun reads(owner: String, key: ChatKey) = ChatInbox.readIds(owner,
        prefs.getString("owner", null), prefs.getString(key.storageKey, null))

    fun mark(owner: String, key: ChatKey, ids: Set<String>) {
        if (owner.isEmpty() || ids.isEmpty()) return
        val previous = reads(owner, key)
        if (previous.containsAll(ids)) return
        val next = ChatInbox.updatedReads(key, previous, ids) {
            val row = if (key.group) activity(key.id) else result(personal())?.let(::direct)?.get(key)
            ChatInbox.ids(row?.optJSONArray("incoming"))
        }
        val editor = prefs.edit()
        if (prefs.getString("owner", null) != owner) editor.clear().putString("owner", owner)
        editor.putString(key.storageKey, next).apply()
        revision++
    }

    fun forget(key: ChatKey) {
        prefs.edit().remove(key.storageKey).apply()
        revision++
    }

    /** Something about a chat changed without a new message, for example the person left a group (E-66). */
    fun changed() {
        revision++
    }

    private fun result(response: JSONObject): JSONObject? =
        response.takeIf { it.optBoolean("ok") }?.optJSONObject("result")

    private fun activity(id: String) =
        result(scoped(JSONObject().put("command", "group_activity").put("group", id)))

    private fun ready() = result(invitations())?.let {
        ChatInbox.readyInvites(it, AppAccessProtocol.CHAT_CHANNEL, System.currentTimeMillis())
    }

    private fun direct(result: JSONObject): Map<ChatKey, JSONObject> {
        val rows = result.getJSONArray("conversations")
        return (0 until rows.length()).associate { index ->
            val row = rows.getJSONObject(index)
            ChatKey(row.getString("contact"), false) to row
        }
    }

    /** Only an open Inbox reads every thread. The service's half-second poll does not. */
    fun snapshot(owner: String): ChatInbox.Snapshot {
        val contacts = result(personal())
        val rows = mutableListOf<ChatInbox.Row>()
        var incomplete = contacts == null
        if (contacts != null) {
            for ((key, item) in direct(contacts)) {
                rows.add(ChatInbox.row(key, null, item, owner, reads(owner, key)))
            }
        }
        var start = 0
        // The node has 16 group places. Only the signed channel's current memberships qualify.
        for (page in 0 until 16) {
            val response = result(scoped(JSONObject().put("command", "group_status").put("start", start)))
            if (response == null) { incomplete = true; break }
            val groups = response.getJSONArray("groups")
            for (index in 0 until groups.length()) {
                val group = groups.getJSONObject(index)
                val key = ChatKey(group.getString("group"), true)
                val item = activity(key.id)
                if (item == null) { incomplete = true; continue }
                // A group the person left or was removed from stays, to read, until it is forgotten (E-66, D-62).
                rows.add(ChatInbox.row(key, group.optString("name"), item, owner, reads(owner, key),
                    member = group.optBoolean("owner_is_member")))
            }
            if (response.isNull("next_start")) break
            val next = response.optInt("next_start", -1)
            if (next <= start || page == 15) { incomplete = true; break }
            start = next
        }
        val invites = ready()
        return ChatInbox.Snapshot(ChatInbox.sorted(rows), ChatInbox.ids(contacts?.optJSONArray("contacts")).toList(),
            invites?.size ?: 0, incomplete || invites == null)
    }

    /** Use just this drain, never the replayable event history. Check a burst once per
     * affected conversation against the same visibility rules as the Inbox. */
    fun onEvents(owner: String, events: JSONArray) {
        val arrivals = ChatInbox.arrivals(events)
        if (arrivals.changed) revision++
        if (arrivals.offers.isNotEmpty() && ready()?.any { it in arrivals.offers } == true) {
            ChatNotifications.post(app, invitation = true)
        }
        val personalRows by lazy { result(personal())?.let(::direct).orEmpty() }
        for ((key, ids) in arrivals.messages) {
            if (ChatNotifications.focused == key) continue
            val row = (if (key.group) activity(key.id) else personalRows[key]) ?: continue
            if (ChatInbox.shouldNotify(ids, ChatInbox.ids(row.optJSONArray("incoming")), reads(owner, key))
                && ChatNotifications.focused != key) {
                ChatNotifications.post(app, invitation = false)
                break
            }
        }
    }
}
