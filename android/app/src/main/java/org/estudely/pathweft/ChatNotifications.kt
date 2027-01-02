package org.estudely.pathweft

import android.Manifest
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.RemoteInput
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build

/** A saved snapshot and what its notice may say. With the names switch off the plan is the generic notice of today. */
internal data class SavedNotice(val token: String, val plan: NoticeReply.Plan, val sentAtMs: Long? = null)

/**
 * One long text must ring once: parts of one text from the same chat arrive together, so a chat that
 * rang less than [WINDOW_MS] ago updates silently. A message from another chat still rings. The clock
 * is passed in, so tests control it.
 */
internal class RingGate(private val windowMs: Long = WINDOW_MS) {
    private val lastRingAt = mutableMapOf<ChatKey, Long>()

    /** Whether a notice posted now for [key] would ring. Peeking records nothing: a ring is
     * recorded only when a notice really posts ([record]), so a suppressed or lost post
     * never silences the next message. */
    fun wouldRing(key: ChatKey, nowMs: Long): Boolean {
        lastRingAt.entries.removeAll { nowMs - it.value >= windowMs }
        val last = lastRingAt[key] ?: return true
        return nowMs - last >= windowMs
    }

    fun record(key: ChatKey, nowMs: Long) {
        lastRingAt[key] = nowMs
    }

    companion object {
        const val WINDOW_MS = 5_000L
    }
}

/**
 * No message text, group IDs or contact IDs in the notification or launch intent. Names appear only while the
 * owner turned "Show names in notifications" on (D-96), and then only the one covered chat's saved name.
 */
internal object ChatNotifications {
    private const val MESSAGES = 3
    private const val INVITES = 4
    private const val NOT_KEPT_ID = 6
    @Volatile var focused: ChatKey? = null

    /** Guards [id3Posts] and [removalGeneration], and serialises posting on id 3 with removing it. */
    private val postLock = Any()
    private val ringGate = RingGate()

    /** Whether a message notice for [key] may ring now: not within [RingGate.WINDOW_MS] of its last posted ring. */
    fun wouldRing(key: ChatKey): Boolean =
        synchronized(postLock) { ringGate.wouldRing(key, android.os.SystemClock.elapsedRealtime()) }

    private fun recordRing(key: ChatKey) {
        synchronized(postLock) { ringGate.record(key, android.os.SystemClock.elapsedRealtime()) }
    }
    private var id3Posts = 0
    private var removalGeneration = 0
    private val mainHandler by lazy { android.os.Handler(android.os.Looper.getMainLooper()) }

    private fun discard(context: Context) {
        context.getSharedPreferences("chat_read", 0).edit().remove(MessageNotice.PREF).apply()
    }

    fun clear(context: Context, invitation: Boolean) {
        if (!invitation) discard(context)
        if (invitation) context.getSystemService(NotificationManager::class.java).cancel(INVITES)
        else cancelMessage(context)
    }

    /**
     * Really remove the message notice (id 3) — the one way every id-3 cancellation goes. On Android 17 a
     * notice that got a direct reply (LIFETIME_EXTENDED_BY_DIRECT_REPLY) survives the first cancel: an update
     * enqueued just before it is posted only ~200 ms later, the cancel is judged by the old record, refused,
     * and the old notice (with its spent actions) is put back. So: cancel at once (normal notices vanish
     * then); after 400 ms, if no newer id-3 notice was posted by us since and id 3 is still showing, post a
     * silent nameless update (no actions; a group summary, muted by GROUP_ALERT_CHILDREN so it never sounds),
     * and 600 ms after that cancel
     * again; if it is still showing 600 ms later, repeat once. Raising [id3Posts] on every real id-3 post
     * and checking it under the same lock means a newer alert is never replaced or removed. Only the newest
     * pending removal runs.
     *
     * Below API 35 a plain cancel is enough for a notice nobody replied to, so the steps above run there
     * only when [afterReply] says this removal follows a direct reply on this notice ([cancelFor]). There
     * SystemUI itself keeps such a notice in the shade after the cancel, although it is no longer listed as
     * active, so "still showing" cannot be asked from the active notices: the update is posted anyway (the
     * generation/posts checks still protect a newer alert and a "Reply not sent" notice posted since), and
     * only one such round runs — posting the update again after it already removed the row would show a
     * false "New message" notice for a moment. A plain cancel below API 35 does not raise the removal
     * generation, so it cannot supersede a pending reply removal (opening the chats or tapping Mark as read
     * on the leftover row); the posts check still protects a newer alert.
     */
    fun cancelMessage(context: Context, afterReply: Boolean = false) {
        val manager = context.getSystemService(NotificationManager::class.java)
        val (generation, posts) = synchronized(postLock) {
            manager.cancel(MESSAGES)
            if (Build.VERSION.SDK_INT >= 35 || afterReply) ++removalGeneration
            removalGeneration to id3Posts
        }
        if (Build.VERSION.SDK_INT >= 35) {
            mainHandler.postDelayed({ updateThenCancel(context, generation, posts, round = 1) }, 400)
        } else if (afterReply) {
            mainHandler.postDelayed({ updateThenCancel(context, generation, posts, round = 1, forced = true) }, 400)
        }
    }

