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
    /** The owner's names for contacts, by node ID; read only for a message notice with the names switch on. */
    private val contactNames: () -> Map<String, String> = { emptyMap() },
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
        val next = ChatInbox.updatedReads(key, previous, ids) { retained(key).orEmpty() }
        val editor = prefs.edit()
        if (prefs.getString("owner", null) != owner) {
            editor.clear().putString("owner", owner)
            // A kept reply text belongs to the identity it was written under (D-96).
            ReplyDrafts.clearAll(app)
        }
        editor.putString(key.storageKey, next).apply()
        revision++
    }

    fun retained(key: ChatKey): Set<String>? {
        val row = (if (key.group) activity(key.id) else result(personal())?.let(::direct)?.get(key)) ?: return null
        return ChatInbox.ids(row.optJSONArray("incoming"))
    }

    fun forget(key: ChatKey) {
        val editor = prefs.edit().remove(key.storageKey)
        val notice = prefs.getString(MessageNotice.PREF, null)
        val updated = if (notice != null) MessageNotice.removeChat(notice, key) else null
        if (notice != null) {
            // No covered chat left: the snapshot goes, and so does the notice that is showing.
            if (updated == null) editor.remove(MessageNotice.PREF)
            else editor.putString(MessageNotice.PREF, updated)
        }
        editor.apply()
        // A deleted chat keeps no reply text or recent token either (D-96), and nothing new is kept for it.
        ReplyDrafts.forget(app, key)
        if (notice != null && updated == null) {
            ChatNotifications.cancelMessage(app)
            ReplyDrafts.setFailedToken(app, null)
        } else if (updated != null) {
            // Other chats stay covered: show the notice again from the remainder, so it no longer shows the
            // deleted chat's name or offers Reply to it.
            val token = MessageNotice.tokenOf(updated)
            if (token != null) {
                val names = MessageNotice.savedNames(updated)
                val covered = MessageNotice.covered(updated, token).orEmpty().keys
                val plan = NoticeReply.plan(NoticeNames.on(app), token, snapshotFailed = false,
                    covered.map { it to names[it] })
                // Like the normal path: a reposted notice that offers Reply records its token.
                if (plan.reply) covered.singleOrNull()?.let { key ->
                    val savedOwner = prefs.getString("owner", null)
                    if (!savedOwner.isNullOrEmpty())
                        ReplyDrafts.addRecent(app, NoticeReply.Recent(token, key, savedOwner))
                }
                // Only if it is still showing, and silently: deleting a chat must not bring back (or sound)
                // an alert that was swiped away.
                if (ChatNotifications.isMessageShowing(app))
                    ChatNotifications.post(app, invitation = false, silent = true) { SavedNotice(token, plan) }
            }
        }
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

    /** Only scan all threads for UI reads or when actually posting a message alert. */
    fun snapshot(owner: String, notice: MessageNotice? = null): ChatInbox.Snapshot {
        // The names the app itself shows, only for a message notice and only with the switch on (D-96).
        val savedNames = if (notice != null && NoticeNames.on(app))
            runCatching { contactNames() }.getOrDefault(emptyMap()) else null
        fun seen(key: ChatKey, item: JSONObject, savedName: String? = null): Set<String> {
            val seen = reads(owner, key)
            // A name is kept only for a chat whose row was actually added to the snapshot.
            val added = notice?.include(key, ChatInbox.ids(item.optJSONArray("incoming")), seen,
                ChatNotifications.focused) == true
            if (added && savedNames != null) notice?.includeName(key, savedName ?: savedNames[key.id])
            return seen
        }
        val contacts = result(personal())
        val rows = mutableListOf<ChatInbox.Row>()
        var incomplete = contacts == null
        if (contacts != null) {
            for ((key, item) in direct(contacts)) {
                rows.add(ChatInbox.row(key, null, item, owner, seen(key, item)))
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
                rows.add(ChatInbox.row(key, group.optString("name"), item, owner,
                    seen(key, item, group.optString("name")), member = group.optBoolean("owner_is_member")))
            }
            if (response.isNull("next_start")) break
            val next = response.optInt("next_start", -1)
            if (next <= start || page == 15) { incomplete = true; break }
            start = next
        }
        val invites = ready()
        // Chats seen here exist again: a late reply failure may keep text for them once more.
        if (rows.isNotEmpty()) ReplyDrafts.unforget(app, rows.map { it.key })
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
                ChatNotifications.post(app, invitation = false) {
                    val notice = MessageNotice()
                    runCatching { snapshot(owner, notice) }.getOrNull() ?: return@post null
                    if (notice.empty) return@post null
                    val editor = prefs.edit()
                    if (prefs.getString("owner", null) != owner) {
                        editor.clear().putString("owner", owner)
                        // The reads were cleared for a new identity; kept reply texts and recent tokens go too.
                        ReplyDrafts.clearAll(app)
                    }
                    val encoded = notice.encode()
                    if (!editor.putString(MessageNotice.PREF, encoded).commit()) return@post null
                    val names = MessageNotice.savedNames(encoded)
                    val covered = MessageNotice.covered(encoded, notice.token).orEmpty().keys
                    val plan = NoticeReply.plan(NoticeNames.on(app), notice.token,
                        snapshotFailed = false, covered.map { it to names[it] })
                    // Remember the token only when the notice really offers Reply, so a reply typed against it
                    // can still keep its text if this snapshot is replaced or cleared before the reply arrives
                    // (never used for sending).
                    if (plan.reply) covered.singleOrNull()?.let {
                        ReplyDrafts.addRecent(app, NoticeReply.Recent(notice.token, it, owner))
                    }
                    SavedNotice(notice.token, plan)
                }
                break
            }
        }
    }
}
