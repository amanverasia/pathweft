package org.estudely.pathweft

import android.Manifest
import android.content.Intent
import android.os.Build
import android.os.SystemClock
import androidx.test.platform.app.InstrumentationRegistry
import androidx.test.uiautomator.By
import androidx.test.uiautomator.BySelector
import androidx.test.uiautomator.UiDevice
import androidx.test.uiautomator.UiObject2
import androidx.test.uiautomator.UiScrollable
import androidx.test.uiautomator.UiSelector
import androidx.test.uiautomator.Until
import org.json.JSONArray
import org.json.JSONObject
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.FixMethodOrder
import org.junit.Test
import org.junit.runners.MethodSorters
import java.io.File
import java.util.UUID
import java.util.concurrent.TimeUnit

/**
 * The Chats place of the new design (D-56) on a disposable emulator: the way to the switch while off, a chat with
 * someone out of reach and what it says about the waiting message, a new group from Chats, and "New chat".
 */
@FixMethodOrder(MethodSorters.NAME_ASCENDING)
class ChatsUiTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val context = instrumentation.targetContext
    private val device = UiDevice.getInstance(instrumentation)
    private val packageName = context.packageName
    private val settings = context.getSharedPreferences("node", 0)
    private val names = context.getSharedPreferences("contacts", 0)
    private var savedSettings: String? = null
    private var savedNames: String? = null
    private val folder = File(context.cacheDir, "chats-contact")

    @Before fun prepare() {
        savedSettings = settings.getString("settings", null)
        savedNames = names.getString("names", null)
        val grant = { permission: String -> instrumentation.uiAutomation.grantRuntimePermission(packageName, permission) }
        if (Build.VERSION.SDK_INT >= 33) grant(Manifest.permission.POST_NOTIFICATIONS)
        if (Build.VERSION.SDK_INT >= 37) grant(StartFlow.LOCAL_NETWORK)
        if (Build.VERSION.SDK_INT >= 31) listOf(BlePermissions.CONNECT, BlePermissions.ADVERTISE, BlePermissions.SCAN).forEach(grant)
        Terms.agree(context)
        Guide.markSeen(context)
        NodeController.initialize(context)
        stopEverything()
    }

    @After fun restore() {
        stopEverything()
        settings.edit().apply { savedSettings?.let { putString("settings", it) } ?: remove("settings") }.commit()
        names.edit().apply { savedNames?.let { putString("names", it) } ?: remove("names") }.commit()
        folder.deleteRecursively()
    }

    private fun stopEverything() {
        PathweftService.stopForGood(context)
        await("stopped") { !PathweftService.active && !NodeController.running }
    }

    private fun await(what: String, seconds: Int = 15, condition: () -> Boolean) {
        val deadline = SystemClock.elapsedRealtime() + seconds * 1000
        while (!condition()) {
            check(SystemClock.elapsedRealtime() < deadline) { "Timed out: $what; ${NodeController.lastMessage}" }
            SystemClock.sleep(100)
        }
    }

    private fun res(name: String): BySelector = By.res(packageName, name)

    private fun find(selector: BySelector, what: String): UiObject2 =
        device.wait(Until.findObject(selector), 10_000) ?: error("Missing $what")

    /** A row of the list, found by the start of what TalkBack says for it, scrolled to if needed. */
    private fun row(start: String): UiObject2 {
        val selector = res("inbox_row").descStartsWith(start)
        if (!device.wait(Until.hasObject(selector), 3000) && device.hasObject(By.scrollable(true))) {
            UiScrollable(UiSelector().scrollable(true))
                .scrollIntoView(UiSelector().resourceId("$packageName:id/inbox_row").descriptionStartsWith(start))
        }
        return find(selector, "the row of $start")
    }

    private fun submit(operation: String, payload: JSONObject = JSONObject()): JSONObject =
        NodeController.submit(operation, payload).get(10, TimeUnit.SECONDS)

    /** A real identity that is never in reach, saved as the contact "Anna". Returns its node ID. */
    private fun anna(): String {
        val peer = JSONObject(NativeBridge.call(folder.path, "identity", "{}")).getJSONObject("result")
        val json = JSONObject().put("name", "Android").put("listen", "127.0.0.1:0").put("relay", true)
            .put("contacts", JSONArray().put(peer.getString("public_key"))).put("routes", JSONArray())
        assertTrue(settings.edit().putString("settings", json.toString()).commit())
        assertTrue(names.edit().putString("names", JSONObject().put(peer.getString("public_key"), "Anna").toString()).commit())
        return peer.getString("id")
    }

    /** From a screen in front, as Android allows a foreground service only then. */
    private fun startNetwork() {
        context.startForegroundService(Intent(context, PathweftService::class.java))
        await("the network runs") { NodeController.running && PathweftService.active }
    }

    private fun openNetwork() {
        context.startActivity(Intent(context, MainActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        find(res("network_switch"), "the Network screen")
    }

    private fun openChats() {
        openNetwork()
        toChats()
    }

    private fun toChats() {
        find(res("nav_chats"), "Chats").click()
        find(res("inbox_root"), "the Chats place")
    }

    /** Whatever failed, no group of this name stays behind. */
    private fun forgetGroupsNamed(name: String) {
        if (!NodeController.running) return
        val rows = runCatching { submit("groups_overview").getJSONObject("result").getJSONArray("groups") }.getOrNull() ?: return
        for (index in 0 until rows.length()) {
            val row = rows.getJSONObject(index)
            if (row.optString("name") == name) submit("group_forget", JSONObject().put("group", row.getString("group")))
        }
    }

    @Test fun a_whileOffChatsLeadsToTheSwitch() {
        openChats()
        find(By.text("Pathweft is off. Your chats show here when it is on."), "the sentence")
        assertFalse("no group functions without the node", device.hasObject(res("inbox_groups")))
        find(By.text("Open Network"), "the way to the switch").click()
        find(res("network_switch"), "the Network screen")
    }

    @Test fun b_aMessageToSomeoneOutOfReachWaits() {
        val anna = anna()
        openNetwork()
        startNetwork()
        // Queued before Chats opens, so that the list's first read has it: a queued message raises no event, and
        // the next full read would come only 15 s later.
        val text = "Waiting " + UUID.randomUUID().toString().take(6)
        val queued = submit("queue", JSONObject().put("to", anna).put("message", text).put("ttl_ms", 3_600_000))
        assertTrue(queued.toString(), queued.optBoolean("ok"))
        try {
            toChats()
            val row = row("Anna")
            assertTrue(row.contentDescription, row.contentDescription.contains("You: $text"))
            // Anna is never in reach: an empty ring, and the message waits on this phone.
            assertTrue(device.wait(Until.hasObject(res("inbox_row").descStartsWith("Anna, no path right now")), 10_000))
            assertEquals("Waiting", find(res("inbox_state").text("Waiting"), "the state of the message").text)
            row("Anna").click()
            find(res("group_chat_root"), "the chat with Anna")
            device.pressBack()
            find(res("inbox_root"), "back on Chats")
        } finally {
            submit("personal_forget", JSONObject().put("contact", anna))
        }
    }

    @Test fun c_aNewGroupFromChatsOpensItsPageAndJoinsTheList() {
        val name = "Chats " + UUID.randomUUID().toString().take(6)
        try {
            openChats()
            startNetwork()
            find(res("inbox_new_group"), "New group").click()
            find(res("group_name"), "the name").text = name
            find(By.res("android", "button1"), "Create").click()
            assertTrue(device.wait(Until.hasObject(res("group_detail_summary").text(name)), 10_000))
            find(res("group_chat_open"), "Open chat")
            find(res("group_invite_contact"), "Invite a person")
            // This phone is the only member, listed first, and without a dot: it is no path to anyone.
            assertTrue(device.wait(Until.hasObject(res("group_member_row").descStartsWith("You. Admin. This phone.")), 5000))
            device.pressBack()
            val row = row(name)
            assertTrue(row.contentDescription, row.contentDescription.startsWith("$name, group"))
            row.click()
            find(res("group_chat_root"), "the group's chat")
            device.pressBack()
            find(res("inbox_root"), "back on Chats")
        } finally {
            forgetGroupsNamed(name)
        }
    }

    @Test fun d_newChatListsThePeople() {
        anna()
        openChats()
        startNetwork()
        find(res("inbox_new_chat"), "New chat").click()
        find(By.text("Write to"), "the list of people")
        // The name and the short ID, so that two people with the same name stay apart.
        find(By.textStartsWith("Anna · "), "Anna in the list").click()
        find(res("group_chat_root"), "the chat with Anna")
        device.pressBack()
        find(res("inbox_root"), "back on Chats")
    }
}
