package org.estudely.pathweft

import android.Manifest
import android.content.Intent
import android.os.Build
import android.os.SystemClock
import androidx.test.platform.app.InstrumentationRegistry
import androidx.test.uiautomator.By
import androidx.test.uiautomator.UiDevice
import androidx.test.uiautomator.Until
import org.junit.After
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test

/**
 * D-141: opening a chat on its latest page with the newest message in view marks every incoming
 * ID the node gives for it as read. A made-up page of 100 received texts and a fake retained set
 * exercise the real screen and preferences; disposable emulator only, preferences restored.
 */
class UnreadOpenUiTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val context = instrumentation.targetContext
    private val device = UiDevice.getInstance(instrumentation)
    private val packageName = context.packageName
    private val read = context.getSharedPreferences("chat_read", 0)
    private val anna = "a".repeat(64)
    private val key = ChatKey(anna, false)
    private var savedRead: Map<String, *> = emptyMap<String, Any>()

    @Before fun prepare() {
        if (Build.VERSION.SDK_INT >= 33) {
            instrumentation.uiAutomation.grantRuntimePermission(packageName, Manifest.permission.POST_NOTIFICATIONS)
        }
        Terms.agree(context)
        NodeController.initialize(context)
        PathweftService.stopForGood(context)
        await("stopped") { !PathweftService.active && !NodeController.running }
        await("the own identity") { NodeController.publicIdentity.optString("id").length == 64 }
        savedRead = read.all
        assertTrue(read.edit().clear().commit())
        runCatching { ChatNotifications.cancelMessage(context) }
    }

    @After fun restore() {
        GroupChatActivity.picturePage = null
        val editor = read.edit().clear()
        for ((name, value) in savedRead) when (value) {
            is String -> editor.putString(name, value)
            is Boolean -> editor.putBoolean(name, value)
            is Int -> editor.putInt(name, value)
            is Long -> editor.putLong(name, value)
            is Float -> editor.putFloat(name, value)
            is Set<*> -> editor.putStringSet(name, value.filterIsInstance<String>().toSet())
        }
        editor.commit()
        runCatching { ChatNotifications.cancelMessage(context) }
    }

    private fun await(what: String, seconds: Int = 15, condition: () -> Boolean) {
        val deadline = SystemClock.elapsedRealtime() + seconds * 1000
        while (!condition()) {
            check(SystemClock.elapsedRealtime() < deadline) { "Timed out: $what; ${NodeController.lastMessage}" }
            SystemClock.sleep(100)
        }
    }

    @Test fun openingAChatWith100UnreadTextsMarksAllOfThemRead() {
        val owner = NodeController.publicIdentity.getString("id")
        val ids = (1..100).map { "m$it" }
        val now = System.currentTimeMillis()
        val messages = ids.mapIndexed { index, id ->
            GroupChat.Message(id, anna, now - (100 - index) * 1000L, "Message ${index + 1}", false)
        }
        GroupChatActivity.picturePage = GroupChat.Page(messages, null, peerTakesReplies = "yes", incoming = ids)
        assertTrue(read.edit().putString("owner", owner).commit())
        context.startActivity(Intent(context, GroupChatActivity::class.java)
            .putExtra(GroupChatActivity.EXTRA_CONTACT, anna)
            .putExtra("name", "Anna")
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        check(device.wait(Until.hasObject(By.res(packageName, "group_chat_root")), 15_000)) { "the chat did not open" }
        await("all 100 incoming IDs marked read") {
            ChatInbox.readIds(owner, read.getString("owner", null), read.getString(key.storageKey, null))
                .containsAll(ids)
        }
        assertTrue(GroupChatActivity.picturePage != null)
    }
}
