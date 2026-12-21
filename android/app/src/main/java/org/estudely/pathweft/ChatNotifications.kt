package org.estudely.pathweft

import android.Manifest
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build

/** No message text, names, group IDs or contact IDs in the notification or launch intent. */
internal object ChatNotifications {
    private const val MESSAGES = 3
    private const val INVITES = 4
    @Volatile var focused: ChatKey? = null

    private fun discard(context: Context) {
        context.getSharedPreferences("chat_read", 0).edit().remove(MessageNotice.PREF).apply()
    }

    fun clear(context: Context, invitation: Boolean) {
        if (!invitation) discard(context)
        context.getSystemService(NotificationManager::class.java).cancel(if (invitation) INVITES else MESSAGES)
    }

    const val PRIVATE_VISIBILITY = Notification.VISIBILITY_SECRET
    val requestTitle = R.string.internet_notice
    val requestBody = R.string.internet_review_notice

    fun request(context: Context) = post(context, invitation = false, request = true)

    // An action is optional. Failure to save its snapshot must never suppress the alert.
    fun postMessage(save: () -> String?, discard: () -> Unit, notify: (String?) -> Unit) {
        val token = runCatching { save() }.getOrNull()
        if (token == null) runCatching { discard() }
        notify(token)
    }

    fun post(context: Context, invitation: Boolean, request: Boolean = false, save: (() -> String?)? = null) {
        if (Build.VERSION.SDK_INT >= 33 &&
            context.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED) return
        val manager = context.getSystemService(NotificationManager::class.java)
        if (!manager.areNotificationsEnabled()) return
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
        fun notify(token: String?) {
            if (token != null) {
                val read = Intent(context, MarkReadReceiver::class.java).setAction(token)
                val action = PendingIntent.getBroadcast(context, id, read, PendingIntent.FLAG_IMMUTABLE)
                builder.addAction(Notification.Action.Builder(null, context.getString(R.string.inbox_mark_read), action).build())
            }
            try { manager.notify(id, builder.build()) } catch (_: SecurityException) { /* Permission changed. */ }
        }
        if (id == MESSAGES) postMessage({ save?.invoke() }, { discard(context) }, ::notify)
        else notify(null)
    }
}
