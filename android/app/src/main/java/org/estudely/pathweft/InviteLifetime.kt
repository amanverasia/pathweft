package org.estudely.pathweft

import android.app.Activity
import android.content.ClipData
import android.content.ClipboardManager
import android.os.Build
import android.os.PersistableBundle
import org.json.JSONObject
import java.security.MessageDigest
import java.util.UUID

internal fun JSONObject.inviteActive(status: JSONObject, now: Long): Boolean {
    val id = optString("id")
    val expires = optLong("expires")
    return id.isNotEmpty() && now < expires && status.rows("invites").any {
        it.optString("id") == id && it.optLong("expires") == expires
    }
}

// Keep only a fingerprint and a per-copy marker after leaving the share screen.
internal class InviteCopy(val id: String, val expires: Long, text: String) {
    val marker = UUID.randomUUID().toString()
    private val fingerprint = digest(text)
    private fun digest(value: String) = MessageDigest.getInstance("SHA-256").digest(value.toByteArray())
    fun matches(tag: String?, value: String?) =
        marker == tag && value != null && fingerprint.contentEquals(digest(value))
}

internal object InviteClipboard {
    private const val MARKER = "org.estudely.pathweft.inviteCopy"
    private var current: InviteCopy? = null
    private var pending = false

    fun copy(activity: Activity, invite: JSONObject) {
        val text = invite.getString("text")
        val copy = InviteCopy(invite.getString("id"), invite.getLong("expires"), text)
        val clip = ClipData.newPlainText(activity.getString(R.string.internet_create), text)
        clip.description.extras = PersistableBundle().apply {
            putString(MARKER, copy.marker)
            putBoolean("android.content.extra.IS_SENSITIVE", true)
        }
        activity.getSystemService(ClipboardManager::class.java).setPrimaryClip(clip)
        current = copy
        pending = false
    }

    fun revoked(activity: Activity, id: String) {
        if (current?.id != id) return
        pending = true
        expire(activity)
    }

    fun expire(activity: Activity) {
        val copy = current ?: return
        if (!pending && System.currentTimeMillis() / 1000 < copy.expires) return
        if (!activity.hasWindowFocus()) return
        val clipboard = activity.getSystemService(ClipboardManager::class.java)
        try {
            // Check the description first to avoid reading a replacement clip.
            if (clipboard.primaryClipDescription?.extras?.getString(MARKER) != copy.marker) {
                current = null
                return
            }
            val clip = clipboard.primaryClip ?: return
            if (clip.itemCount == 1 && copy.matches(clip.description.extras?.getString(MARKER),
                    clip.getItemAt(0).text?.toString())) {
                if (Build.VERSION.SDK_INT >= 28) clipboard.clearPrimaryClip()
                else clipboard.setPrimaryClip(ClipData.newPlainText("", ""))
            }
            current = null
        } catch (_: SecurityException) {
            // Focus may have moved while checking. Try again when focused.
        }
    }
}