    private fun updateThenCancel(context: Context, generation: Int, posts: Int, round: Int, forced: Boolean = false) {
        val manager = context.getSystemService(NotificationManager::class.java)
        val proceed = synchronized(postLock) {
            if (generation != removalGeneration || posts != id3Posts) return@synchronized false
            if (!forced && !isMessageShowing(context)) return@synchronized false
            val open = PendingIntent.getActivity(context, MESSAGES, Intent(context, InboxActivity::class.java),
                PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
            val builder = Notification.Builder(context, "chat_messages")
                .setSmallIcon(R.drawable.ic_pathweft)
                .setContentTitle(context.getString(R.string.inbox_new_message))
                .setContentText(context.getString(R.string.inbox_open))
                .setVisibility(PRIVATE_VISIBILITY)
                .setOnlyAlertOnce(true)
                .setGroup("pathweft_messages")
                .setGroupSummary(true)
                .setGroupAlertBehavior(Notification.GROUP_ALERT_CHILDREN)
                .setContentIntent(open)
                .setAutoCancel(true)
            // A forced update exists only to clear the retained row on this phone; never bridge it elsewhere.
            if (forced) builder.setLocalOnly(true)
            val update = builder.build()
            try { manager.notify(MESSAGES, update) } catch (_: SecurityException) { /* Permission changed. */ }
            true
        }
        if (!proceed) return
        mainHandler.postDelayed({ cancelAgain(context, generation, posts, round, forced) }, 600)
    }

    private fun cancelAgain(context: Context, generation: Int, posts: Int, round: Int, forced: Boolean = false) {
        val manager = context.getSystemService(NotificationManager::class.java)
        val proceed = synchronized(postLock) {
            if (generation != removalGeneration || posts != id3Posts) return@synchronized false
            manager.cancel(MESSAGES)
            true
        }
        // Forced (below API 35 after a reply) runs one round only: a second update post would re-show a
        // false nameless notice after the first round already removed the row.
        if (!proceed || forced || round >= 2) return
        mainHandler.postDelayed({
            val stillShowing = synchronized(postLock) {
                generation == removalGeneration && posts == id3Posts && isMessageShowing(context)
            }
            if (stillShowing) updateThenCancel(context, generation, posts, round + 1)
        }, 600)
    }

    const val PRIVATE_VISIBILITY = Notification.VISIBILITY_SECRET
    val requestTitle = R.string.internet_notice
    val requestBody = R.string.internet_review_notice

    fun request(context: Context) = post(context, invitation = false, request = true)

    private const val PENDING_READY = 7

    /** A far-apart request was approved and waits for Ravi's explicit code confirmation. No names, codes or keys. */
    fun pendingReady(context: Context) {
        if (!allowed(context)) return
        val manager = context.getSystemService(NotificationManager::class.java)
        manager.createNotificationChannel(NotificationChannel("connection_ready",
            context.getString(R.string.pair_ready_notice_title), NotificationManager.IMPORTANCE_DEFAULT))
        val open = PendingIntent.getActivity(context, PENDING_READY, Intent(context, FinishConnectingActivity::class.java),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
        val notice = Notification.Builder(context, "connection_ready")
            .setSmallIcon(R.drawable.ic_pathweft)
            .setContentTitle(context.getString(R.string.pair_ready_notice_title))
            .setContentText(context.getString(R.string.pair_ready_notice_text))
            .setVisibility(PRIVATE_VISIBILITY)
            .setContentIntent(open)
            .setAutoCancel(true)
            .build()
        try { manager.notify(PENDING_READY, notice) } catch (_: SecurityException) { /* Permission changed. */ }
    }

    fun cancelPendingReady(context: Context) {
        context.getSystemService(NotificationManager::class.java).cancel(PENDING_READY)
    }

    private const val PENDING_CONNECTED = 8

    /** D-142: link connection finished while the invite page is closed; opens the chat. */
    fun connected(context: Context, contact: String, name: String?) {
        if (!allowed(context) || contact.isEmpty()) return
        cancelPendingReady(context)
        val manager = context.getSystemService(NotificationManager::class.java)
        manager.createNotificationChannel(NotificationChannel("connection_ready",
            context.getString(R.string.pair_ready_notice_title), NotificationManager.IMPORTANCE_DEFAULT))
        val open = PendingIntent.getActivity(context, PENDING_CONNECTED,
            Intent(context, GroupChatActivity::class.java)
                .putExtra(GroupChatActivity.EXTRA_CONTACT, contact)
                .also { if (!name.isNullOrBlank()) it.putExtra("name", name) },
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
        val title = if (!name.isNullOrBlank()) context.getString(R.string.pair_connected_notice_named, name)
            else context.getString(R.string.pair_connected_notice_unnamed)
        val notice = Notification.Builder(context, "connection_ready")
            .setSmallIcon(R.drawable.ic_pathweft)
            .setContentTitle(title)
            .setContentText(context.getString(R.string.pair_connected_notice_text))
            .setVisibility(PRIVATE_VISIBILITY)
            .setContentIntent(open)
            .setAutoCancel(true)
            .build()
        try { manager.notify(PENDING_CONNECTED, notice) } catch (_: SecurityException) { /* Permission changed. */ }
    }

    fun cancelPendingConnected(context: Context) {
        context.getSystemService(NotificationManager::class.java).cancel(PENDING_CONNECTED)
    }

    /** D-142: one connected notice, only when no page for that contact is in front. */
    fun connectedNoticeWanted(
        contact: String,
        inviteVisible: String?,
        requestsVisible: String?,
        finishingVisible: Set<String>,
    ): Boolean = contact.isNotEmpty() && inviteVisible != contact && requestsVisible != contact &&
        contact !in finishingVisible

    // An action is optional. Failure to save its snapshot must never suppress the alert.
    fun postMessage(save: () -> SavedNotice?, discard: () -> Unit, notify: (SavedNotice?) -> Unit) {
        val saved = runCatching { save() }.getOrNull()
        if (saved == null) runCatching { discard() }
        notify(saved)
    }

    private fun allowed(context: Context): Boolean =
        !(Build.VERSION.SDK_INT >= 33 &&
            context.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED) &&
            context.getSystemService(NotificationManager::class.java).areNotificationsEnabled()

    fun post(context: Context, invitation: Boolean, request: Boolean = false, silent: Boolean = false,
             ringKey: ChatKey? = null, save: (() -> SavedNotice?)? = null) {
        if (!allowed(context)) return
        val manager = context.getSystemService(NotificationManager::class.java)
        val id = if (request) 5 else if (invitation) INVITES else MESSAGES
        val channel = if (request) "internet_requests" else if (invitation) "chat_invitations" else "chat_messages"
        val category = if (request) R.string.internet_incoming else if (invitation) R.string.inbox_invites else R.string.inbox_messages
        manager.createNotificationChannel(NotificationChannel(channel, context.getString(category),
            NotificationManager.IMPORTANCE_DEFAULT))
        val target = if (request) InternetRequestsActivity::class.java else if (invitation) GroupsActivity::class.java else InboxActivity::class.java
        // An invitation opens its review at once when it is the only one waiting, as from Chats.
        val intent = Intent(context, target).apply { if (invitation) putExtra(GroupsActivity.EXTRA_REVIEW, true) }
        val open = PendingIntent.getActivity(context, id, intent, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
        val builder = Notification.Builder(context, channel)
            .setSmallIcon(R.drawable.ic_pathweft)
            .setContentTitle(context.getString(if (request) requestTitle else if (invitation) R.string.inbox_new_invite else R.string.inbox_new_message))
            .setContentText(context.getString(if (request) requestBody else if (invitation) R.string.inbox_review_invite else R.string.inbox_open))
            .setVisibility(PRIVATE_VISIBILITY)
            .setContentIntent(open)
            .setAutoCancel(true)
            .setOnlyAlertOnce(silent)
        if (silent) builder.setSound(null as android.net.Uri?)
        fun notify(saved: SavedNotice?) {
            val plan = saved?.plan
            val drawn = NoticeReply.rendered(plan)
            if (plan != null) when (drawn.kind) {
                NoticeReply.TitleKind.GENERIC -> {}
                NoticeReply.TitleKind.FROM ->
                    builder.setContentTitle(context.getString(R.string.inbox_new_from, plan.name))
                NoticeReply.TitleKind.IN ->
                    builder.setContentTitle(context.getString(R.string.inbox_new_in, plan.name))
                NoticeReply.TitleKind.MULTI ->
                    builder.setContentTitle(context.getString(R.string.inbox_new_multi, plan.chats))
            }
            val token = saved?.token
            if (token != null && NoticeReply.NoticeAction.MARK_READ in drawn.actions) {
                val read = Intent(context, MarkReadReceiver::class.java).setAction(token)
                val action = PendingIntent.getBroadcast(context, id, read, PendingIntent.FLAG_IMMUTABLE)
                builder.addAction(Notification.Action.Builder(null, context.getString(R.string.inbox_mark_read), action).build())
            }
            if (token != null && NoticeReply.NoticeAction.REPLY in drawn.actions) {
                val reply = Intent(context, ReplyReceiver::class.java).setAction(token)
                // RemoteInput needs a mutable PendingIntent; before API 31 that is the default when no flag is set.
                val flags = (if (Build.VERSION.SDK_INT >= 31) PendingIntent.FLAG_MUTABLE else 0) or
                    PendingIntent.FLAG_UPDATE_CURRENT
                val replyAction = PendingIntent.getBroadcast(context, id, reply, flags)
                val remote = RemoteInput.Builder(NoticeReply.REPLY_KEY)
                    .setLabel(context.getString(R.string.inbox_reply)).build()
                val replyBuilder = Notification.Action.Builder(null, context.getString(R.string.inbox_reply), replyAction)
                    .addRemoteInput(remote)
                if (Build.VERSION.SDK_INT >= 28) replyBuilder.setAllowGeneratedReplies(false)
                if (Build.VERSION.SDK_INT >= 31) replyBuilder.setAuthenticationRequired(true)
                builder.addAction(replyBuilder.build())
            }
            if (id == MESSAGES && saved?.sentAtMs != null) {
                val clock = android.text.format.DateFormat.getTimeFormat(context).format(java.util.Date(saved.sentAtMs))
                builder.setContentText(context.getString(R.string.inbox_open_sent, clock))
            }
            val built = builder.build()
            try {
                if (id == MESSAGES) synchronized(postLock) { id3Posts++; manager.notify(id, built) }
                else manager.notify(id, built)
                // Only a notice that really posted (and rang) starts this chat's quiet window.
                if (id == MESSAGES && !silent && ringKey != null) recordRing(ringKey)
            } catch (_: SecurityException) { /* Permission changed. */ }
            if (id == MESSAGES) ReplyDrafts.setFailedToken(context, null)
            // The switch may have gone off while the snapshot was being saved: a named notice must not stay up.
            if (drawn.kind != NoticeReply.TitleKind.GENERIC && !NoticeNames.on(context)) cancelMessage(context)
        }
        if (id == MESSAGES) postMessage({ save?.invoke() }, { discard(context) }, ::notify)
        else notify(null)
    }

    /**
     * A received photo or voice note (point 4): the notice names the photo and its caption ("Photo: ..."), or the
     * voice kind's word; with names on it may say whose it is. Content stays hidden on the lock screen
     * ([PRIVATE_VISIBILITY]). It rings like a text under the one-ring rule ([RingGate] via
     * [wouldRing]/[recordRing], already applied by the caller through `silent`).
     */
    fun postPhoto(context: Context, name: String?, silent: Boolean, ringKey: ChatKey, kind: String = "photo",
                  caption: String? = null) {
        if (!allowed(context)) return
        val manager = context.getSystemService(NotificationManager::class.java)
        manager.createNotificationChannel(NotificationChannel("chat_messages",
            context.getString(R.string.inbox_messages), NotificationManager.IMPORTANCE_DEFAULT))
        val open = PendingIntent.getActivity(context, MESSAGES, Intent(context, InboxActivity::class.java),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
        val isPage = kind == "page"
        val word = when {
            isPage -> context.getString(R.string.pages_page_word)
            kind == "voice" -> context.getString(R.string.photo_notice_voice)
            else -> context.getString(R.string.photo_notice)
        }
        val shown = if (kind == "voice" || isPage) word else PhotoModel.markedCaption(word, caption)
        val cleanCaption = if (kind == "voice" || isPage) "" else PhotoModel.captionPreview(caption)
        val title = when {
            isPage -> if (NoticeNames.on(context) && !name.isNullOrEmpty())
                context.getString(R.string.pages_notice_from, name) else word
            NoticeNames.on(context) && !name.isNullOrEmpty() && cleanCaption.isNotEmpty() ->
                context.getString(R.string.photo_notice_from_caption, name, cleanCaption)
            NoticeNames.on(context) && !name.isNullOrEmpty() ->
                context.getString(R.string.photo_notice_from, shown, name)
            else -> shown
        }
        val builder = Notification.Builder(context, "chat_messages")
            .setSmallIcon(R.drawable.ic_pathweft)
            .setContentTitle(title)
            .setContentText(context.getString(R.string.inbox_open))
            .setVisibility(PRIVATE_VISIBILITY)
            .setOnlyAlertOnce(silent)
            .setContentIntent(open)
            .setAutoCancel(true)
        if (silent) builder.setSound(null as android.net.Uri?)
        val built = builder.build()
        try {
            synchronized(postLock) { id3Posts++; manager.notify(MESSAGES, built) }
            if (!silent) recordRing(ringKey)
        } catch (_: SecurityException) { /* Permission changed. */ }
    }

    /** The message notice is showing right now (so a silent repost would not bring back a swiped-away alert). */
    fun isMessageShowing(context: Context): Boolean = runCatching {
        context.getSystemService(NotificationManager::class.java)
            .activeNotifications.any { it.id == MESSAGES }
    }.getOrDefault(false)

    /** The failure mark, treated as absent when no notice with id 3 is showing (tapped away, reboot, …),
     * so a stale mark can never hide a later failure notice. */
    private fun currentFailedToken(context: Context): String? {
        val marked = ReplyDrafts.failedToken(context) ?: return null
        if (isMessageShowing(context)) return marked
        ReplyDrafts.setFailedToken(context, null)
        return null
    }

    /**
     * A reply that was not sent: no actions, so Android does not keep showing its spinner. A tap opens Chats.
     * The notice is tagged with its reply's token: another reply's result may replace or cancel it only if it
     * belongs to that reply too (see [NoticeReply.ownsShownNotice]).
     */
    fun postReplyFailed(context: Context, token: String, kind: NoticeReply.FailureKind) {
        // NOT_KEPT goes on its own id, so showing it beside a newer alert does not remove that alert — and it
        // is never held back by ownership: every not-kept reply shows its notice again, with sound.
        val notKept = kind == NoticeReply.FailureKind.NOT_KEPT
        val failedId = if (notKept) NOT_KEPT_ID else MESSAGES
        if (!notKept && !NoticeReply.ownsShownNotice(currentFailedToken(context), token)) return
        if (!allowed(context)) return
        val manager = context.getSystemService(NotificationManager::class.java)
        manager.createNotificationChannel(NotificationChannel("chat_messages",
            context.getString(R.string.inbox_messages), NotificationManager.IMPORTANCE_DEFAULT))
        val open = PendingIntent.getActivity(context, failedId, Intent(context, InboxActivity::class.java),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
        // Tapped, swiped away or cleared: the failure mark goes with the notice.
        val cleared = Intent(context, ClearFailedReceiver::class.java).setAction(token)
        val delete = PendingIntent.getBroadcast(context, failedId, cleared,
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
        val notice = Notification.Builder(context, "chat_messages")
            .setSmallIcon(R.drawable.ic_pathweft)
            .setContentTitle(context.getString(when (kind) {
                NoticeReply.FailureKind.RETRY -> R.string.inbox_reply_failed
                NoticeReply.FailureKind.GONE -> R.string.inbox_reply_gone
                NoticeReply.FailureKind.NOT_KEPT -> R.string.inbox_reply_not_kept
            }))
            .setContentText(context.getString(R.string.inbox_open))
            .setVisibility(PRIVATE_VISIBILITY)
            .setContentIntent(open)
            .setDeleteIntent(delete)
            .setAutoCancel(true)
            .build()
        try {
            if (notKept) manager.notify(failedId, notice)
            else synchronized(postLock) { id3Posts++; manager.notify(failedId, notice) }
            if (!notKept) ReplyDrafts.setFailedToken(context, token)
        } catch (_: SecurityException) { /* Permission changed. */ }
    }

    /** A "Reply not sent" notice is the one showing on id 3 right now. */
    fun failureNoticeShowing(context: Context): Boolean = currentFailedToken(context) != null

    /** Cancel the message notice (id 3), but only if a showing "Reply not sent" notice belongs to this reply.
     * This removal follows a reply typed into that notice (or a late or repeated result of one), so below
     * API 35 it takes the forced steps of [cancelMessage] that a plain cancellation (chats opened, marked
     * read) must not. */
    fun cancelFor(context: Context, token: String) {
        if (!NoticeReply.ownsShownNotice(currentFailedToken(context), token)) return
        cancelMessage(context, afterReply = true)
        ReplyDrafts.setFailedToken(context, null)
    }
}
