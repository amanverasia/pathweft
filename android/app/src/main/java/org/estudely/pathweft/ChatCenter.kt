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
    /** Arrived photos for the chat list (point 4); null in tests that do not exercise them. */
    private val photoArrivals: PhotoArrivalStore? = null,
    /** Node IDs of blocked people; their arrivals never notify (point 4). */
    private val blockedIds: () -> Set<String> = { emptySet() },
    /** Cold start: the newest item row's caption for a chat, read through `item_list`; null when not found. */
    private val photoCaption: ((ChatKey, String) -> String?)? = null,
    /** Whether a page is still on this phone and its title, read through `page_read`; null when unknown. */
    private val pageFacts: ((String, String) -> PhotoArrivalStore.PageFacts?)? = null,
    /** A page arrival's page key, label and title, read through `item_list` and `page_read`. */
    private val arrivalPage: ((ChatKey, String) -> PhotoArrivalStore.PageArrival?)? = null,
) {
    private val prefs = app.getSharedPreferences("chat_read", 0)
    @Volatile var revision = 0L
        private set

    private fun reads(owner: String, key: ChatKey) = ChatInbox.readIds(owner,
        prefs.getString("owner", null), prefs.getString(key.storageKey, null))

    fun mark(owner: String, key: ChatKey, ids: Set<String>, retainedIncoming: List<String>? = null) {
        if (owner.isEmpty() || ids.isEmpty()) return
        val sameOwner = prefs.getString("owner", null) == owner
        val stored = if (sameOwner) reads(owner, key) else emptySet()
        val plan = ChatInbox.planMark(key, stored, ids, sameOwner, retainedIncoming) { retained(key) }
        if (!plan.changed) return
        val editor = prefs.edit()
        if (!sameOwner) {
            editor.clear().putString("owner", owner)
            // A kept reply text belongs to the identity it was written under (D-96).
            ReplyDrafts.clearAll(app)
        }
        if (plan.reads != null) editor.putString(key.storageKey, plan.reads)
        editor.apply()
        revision++
    }

    fun retained(key: ChatKey): List<String>? {
        val row = (if (key.group) activity(key.id) else result(personal())?.let(::direct)?.get(key)) ?: return null
        return ChatInbox.orderedIds(row.optJSONArray("incoming"))
    }

    fun forget(key: ChatKey) {
        photoArrivals?.forget(key)
        // The old order, exactly: the snapshot and read-mark edit, kept reply texts, the mute, then the notice.
        val drop = noticeEdit(key, mute = false, prefs.edit().remove(key.storageKey))
        // A deleted chat keeps no reply text or recent token either (D-96), and nothing new is kept for it.
        ReplyDrafts.forget(app, key)
        // …and no mute either: a later chat with the same person starts unmuted.
        MutedChatsStore.remove(app, key)
        noticeStep(key, mute = false, drop)
        revision++
    }

    /** What [noticeEdit] did: whether a snapshot was saved, whether [key] left it, and the remainder (null when none left). */
    private class NoticeDrop(val hadNotice: Boolean, val changed: Boolean, val updated: String?)

    /**
     * The edit step of taking [key] out of the showing notice's snapshot: remove its row (and name) and apply
     * that, in [editor] when given (the read marks go in the same commit, as in [forget]). For a mute ([mute])
     * a chat that is not covered changes nothing and applies nothing.
     */
    private fun noticeEdit(key: ChatKey, mute: Boolean,
                           editor: android.content.SharedPreferences.Editor?): NoticeDrop {
        val notice = prefs.getString(MessageNotice.PREF, null)
        if (notice == null) { editor?.apply(); return NoticeDrop(false, changed = false, null) }
        if (mute) {
            val covered = MessageNotice.tokenOf(notice)?.let { MessageNotice.covered(notice, it) }
            if (covered == null || key !in covered) return NoticeDrop(true, changed = false, notice)
        }
        val updated = MessageNotice.removeChat(notice, key)
        val edit = editor ?: prefs.edit()
        // No covered chat left: the snapshot goes, and so does the notice that is showing.
        if (updated == null) edit.remove(MessageNotice.PREF)
        else edit.putString(MessageNotice.PREF, updated)
        edit.apply()
        return NoticeDrop(true, changed = true, updated)
    }

    /**
     * The notice step of [noticeEdit]: no covered chat left, the notice goes through
     * [ChatNotifications.cancelMessage] (whose Android 15+ steps are guarded by its post lock, so a newer
     * alert is never removed); others left, it is shown again silently from the remainder, only if it is
     * still showing. For a mute nothing happens unless the chat actually left the snapshot, and a showing
     * "Reply not sent" notice is never touched — its snapshot is already updated underneath it, so the muted
     * chat can no longer be named, counted, marked read or replied to through it.
     */
    private fun noticeStep(key: ChatKey, mute: Boolean, drop: NoticeDrop) {
        if (!drop.hadNotice) return
        if (mute && (!drop.changed || ChatNotifications.failureNoticeShowing(app))) return
        val updated = drop.updated
        if (updated == null) {
            ChatNotifications.cancelMessage(app)
            if (!mute) ReplyDrafts.setFailedToken(app, null)
        } else {
            // Other chats stay covered: show the notice again from the remainder, so it no longer shows the
            // dropped chat's name or offers Reply to it.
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
                // Only if it is still showing, and silently: dropping a chat must not bring back (or sound)
                // an alert that was swiped away.
                if (ChatNotifications.isMessageShowing(app))
                    ChatNotifications.post(app, invitation = false, silent = true) {
                        SavedNotice(token, plan, MessageNotice.latestSent(updated))
                    }
            }
        }
    }

    /**
     * Mute or unmute [key] for [owner], on this worker (the same one as [onEvents], so a chat cannot become
     * muted between the arrival check and the snapshot). False — and nothing changed — when the owner is
     * unknown or the committed write failed. Muting takes the chat out of a showing notice; unmuting posts
     * nothing for older messages (the next one gives a normal notice counting everything unread).
     */
    fun setMuted(owner: String, key: ChatKey, on: Boolean): Boolean {
        if (owner.isEmpty()) return false
        if (!MutedChatsStore.set(app, owner, key, on)) return false
        if (on) {
            // The mute is saved: a failure in the notice step must not lose it or crash the worker. The
            // snapshot is rebuilt from the mutes at the next notice, so the chat still never gets one.
            runCatching { noticeStep(key, mute = true, noticeEdit(key, mute = true, editor = null)) }
        }
        revision++
        return true
    }

    /** Photos seen on screen (point 2): remembered here, never in the texts' read set that trims them away. */
    fun markPhotosRead(key: ChatKey, ids: Set<String>) {
        val store = photoArrivals ?: return
        if (store.markSeen(key, ids)) revision++
    }

    /** Opening a chat clears its received photo/voice unread marks, also for arrivals not on the first page. */
    fun markChatPhotosRead(key: ChatKey) {
        val store = photoArrivals ?: return
        if (store.markReceivedSeen(key)) revision++
    }

    /** A deleted photo leaves no stale preview or unread count behind. */
    fun photoDeleted(itemId: String) {
        photoArrivals?.forgetItem(itemId)
        revision++
    }

    fun photosDeleted() {
        photoArrivals?.clear()
        revision++
    }

    /** A page deleted or blocked here leaves no stale Chats preview or unread count behind (label null: whole key). */
    fun pageDeleted(pageKey: String, label: String? = null) {
        photoArrivals?.removePage(pageKey, label)
        revision++
    }

    fun pagesDeleted() {
        photoArrivals?.clearPages()
        revision++
    }

    /** The owner just sent an item here: the chat list previews it like a last message (point 4). */
    fun recordOwnItem(key: ChatKey, id: String, kind: String, caption: String? = null) {
        photoArrivals?.record(key, PhotoArrivalStore.Stored(
            id, kind, "", true, System.currentTimeMillis(), caption.orEmpty(),
        ))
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

    private fun ready(): List<GroupsUse.Invitation>? = result(invitations())?.let {
        ChatInbox.readyInvites(it, System.currentTimeMillis())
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
        // The chats muted on this phone (D-99): read once for the whole snapshot, rows and notice alike.
        val muted = MutedChatsStore.keys(app, owner)
        // The names the app itself shows, only for a message notice and only with the switch on (D-96).
        val savedNames = if (notice != null && NoticeNames.on(app))
            runCatching { contactNames() }.getOrDefault(emptyMap()) else null
        fun seen(key: ChatKey, item: JSONObject, savedName: String? = null): Pair<Set<String>, Set<String>> {
            val ordered = ChatInbox.orderedIds(item.optJSONArray("incoming"))
            val incoming = ordered.toSet()
            val seen = reads(owner, key)
            // A name is kept only for a chat whose row was actually added to the snapshot; a muted chat never is.
            val added = notice?.include(key, incoming, seen,
                ChatNotifications.focused, muted = key in muted,
                sentAtMs = item.optJSONObject("last")?.let { last ->
                    last.optLong("sent_at_ms").takeIf { it > 0 }
                }) == true
            if (added && savedNames != null) notice?.includeName(key, savedName ?: savedNames[key.id])
            return incoming to seen
        }
        val contacts = result(personal())
        val rows = mutableListOf<ChatInbox.Row>()
        var incomplete = contacts == null
        if (contacts != null) {
            for ((key, item) in direct(contacts)) {
                val (incoming, read) = seen(key, item)
                rows.add(ChatInbox.row(key, null, item, owner, read, muted = key in muted, incoming = incoming))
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
                val (incoming, read) = seen(key, item, group.optString("name"))
                rows.add(ChatInbox.row(key, group.optString("name"), item, owner,
                    read, member = group.optBoolean("owner_is_member"),
                    muted = key in muted, incoming = incoming))
            }
            if (response.isNull("next_start")) break
            val next = response.optInt("next_start", -1)
            if (next <= start || page == 15) { incomplete = true; break }
            start = next
        }
        // Arrived photos stand in the chat list like a last message (point 4): "Photo" preview, its time,
        // and its unseen ids in the unread count until the owner opens the chat. A direct chat with only
        // photos/voice notes and no text gets a row of its own, for a contact still saved and not blocked.
        val contactIds = ChatInbox.ids(contacts?.optJSONArray("contacts")).toList()
        val withPhotos = photoArrivals?.let { store ->
            // Captions stay in memory; after a cold start ask the node once per chat showing a photo last.
            photoCaption?.let { lookup ->
                for ((key, summary) in store.summaries()) {
                    val last = summary.last
                    if (last.caption == null && last.kind != "voice" && last.kind != "page") {
                        lookup(key, last.id)?.let { store.rememberCaption(last.id, it) }
                    }
                }
            }
            val blocked = runCatching { blockedIds() }.getOrDefault(emptySet())
            ChatPhotoArrivals.merge(rows, contactIds, blocked, muted, store,
                app.getString(R.string.photo_notice), app.getString(R.string.photo_notice_voice),
                you = { word -> app.getString(R.string.photo_you, word) },
                pageFacts = pageFacts)
        } ?: rows
        val invites = ready()
        // One invitation to another app's group names its app and inviter on the Chats row, where known (E-141).
        val singleApp = invites?.singleOrNull()?.takeIf {
            it.channel != null && it.channel != AppAccessProtocol.CHAT_CHANNEL
        }
        val invitationNames = singleApp?.let { invitation ->
            val inviter = invitation.inviterId?.let { id ->
                runCatching { contactNames() }.getOrDefault(emptyMap())[id]
            }?.let { FeedText.clean(it, GroupsUse.NAME_CAP) }?.takeIf { it.isNotBlank() }
            ChatInbox.InvitationNames(invitation.channel?.let(::appName), inviter)
        }?.takeIf { it.app != null || it.inviter != null }
        // Chats seen here exist again: a late reply failure may keep text for them once more.
        if (withPhotos.isNotEmpty()) ReplyDrafts.unforget(app, withPhotos.map { it.key })
        return ChatInbox.Snapshot(ChatInbox.sorted(withPhotos), contactIds,
            invites?.size ?: 0, incomplete || invites == null, invitationNames)
    }

    /** Android's name for the app that keeps a group, when it is installed and readable; null otherwise. */
    private fun appName(channel: String): String? = try {
        app.packageManager.getApplicationLabel(app.packageManager.getApplicationInfo(channel, 0)).toString().trim()
            .takeIf { it.isNotEmpty() }
    } catch (_: Exception) { null }

    /** Use just this drain, never the replayable event history. Check a burst once per
     * affected conversation against the same visibility rules as the Inbox. Returns the chats whose
     * reply links or reactions changed, for the open chat to refresh itself silently (0.3.23); they are
     * apart from [revision], so they never refresh Chats, sound, or count as unread. */
    fun onEvents(owner: String, events: JSONArray): Map<ChatKey, Boolean> {
        val arrivals = ChatInbox.arrivals(events)
        if (arrivals.changed) revision++
        if (arrivals.offers.isNotEmpty() && ready()?.any { (it.group to it.offer) in arrivals.offers } == true) {
            ChatNotifications.post(app, invitation = true)
        }
        val personalRows by lazy { result(personal())?.let(::direct).orEmpty() }
        // The same worker as setMuted: a chat cannot become muted between this check and the snapshot below.
        val muted = MutedChatsStore.keys(app, owner)
        // Arrived photos (point 4): remember them for the chat list, and ring once per burst like a text —
        // never for a muted, focused or blocked chat, and never with content in the notice.
        photoArrivals?.let { store ->
            if (arrivals.items.isNotEmpty()) {
                val now = System.currentTimeMillis()
                fun ownArrival(arrival: ChatInbox.ItemArrival) =
                    arrival.author.isNotEmpty() && arrival.author == owner
                for ((key, list) in arrivals.items) for (arrival in list) {
                    var pageKey = arrival.pageKey
                    var label = arrival.label
                    var title = arrival.caption
                    if (arrival.kind == "page" && pageKey.isEmpty()) {
                        val info = runCatching { arrivalPage?.invoke(key, arrival.id) }.getOrNull()
                        if (info != null) {
                            pageKey = info.pageKey
                            label = info.label
                            if (title.isEmpty()) title = info.title
                        }
                    }
                    store.record(key, PhotoArrivalStore.Stored(arrival.id, arrival.kind, arrival.author,
                        ownArrival(arrival), now, title, pageKey, label))
                }
                val names = runCatching { contactNames() }.getOrDefault(emptyMap())
                val blocked = runCatching { blockedIds() }.getOrDefault(emptySet())
                outer@ for ((key, list) in arrivals.items) {
                    if (ChatNotifications.focused == key || key in muted) continue
                    for (arrival in list) {
                        // An own item is never an arrival from the other phone: never ring for it.
                        if (ownArrival(arrival)) continue
                        if (arrival.author.isNotEmpty() && arrival.author in blocked) continue
                        ChatNotifications.postPhoto(app, name = names[arrival.author],
                            silent = !ChatNotifications.wouldRing(key), ringKey = key, kind = arrival.kind,
                            caption = arrival.caption)
                        break@outer
                    }
                }
            }
        }
        for ((key, ids) in arrivals.messages) {
            if (ChatNotifications.focused == key || key in muted) continue
            val row = (if (key.group) activity(key.id) else personalRows[key]) ?: continue
            val ordered = ChatInbox.orderedIds(row.optJSONArray("incoming"))
            val incoming = ordered.toSet()
            val seen = reads(owner, key)
            if (ChatInbox.shouldNotify(ids, incoming, seen)
                && ChatNotifications.focused != key) {
                // One long text rings once: parts from this chat within 5 seconds of its ring update silently.
                ChatNotifications.post(app, invitation = false, silent = !ChatNotifications.wouldRing(key), ringKey = key) {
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
        return arrivals.extras.associateWith { it in arrivals.dropped }
    }
}
