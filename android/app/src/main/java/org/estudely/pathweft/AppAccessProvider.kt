package org.estudely.pathweft

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.ContentProvider
import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.database.Cursor
import android.net.Uri
import android.os.Binder
import android.os.Bundle
import org.json.JSONObject
import java.util.concurrent.Semaphore
import java.util.concurrent.TimeUnit

/** The only exported app interface. Management lives in the private owner activity. */
class AppAccessProvider : ContentProvider() {
    private val slots = Semaphore(4)

    override fun onCreate() = true

    override fun call(method: String, arg: String?, extras: Bundle?): Bundle {
        if (!slots.tryAcquire()) return result(failure("Pathweft is busy. Try again."))
        return try {
            val context = requireNotNull(context)
            val caller = try {
                installedAppCaller(context, requireNotNull(callingPackage), Binder.getCallingUid())
            } catch (_: Exception) {
                return result(failure("Pathweft could not verify the calling app"))
            }
            val identity = Binder.clearCallingIdentity()
            try {
                require(arg == null) { "Unexpected app request argument" }
                result(dispatch(context, caller, method, extras ?: Bundle.EMPTY))
            } finally {
                Binder.restoreCallingIdentity(identity)
            }
        } catch (error: Exception) {
            result(failure(error.message ?: "App request failed"))
        } finally {
            slots.release()
        }
    }

    private fun dispatch(context: Context, caller: AppCaller, method: String, extras: Bundle): JSONObject {
        @Suppress("DEPRECATION")
        val request = AppAccessProtocol.validateFields(method, extras.keySet()) { extras.get(it) }
        if (method == "request_access" && AppAccess.request(context, caller)) notifyOwner(context, caller)
        if (method == "request_access" || method == "access_status") {
            return AppAccessProtocol.statusResponse(AppAccess.grant(context, caller))
        }
        NodeController.initialize(context)
        val future = if (method == "contacts") NodeController.contactsForApp(caller)
            else NodeController.submitForApp(caller, request)
        return try {
            future.get(6, TimeUnit.SECONDS)
        } catch (_: java.util.concurrent.TimeoutException) {
            future.cancel(false)
            failure("Pathweft app request timed out")
        }
    }

    private fun notifyOwner(context: Context, caller: AppCaller) {
        val manager = context.getSystemService(NotificationManager::class.java)
        if (!manager.areNotificationsEnabled()) return
        manager.createNotificationChannel(NotificationChannel("app_access",
            context.getString(R.string.app_access_title), NotificationManager.IMPORTANCE_DEFAULT))
        val open = PendingIntent.getActivity(context, 2, Intent(context, AppApprovalsActivity::class.java),
            PendingIntent.FLAG_IMMUTABLE)
        val notification = Notification.Builder(context, "app_access")
            .setSmallIcon(R.drawable.ic_pathweft)
            .setContentTitle(context.getString(R.string.app_access_notification))
            .setContentText(caller.packageName)
            .setVisibility(Notification.VISIBILITY_PRIVATE)
            .setContentIntent(open)
            .setAutoCancel(true)
            .build()
        // Notification permission can change while the request is being saved.
        try { manager.notify(2, notification) } catch (_: SecurityException) { }
    }

    private fun result(response: JSONObject) = Bundle().apply { putString("result", response.toString()) }
    private fun failure(message: String) = JSONObject().put("ok", false).put("error", message)

    override fun query(uri: Uri, projection: Array<out String>?, selection: String?,
        selectionArgs: Array<out String>?, sortOrder: String?): Cursor? = unsupported()
    override fun getType(uri: Uri): String? = null
    override fun insert(uri: Uri, values: ContentValues?): Uri? = unsupported()
    override fun delete(uri: Uri, selection: String?, selectionArgs: Array<out String>?): Int = unsupported()
    override fun update(uri: Uri, values: ContentValues?, selection: String?,
        selectionArgs: Array<out String>?): Int = unsupported()
    private fun unsupported(): Nothing = throw UnsupportedOperationException("Use the Pathweft app calls")
}
