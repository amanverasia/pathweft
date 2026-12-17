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

    fun clear(context: Context, invitation: Boolean) {
        context.getSystemService(NotificationManager::class.java).cancel(if (invitation) INVITES else MESSAGES)
    }

    fun post(context: Context, invitation: Boolean) {
        if (Build.VERSION.SDK_INT >= 33 &&
            context.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED) return
        val manager = context.getSystemService(NotificationManager::class.java)
        if (!manager.areNotificationsEnabled()) return
        val id = if (invitation) INVITES else MESSAGES
        val channel = if (invitation) "chat_invitations" else "chat_messages"
        val category = if (invitation) R.string.inbox_invites else R.string.inbox_messages
        manager.createNotificationChannel(NotificationChannel(channel, context.getString(category),
            NotificationManager.IMPORTANCE_DEFAULT))
        val target = if (invitation) GroupsActivity::class.java else InboxActivity::class.java
        // An invitation opens its review at once when it is the only one waiting, as from Chats.
        val intent = Intent(context, target).apply { if (invitation) putExtra(GroupsActivity.EXTRA_REVIEW, true) }
        val open = PendingIntent.getActivity(context, id, intent, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
        val notification = Notification.Builder(context, channel)
            .setSmallIcon(R.drawable.ic_pathweft)
            .setContentTitle(context.getString(if (invitation) R.string.inbox_new_invite else R.string.inbox_new_message))
            .setContentText(context.getString(if (invitation) R.string.inbox_review_invite else R.string.inbox_open))
            .setVisibility(Notification.VISIBILITY_SECRET)
            .setContentIntent(open)
            .setAutoCancel(true)
            .build()
        try { manager.notify(id, notification) } catch (_: SecurityException) { /* Permission changed. */ }
    }
}
