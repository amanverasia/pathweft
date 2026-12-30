package org.estudely.pathweft

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.content.Context
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test

/**
 * D-140: the Ask-to-chat notice is silent, carries no name, posts even when Nearby channel
 * notifications are off, at most once every 10 minutes, and goes away when nothing waits.
 * Disposable emulator only; restores nearby preferences afterwards.
 */
class NearbyAskNoticeTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val context: Context = instrumentation.targetContext
    private val manager get() = context.getSystemService(NotificationManager::class.java)!!
    private val prefs get() = context.getSharedPreferences("nearby", 0)

    @Before fun prepare() {
        if (android.os.Build.VERSION.SDK_INT >= 33) {
            runCatching {
                instrumentation.uiAutomation.executeShellCommand(
                    "pm grant ${context.packageName} android.permission.POST_NOTIFICATIONS")
            }
        }
        NearbyAskNotify.clear(context)
        NearbyAskNotify.reviewOpen = false
        prefs.edit().putBoolean("on", true).putBoolean("notifications", false)
            .putLong("last_ask_notified", 0).commit()
    }

    @After fun restore() {
        NearbyAskNotify.clear(context)
        NearbyAskNotify.reviewOpen = false
        prefs.edit().putBoolean("on", true).putBoolean("notifications", false)
            .putLong("last_ask_notified", 0).commit()
    }

    private fun activeNotice(): Notification? =
        manager.activeNotifications.firstOrNull { it.id == NearbyAskNotify.ID }?.notification

    @Test fun silentNoticeWithoutNamePostsWhenChannelNotificationsAreOffAtMostEveryTenMinutes() {
        assertFalse(NearbyPrefs.notificationsOn(context))
        val t0 = 1_000_000L
        NearbyAskNotify.maybePost(context, waiting = 1, asksAllowed = true, nowMs = t0)
        val posted = activeNotice()
        assertNotNull("the notice must post even when Nearby notifications are off", posted)
        assertEquals(context.getString(R.string.nearby_ask_notification_title),
            posted!!.extras.getCharSequence(Notification.EXTRA_TITLE)?.toString())
        assertEquals("Someone nearby asks to chat",
            posted.extras.getCharSequence(Notification.EXTRA_TITLE)?.toString())
        assertNotNull(posted.extras.getCharSequence(Notification.EXTRA_TEXT)?.toString()?.let { text ->
            assertTrue("the notice carries no message text", text.isEmpty())
            null
        })
        // The only extra is the review action, never a name, author or id.
        for (key in posted.extras.keySet()) {
            val value = posted.extras.get(key)?.toString().orEmpty()
            assertFalse("the notice carries a name: $key=$value", key.contains("name", ignoreCase = true))
            assertFalse("the notice carries an author: $key=$value", value.contains("author", ignoreCase = true))
        }
        // Silent: a low channel with no sound and no vibration, and the builder itself is silent.
        val channel = manager.getNotificationChannel(NearbyAskNotify.CHANNEL)
        assertNotNull(channel)
        assertTrue(channel!!.importance <= NotificationManager.IMPORTANCE_LOW)
        assertNull(channel.sound)
        assertNull(channel.vibrationPattern)
        assertTrue((posted.flags and Notification.FLAG_ONLY_ALERT_ONCE) != 0)
        assertTrue(posted.sound == null)
        assertTrue(posted.vibrate == null)

        // At most one every 10 minutes.
        assertEquals(t0, NearbyPrefs.lastAskNotifiedMs(context))
        NearbyAskNotify.maybePost(context, waiting = 1, asksAllowed = true, nowMs = t0 + 599_999)
        assertEquals(t0, NearbyPrefs.lastAskNotifiedMs(context))
        NearbyAskNotify.maybePost(context, waiting = 1, asksAllowed = true, nowMs = t0 + 600_000)
        assertEquals(t0 + 600_000, NearbyPrefs.lastAskNotifiedMs(context))

        // With nothing waiting (answered or ended), the notice is removed.
        NearbyAskNotify.maybePost(context, waiting = 0, asksAllowed = true, nowMs = t0 + 600_001)
        assertNull(activeNotice())
    }
}
