package org.estudely.pathweft

import android.Manifest
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Intent
import android.os.Build
import android.os.ParcelFileDescriptor
import android.os.SystemClock
import android.view.accessibility.AccessibilityNodeInfo
import androidx.test.platform.app.InstrumentationRegistry
import androidx.test.uiautomator.By
import androidx.test.uiautomator.BySelector
import androidx.test.uiautomator.UiDevice
import androidx.test.uiautomator.UiObject2
import androidx.test.uiautomator.Until
import org.json.JSONArray
import org.json.JSONObject
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.FixMethodOrder
import org.junit.Test
import org.junit.runners.MethodSorters
import java.io.File
import java.util.UUID
import java.util.concurrent.TimeUnit

/**
 * One chat in the new design (D-56) on a disposable emulator: the top with the name and the path, how far an own
 * message got, what happened to it, the menu, the length counter, the chat while the network is off, and holding a
 * message to copy it (E-75). A second node is not needed: the person is a real identity that is never in reach.
 */
@FixMethodOrder(MethodSorters.NAME_ASCENDING)
class ChatUiTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val context = instrumentation.targetContext
    private val device = UiDevice.getInstance(instrumentation)
    private val packageName = context.packageName
    private val settings = context.getSharedPreferences("node", 0)
    private val names = context.getSharedPreferences("contacts", 0)
    private val folder = File(context.cacheDir, "chat-ui-peer")
    private var savedSettings: String? = null
    private var savedNames: String? = null

    @Before fun prepare() {
        savedSettings = settings.getString("settings", null)
        savedNames = names.getString("names", null)
        val grant = { permission: String -> instrumentation.uiAutomation.grantRuntimePermission(packageName, permission) }
        if (Build.VERSION.SDK_INT >= 33) grant(Manifest.permission.POST_NOTIFICATIONS)
        if (Build.VERSION.SDK_INT >= 37) grant(StartFlow.LOCAL_NETWORK)
        Terms.agree(context)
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

    private fun view(name: String) = find(res(name), "view $name")

    private fun shell(command: String): String =
        ParcelFileDescriptor.AutoCloseInputStream(instrumentation.uiAutomation.executeShellCommand(command))
            .bufferedReader().use { it.readText() }.trim()

    /** A real identity that is never in reach, saved as the contact "Anna". */
    private fun anna(): JSONObject {
        val peer = JSONObject(NativeBridge.call(folder.path, "identity", "{}")).getJSONObject("result")
        val json = JSONObject().put("name", "Android").put("listen", "127.0.0.1:0").put("relay", true)
            .put("contacts", JSONArray().put(peer.getString("public_key"))).put("routes", JSONArray())
        assertTrue(settings.edit().putString("settings", json.toString()).commit())
        assertTrue(names.edit().putString("names", JSONObject().put(peer.getString("public_key"), "Anna").toString()).commit())
        return peer
    }

    private fun startNetwork() {
        context.startForegroundService(Intent(context, PathweftService::class.java))
        await("the network runs") { NodeController.running && PathweftService.active }
    }

    private fun open(extra: String, id: String, name: String, alone: Boolean = false) {
        context.startActivity(Intent(context, GroupChatActivity::class.java).putExtra(extra, id).putExtra("name", name)
            .putExtra("alone", alone).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        find(res("group_chat_root"), "the chat")
    }

    @Test fun a_aPersonalChatShowsThePathAndWhatHappenedToAMessage() {
        val peer = anna()
        startNetwork()
        open(GroupChatActivity.EXTRA_CONTACT, peer.getString("id"), "Anna")
        // The top: the name, and that there is no path; the node may still be looking for her.
        find(By.text("Anna"), "the name")
        find(By.descStartsWith("Anna, no path right now"), "what TalkBack says for the top")
        find(By.text("No messages yet."), "the note of an empty chat")
        // Typed key by key, as a person does: the length that appears after the first key must not take the field's focus.
        view("group_chat_input").click()
        shell("input text Bring%sthe%sbig%storch")
        assertTrue(device.wait(Until.hasObject(res("group_chat_input").text("Bring the big torch")), 5000))
        // Anna has no path (the top said so above), so the message waits on this phone: "waiting", in the attention
        // colour, until there is a path. Nothing else is shown for a queued message while there is no path.
        view("group_chat_send").click()
        assertEquals("Bring the big torch", view("group_chat_row").text)
        assertTrue(view("chat_delivery").text, device.wait(Until.hasObject(res("chat_delivery").textEndsWith(", waiting")), 5000))
        // The text keeps its own width: once it was squeezed to the width of the time below it and cut after one line.
        assertTrue("the text of the message is drawn whole",
            view("group_chat_row").visibleBounds.width() > view("chat_delivery").visibleBounds.width())
        // A tap opens what happened to it, another one closes it.
        view("group_chat_row").click()
        view("chat_trace")
        find(By.text("Waits on this phone for a path to Anna"), "what happened: it waits")
        find(By.textStartsWith("Sealed "), "when it was sealed")
        assertTrue(device.hasObject(By.textContains("It goes out by itself as soon as there is a path.")))
        view("group_chat_row").click()
        assertTrue(device.wait(Until.gone(res("chat_trace")), 5000))
        // Delete chat is in the menu; Back closes the menu.
        view("chat_menu").click()
        view("chat_delete")
        device.pressBack()
        assertTrue(device.wait(Until.gone(res("chat_delete")), 5000))
        // The length counter counts bytes.
        view("group_chat_input").text = "héllo"
        assertTrue(device.wait(Until.hasObject(res("chat_count").text("6 / 512 bytes")), 5000))
        // No group things in a personal chat.
        assertFalse(device.hasObject(res("group_chat_retract")))
    }

    @Test fun b_aGroupChatHasRetractInWhatHappenedAndItsDetailsInTheMenu() {
        anna()
        startNetwork()
        val name = "Chat test " + UUID.randomUUID().toString().take(6)
        val made = NodeController.submit("group_create", JSONObject().put("name", name).put("channel", AppAccessProtocol.CHAT_CHANNEL))
            .get(10, TimeUnit.SECONDS)
        assertTrue(made.toString(), made.optBoolean("ok"))
        val group = made.getJSONObject("result").getString("group")
        try {
            open(GroupDetailActivity.EXTRA_GROUP, group, name, alone = true)
            find(By.descStartsWith(name), "what TalkBack says for the top")
            find(By.textStartsWith("You are the only member."), "the note of a group without other members")
            view("group_chat_input").text = "Hello group"
            view("group_chat_send").click()
            assertEquals("Hello group", view("group_chat_row").text)
            assertTrue(view("chat_delivery").text, view("chat_delivery").text.endsWith(", saved here only"))
            // Holding a message in a group offers Copy as well (E-75); Back closes the menu.
            view("group_chat_row").longClick()
            view("chat_copy")
            assertFalse(device.hasObject(res("chat_report")))
            device.pressBack()
            assertTrue(device.wait(Until.gone(res("chat_copy")), 5000))
            view("group_chat_row").click()
            find(By.textContains("Saved here only. Nobody else was in the group when it was sent."), "what happened to it")
            // Retract asks first; Cancel keeps the message.
            view("group_chat_retract").click()
            find(By.res("android", "button2"), "Cancel").click()
            assertEquals("Hello group", view("group_chat_row").text)
            view("chat_menu").click()
            view("chat_group_details").click()
            find(res("group_detail_root"), "the details of the group")
        } finally {
            NodeController.submit("group_forget", JSONObject().put("group", group)).get(10, TimeUnit.SECONDS)
        }
    }

    /** What is on the clipboard now; the test runs in the app's own process, which is in front, so it may read it. */
    private fun clipboard(): String? {
        var text: String? = null
        instrumentation.runOnMainSync {
            text = context.getSystemService(ClipboardManager::class.java).primaryClip?.takeIf { it.itemCount > 0 }?.getItemAt(0)?.text?.toString()
        }
        return text
    }

    @Test fun d_holdingAMessageCopiesItsText() {
        val peer = anna()
        startNetwork()
        instrumentation.runOnMainSync {
            context.getSystemService(ClipboardManager::class.java).setPrimaryClip(ClipData.newPlainText("test", "nothing yet"))
        }
        open(GroupChatActivity.EXTRA_CONTACT, peer.getString("id"), "Anna")
        view("group_chat_input").text = "Meet at the north gate"
        view("group_chat_send").click()
        assertTrue(device.wait(Until.hasObject(res("group_chat_row").text("Meet at the north gate")), 5000))
        // TalkBack names the long press by its menu: "Double-tap and hold to show message options".
        val row = instrumentation.uiAutomation.rootInActiveWindow
            .findAccessibilityNodeInfosByViewId("$packageName:id/group_chat_row").single()
        val action = row.parent.actionList.single { it.id == AccessibilityNodeInfo.ACTION_LONG_CLICK }
        assertEquals("Show message options", action.label)
        // Holding an own message offers Copy and no Report; Back closes the menu without copying anything.
        view("group_chat_row").longClick()
        view("chat_copy")
        assertFalse(device.hasObject(res("chat_report")))
        device.pressBack()
        assertTrue(device.wait(Until.gone(res("chat_copy")), 5000))
        find(res("group_chat_root"), "still the chat")
        await("the clipboard is as it was", 5) { clipboard() == "nothing yet" }
        // Copy puts only the text on the clipboard: not the name, the time or how far it got.
        view("group_chat_row").longClick()
        view("chat_copy").click()
        assertTrue(device.wait(Until.gone(res("chat_copy")), 5000))
        await("the text is on the clipboard", 10) { clipboard() == "Meet at the north gate" }
    }

    @Test fun e_aRetractedMessageHasNothingToHold() {
        anna()
        startNetwork()
        val name = "Copy test " + UUID.randomUUID().toString().take(6)
        val made = NodeController.submit("group_create", JSONObject().put("name", name).put("channel", AppAccessProtocol.CHAT_CHANNEL))
            .get(10, TimeUnit.SECONDS)
        assertTrue(made.toString(), made.optBoolean("ok"))
        val group = made.getJSONObject("result").getString("group")
        try {
            open(GroupDetailActivity.EXTRA_GROUP, group, name, alone = true)
            view("group_chat_input").text = "Gone in a moment"
            view("group_chat_send").click()
            assertTrue(device.wait(Until.hasObject(res("group_chat_row").text("Gone in a moment")), 5000))
            view("group_chat_row").longClick()
            view("chat_copy")
            device.pressBack()
            assertTrue(device.wait(Until.gone(res("chat_copy")), 5000))
            // Retracted, it has no text to copy and nothing to report: holding it opens nothing.
            view("group_chat_row").click()
            view("group_chat_retract").click()
            find(By.res("android", "button1"), "Retract").click()
            assertTrue(device.wait(Until.hasObject(res("group_chat_row").text(context.getString(R.string.group_chat_retracted))), 5000))
            assertFalse(view("group_chat_row").parent.isLongClickable)
            view("group_chat_row").longClick()
            assertFalse(device.wait(Until.hasObject(res("chat_copy")), 2000))
            find(res("group_chat_root"), "still the chat")
        } finally {
            NodeController.submit("group_forget", JSONObject().put("group", group)).get(10, TimeUnit.SECONDS)
        }
    }

    /** D-96: a reply that could not be sent is kept for its chat and waits in the empty write box. */
    @Test fun f_keptReplyTextWaitsInTheWriteBox() {
        val peer = anna()
        await("the own identity") { NodeController.publicIdentity.optString("id").length == 64 }
        val owner = NodeController.publicIdentity.getString("id")
        val key = ChatKey(peer.getString("id"), false)
        assertTrue(ReplyDrafts.put(context, owner, key, "Kept reply text") is NoticeReply.KeepResult.Kept)
        try {
            open(GroupChatActivity.EXTRA_CONTACT, peer.getString("id"), "Anna")
            assertTrue(device.wait(Until.hasObject(res("group_chat_input").text("Kept reply text")), 10_000))
            assertTrue("shown, so removed", ReplyDrafts.take(context, owner, key).isEmpty())
        } finally {
            ReplyDrafts.remove(context, key)
        }
    }

    /** D-96 (item 4): a kept text seeded while the chat is already open fills the empty box on the next read. */
    @Test fun g_keptReplyTextSeededWhileOpenFillsTheBox() {
        val peer = anna()
        startNetwork()
        open(GroupChatActivity.EXTRA_CONTACT, peer.getString("id"), "Anna")
        await("the own identity") { NodeController.publicIdentity.optString("id").length == 64 }
        val owner = NodeController.publicIdentity.getString("id")
        val key = ChatKey(peer.getString("id"), false)
        try {
            assertTrue(ReplyDrafts.put(context, owner, key, "Seeded while open") is NoticeReply.KeepResult.Kept)
            assertTrue(device.wait(Until.hasObject(res("group_chat_input").text("Seeded while open")), 15_000))
            assertTrue("shown, so removed", ReplyDrafts.take(context, owner, key).isEmpty())
        } finally {
            ReplyDrafts.remove(context, key)
        }
    }

    @Test fun c_withTheNetworkOffTheChatSaysSo() {
        val peer = anna()
        open(GroupChatActivity.EXTRA_CONTACT, peer.getString("id"), "Anna")
        find(By.text("Pathweft is off"), "the line below the name")
        find(By.desc("Anna. Pathweft is off"), "what TalkBack says for the top")
        assertTrue(device.wait(Until.hasObject(res("group_chat_status").textContains("Start the network first")), 10_000))
        assertFalse(view("group_chat_send").isEnabled)
    }
}
