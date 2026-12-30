package org.estudely.pathweft

import android.Manifest
import android.app.Instrumentation
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Intent
import android.content.ActivityNotFoundException
import android.content.IntentFilter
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
import java.util.concurrent.CountDownLatch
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
        // E-98: the length counter appears from 400 bytes and counts UTF-8 bytes.
        view("group_chat_input").text = "é".repeat(200)
        assertTrue(device.wait(Until.hasObject(res("chat_count").text("400 / 4000 bytes")), 5000))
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

    /** D-99: Mute in the chat's menu, Unmute after, the bell in Chats, survival of a restart, and Delete chat. */
    @Test fun h_muteUnmuteBellRestartAndDelete() {
        val peer = anna()
        startNetwork()
        await("the own identity") { NodeController.publicIdentity.optString("id").length == 64 }
        val owner = NodeController.publicIdentity.getString("id")
        val key = ChatKey(peer.getString("id"), false)
        try {
            open(GroupChatActivity.EXTRA_CONTACT, peer.getString("id"), "Anna")
            view("group_chat_input").text = "Mute test hello"
            view("group_chat_send").click()
            assertTrue(device.wait(Until.hasObject(res("group_chat_row").text("Mute test hello")), 5000))
            // Mute is the first entry of the menu; the menu that follows says Unmute.
            view("chat_menu").click()
            assertEquals("Mute", view("chat_mute").text)
            view("chat_mute").click()
            assertTrue(device.wait(Until.gone(res("chat_mute")), 5000))
            await("the mute is saved") { MutedChatsStore.isMuted(context, owner, key) }
            view("chat_menu").click()
            assertEquals("Unmute", view("chat_mute").text)
            device.pressBack()
            assertTrue(device.wait(Until.gone(res("chat_mute")), 5000))
            // In Chats the row says muted to TalkBack (the bell is drawn on its name) and still opens the chat.
            openChatsList()
            assertTrue(device.wait(Until.hasObject(res("inbox_row").descContains("Anna, muted")), 10_000))
            find(res("inbox_row").descContains("Anna, muted"), "the muted row").click()
            find(res("group_chat_root"), "the chat from the muted row")
            // Unmute: the menu says Mute again, and the row no longer says muted.
            view("chat_menu").click()
            view("chat_mute").click()
            assertTrue(device.wait(Until.gone(res("chat_mute")), 5000))
            await("the mute is gone") { !MutedChatsStore.isMuted(context, owner, key) }
            view("chat_menu").click()
            assertEquals("Mute", view("chat_mute").text)
            device.pressBack()
            assertTrue(device.wait(Until.gone(res("chat_mute")), 5000))
            // Mute again and restart the network: the committed mute survives (a process restart cannot be
            // used here — this test runs in the app's own process — so the service stop and start is the
            // restart). SharedPreferences are cached per process, so reading the store back would prove
            // nothing: the mute must be in the preference file on disk itself.
            view("chat_menu").click()
            view("chat_mute").click()
            await("muted again") { MutedChatsStore.isMuted(context, owner, key) }
            val mutesFile = File(context.applicationInfo.dataDir, "shared_prefs/chat_mutes.xml")
            await("the mute is in its preference file on disk") {
                runCatching { mutesFile.readText().contains(key.storageKey) }.getOrDefault(false)
            }
            stopEverything()
            startNetwork()
            openChatsList()
            assertTrue(device.wait(Until.hasObject(res("inbox_row").descContains("Anna, muted")), 10_000))
            open(GroupChatActivity.EXTRA_CONTACT, peer.getString("id"), "Anna")
            // Delete chat takes the mute with it: the same person, opened again, starts unmuted.
            view("chat_menu").click()
            view("chat_delete").click()
            find(By.res("android", "button1"), "Delete chat").click()
            assertTrue(device.wait(Until.gone(res("group_chat_root")), 10_000))
            await("the mute went with the deleted chat") { !MutedChatsStore.isMuted(context, owner, key) }
            open(GroupChatActivity.EXTRA_CONTACT, peer.getString("id"), "Anna")
            view("chat_menu").click()
            assertEquals("Mute", view("chat_mute").text)
            device.pressBack()
            assertTrue(device.wait(Until.gone(res("chat_mute")), 5000))
        } finally {
            runCatching { MutedChatsStore.remove(context, key) }
            runCatching { NodeController.submit("personal_forget", JSONObject().put("contact", key.id)).get(10, TimeUnit.SECONDS) }
        }
    }

    /** D-99 (M1): with a short name the bell sits right after the name, not at the far end of the column. */
    @Test fun i_theMutedBellFollowsAShortName() {
        var nameRight = -1
        var columnRight = -1
        var bellDrawn = false
        instrumentation.runOnMainSync {
            val actions = object : ChatsActions {
                override fun open(chat: ChatKey, name: String) {}
                override fun run(action: ChatAction) {}
                override fun newGroup() {}
                override fun joinGroup() {}
            }
            val row = ChatRow(context, Look(context), actions)
            row.bind(ChatsItem.Chat(
                key = "chat:test", chat = ChatKey("a".repeat(64), false), name = "Anna",
                preview = "Hello", time = "12:00", state = null, stateInk = Ink.SOFT,
                unread = "2", fresh = false, muted = true, dots = Dots.None,
                description = "Anna, muted. Hello."))
            val width = (400 * context.resources.displayMetrics.density).toInt()
            row.measure(
                android.view.View.MeasureSpec.makeMeasureSpec(width, android.view.View.MeasureSpec.EXACTLY),
                android.view.View.MeasureSpec.makeMeasureSpec(0, android.view.View.MeasureSpec.UNSPECIFIED))
            row.layout(0, 0, row.measuredWidth, row.measuredHeight)
            val column = row.getChildAt(1) as android.view.ViewGroup
            val name = column.getChildAt(0) as android.widget.TextView
            nameRight = name.right // within the column: the name view's right edge
            columnRight = column.width
            bellDrawn = name.compoundDrawablesRelative[2] != null
        }
        assertTrue("the bell is drawn", bellDrawn)
        // A short name's view (text and bell) ends well short of the column's right edge.
        assertTrue("name ends at $nameRight of $columnRight", nameRight in 1 until columnRight * 2 / 3)
    }

    /** The Chats place, as ChatsUiTest opens it. */
    private fun openChatsList() {
        Guide.markSeen(context)
        context.startActivity(Intent(context, MainActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        find(res("network_switch"), "the Network screen")
        find(res("nav_chats"), "Chats").click()
        find(res("inbox_root"), "the Chats place")
    }

    /** Send [text] as an own message in the chat that is open. */
    private fun sendOwn(text: String) {
        view("group_chat_input").text = text
        view("group_chat_send").click()
        assertTrue(device.wait(Until.hasObject(res("group_chat_row").text(text)), 10_000))
    }

    /** A point at [fx] across and [fy] down the row showing [text] (the row is picked by its text). */
    private fun rowPoint(text: String, fx: Double, fy: Double = 0.5): Pair<Int, Int> {
        val bounds = find(res("group_chat_row").text(text), "the row $text").visibleBounds
        return (bounds.left + bounds.width() * fx).toInt() to (bounds.top + bounds.height() * fy).toInt()
    }

    private fun tapText(text: String, fx: Double, fy: Double = 0.5) {
        val (x, y) = rowPoint(text, fx, fy)
        device.click(x, y)
    }

    private fun dialogButton(which: String, label: String): UiObject2 = find(By.res("android", which), label)

    /** Design B: tap a link, read the whole host, Cancel; a second tap opens no second sheet. */
    @Test fun j_tappingALinkShowsTheWholeHostAndCancel() {
        val peer = anna()
        startNetwork()
        open(GroupChatActivity.EXTRA_CONTACT, peer.getString("id"), "Anna")
        val url = "https://accounts.example.com/login?next=home"
        sendOwn(url)
        // The same coordinates twice, taken once: the second tap lands on the sheet that the
        // first opened (its guard ignores Open and outside touches for 500 ms).
        val (tapX, tapY) = rowPoint(url, 0.5, 0.25)
        device.click(tapX, tapY)
        device.click(tapX, tapY)
        assertEquals("Open this link?", find(By.text("Open this link?"), "the sheet title").text)
        assertEquals("accounts.example.com", view("link_host").text)
        assertEquals(url, view("link_address").text)
        assertEquals("Full address", find(By.text("Full address"), "the address label").text)
        assertFalse("no warning for https", device.hasObject(res("link_warning")))
        assertTrue(device.findObjects(res("link_host")).size <= 1)
        dialogButton("button2", "Cancel").click()
        assertTrue(device.wait(Until.gone(res("link_host")), 5000))
        // No second sheet was stacked behind the first, and the tap left the chat itself alone.
        assertFalse(device.hasObject(res("link_host")))
        assertFalse(device.hasObject(res("chat_trace")))
        find(res("group_chat_root"), "still the chat")
    }

    /** Design B: Copy link puts exactly the opened address on the clipboard; http and xn-- warn. */
    @Test fun k_copyLinkAndTheHttpAndEncodedWarnings() {
        val peer = anna()
        startNetwork()
        open(GroupChatActivity.EXTRA_CONTACT, peer.getString("id"), "Anna")
        val url = "http://xn--bcher-kva.example/path"
        sendOwn(url)
        tapText(url, 0.5, 0.25)
        assertEquals("xn--bcher-kva.example", view("link_host").text)
        val warning = view("link_warning").text.orEmpty()
        assertTrue(warning, warning.contains(context.getString(R.string.link_http)))
        assertTrue(warning, warning.contains(context.getString(R.string.link_encoded)))
        assertTrue(warning, warning.contains("This link is not encrypted."))
        assertTrue(warning, warning.contains("encoded letters"))
        dialogButton("button3", "Copy link").click()
        await("the link is on the clipboard", 10) { clipboard() == url }
        var label: String? = null
        instrumentation.runOnMainSync {
            label = context.getSystemService(ClipboardManager::class.java).primaryClip?.description?.label?.toString()
        }
        assertEquals("Link", label)
        // Copying does not open anything: the sheet is still there to cancel.
        assertEquals(url, view("link_address").text)
        dialogButton("button2", "Cancel").click()
        assertTrue(device.wait(Until.gone(res("link_host")), 5000))
    }

    /** Design B: holding a link still shows its menu; Open link with two links lets the owner choose; a tap beside the link opens what happened. */
    @Test fun l_holdingALinkShowsTheMenuAndABesideTapOpensDetails() {
        val peer = anna()
        startNetwork()
        open(GroupChatActivity.EXTRA_CONTACT, peer.getString("id"), "Anna")
        // Each link on its own line, so the taps below name a line, not a guessed pixel of wrapped text.
        val text = "Links\nhttps://a.example.com\nhttps://b.example.org"
        sendOwn(text)
        find(res("group_chat_row").text(text), "the message").longClick()
        assertEquals("Copy", view("chat_copy").text)
        assertEquals("Open link", view("chat_open_link").text)
        assertFalse(device.hasObject(res("chat_report")))
        view("chat_open_link").click()
        assertEquals("Which link?", find(By.text("Which link?"), "the chooser").text)
        SystemClock.sleep(700)
        find(By.text("https://b.example.org"), "the second link").click()
        assertEquals("b.example.org", view("link_host").text)
        dialogButton("button2", "Cancel").click()
        assertTrue(device.wait(Until.gone(res("link_host")), 5000))
        // A tap beside the link (on the first line, "Links") still opens what happened to this own message.
        tapText(text, 0.1, 0.16)
        view("chat_trace")
        tapText(text, 0.1, 0.16)
        assertTrue(device.wait(Until.gone(res("chat_trace")), 5000))
        // A tap on the first link's line opens the sheet instead, not the trace.
        tapText(text, 0.3, 0.5)
        assertEquals("a.example.com", view("link_host").text)
        assertFalse(device.hasObject(res("chat_trace")))
        dialogButton("button2", "Cancel").click()
        assertTrue(device.wait(Until.gone(res("link_host")), 5000))
    }

    /** Design B: Open sends one plain VIEW with the browsable category and a new task: no extras, no clip data. */
    @Test fun m_openSendsAPlainViewIntent() {
        val peer = anna()
        startNetwork()
        open(GroupChatActivity.EXTRA_CONTACT, peer.getString("id"), "Anna")
        val url = "https://example.com/a?x=1"
        sendOwn(url)
        // A no-argument monitor's onStartActivity sees every startActivity; answering VIEW with
        // RESULT_CANCELED blocks it, so no real browser ever opens (a filter monitor would miss
        // this https BROWSABLE intent entirely). Anything else falls through untouched.
        var sent: Intent? = null
        val monitor = object : Instrumentation.ActivityMonitor() {
            override fun onStartActivity(intent: Intent): Instrumentation.ActivityResult? {
                if (intent.action != Intent.ACTION_VIEW) return null
                sent = intent
                return Instrumentation.ActivityResult(android.app.Activity.RESULT_CANCELED, null)
            }
        }
        instrumentation.addMonitor(monitor)
        try {
            tapText(url, 0.5, 0.25)
            assertEquals(url, view("link_address").text)
            SystemClock.sleep(700)
            dialogButton("button1", "Open").click()
            await("the VIEW intent was sent", 10) { sent != null || monitor.hits > 0 }
            val intent = sent ?: error("the monitor saw no intent")
            assertEquals(Intent.ACTION_VIEW, intent.action)
            assertEquals(url, intent.dataString)
            assertTrue(intent.hasCategory(Intent.CATEGORY_BROWSABLE))
            assertTrue((intent.flags and Intent.FLAG_ACTIVITY_NEW_TASK) != 0)
            assertEquals("no extras", 0, intent.extras?.size() ?: 0)
            assertNull("no clip data", intent.clipData)
            assertNull("no referrer", intent.getStringExtra(Intent.EXTRA_REFERRER))
        } finally {
            instrumentation.removeMonitor(monitor)
        }
        find(res("group_chat_root"), "back in the chat")
    }

    /** Design B: a Pathweft invite link opens the invite page and no browser; a damaged one says bad there. */
    @Test fun n_anInviteLinkOpensTheInvitePageAndNoBrowser() {
        val peer = anna()
        startNetwork()
        open(GroupChatActivity.EXTRA_CONTACT, peer.getString("id"), "Anna")
        Guide.markSeen(context)
        val invite = InviteLink.build("Maya", QrFrameDecoder.INTERNET_INVITE_PREFIX + "AQJk9xQ2-_abcXYZ0123")!!
        sendOwn(invite)
        tapText(invite, 0.3, 0.25)
        assertFalse("no link sheet for an invite", device.hasObject(res("link_host")))
        assertEquals(packageName, device.currentPackageName)
        find(By.textContains("Invite from"), "the invite page")
        device.pressBack()
        assertTrue(device.wait(Until.hasObject(res("group_chat_root")), 10_000))
        // Damaged: still the invite page, saying the link does not work; never a browser.
        val damaged = "https://pathweft.com/i#i=!!!"
        sendOwn(damaged)
        tapText(damaged, 0.3, 0.25)
        assertFalse(device.hasObject(res("link_host")))
        assertEquals(packageName, device.currentPackageName)
        find(By.text(context.getString(R.string.invite_link_bad)), "the bad invite page")
        device.pressBack()
        assertTrue(device.wait(Until.hasObject(res("group_chat_root")), 10_000))
    }

    /** Design B (L2): a tap in the blank end of a line beside a link does not open the link, in either direction. */
    @Test fun o_tapsInTheBlankEndOfALineDoNotOpenALink() {
        val peer = anna()
        startNetwork()
        open(GroupChatActivity.EXTRA_CONTACT, peer.getString("id"), "Anna")
        // Left-to-right: a long first line, then a short link line. The blank right end does the
        // details tap; the link itself (left end) opens the sheet.
        val ltr = "A long first line that is much wider than the link\nhttps://example.com/a"
        sendOwn(ltr)
        tapText(ltr, 0.97, 0.75)
        view("chat_trace")
        assertFalse(device.hasObject(res("link_host")))
        tapText(ltr, 0.97, 0.75)
        assertTrue(device.wait(Until.gone(res("chat_trace")), 5000))
        tapText(ltr, 0.1, 0.75)
        assertEquals("example.com", view("link_host").text)
        dialogButton("button2", "Cancel").click()
        assertTrue(device.wait(Until.gone(res("link_host")), 5000))
        // Right-to-left paragraph: the long Arabic first line, then an Arabic word before the link
        // on the second line (a line holding only the address would itself be left-to-right and
        // sit on the left). The blank left end does the details tap; the link opens the sheet.
        val rtl = "هذا سطر أول طويل جدا وأطول بكثير من الرابط الذي يليه في السطر الثاني تماما\nهذا https://example.org/b"
        sendOwn(rtl)
        tapText(rtl, 0.03, 0.9)
        view("chat_trace")
        assertFalse(device.hasObject(res("link_host")))
        tapText(rtl, 0.03, 0.9)
        assertTrue(device.wait(Until.gone(res("chat_trace")), 5000))
        tapText(rtl, 0.6, 0.9)
        assertEquals("example.org", view("link_host").text)
        dialogButton("button2", "Cancel").click()
        assertTrue(device.wait(Until.gone(res("link_host")), 5000))
    }

    /** Design B: a sheet whose message is retracted while it is open closes at the next read. */
    @Test fun p_theSheetClosesWhenItsMessageIsRetracted() {
        anna()
        startNetwork()
        val name = "Link retract " + UUID.randomUUID().toString().take(6)
        val made = NodeController.submit("group_create", JSONObject().put("name", name).put("channel", AppAccessProtocol.CHAT_CHANNEL))
            .get(10, TimeUnit.SECONDS)
        assertTrue(made.toString(), made.optBoolean("ok"))
        val group = made.getJSONObject("result").getString("group")
        try {
            open(GroupDetailActivity.EXTRA_GROUP, group, name, alone = true)
            val text = "https://example.com/a"
            sendOwn(text)
            tapText(text, 0.5)
            assertEquals("example.com", view("link_host").text)
            // The message id, read the way the chat screen reads it.
            val latch = CountDownLatch(1)
            var messageId = ""
            NodeController.readChat(ChatKey(group, true), 0, null) { reply ->
                if (reply.optBoolean("ok")) {
                    messageId = GroupChat.page(reply.getJSONObject("result"), 0).messages.lastOrNull()?.id.orEmpty()
                }
                latch.countDown()
            }
            assertTrue("the page was read", latch.await(10, TimeUnit.SECONDS))
            assertTrue(messageId, messageId.isNotEmpty())
            // Retract it behind the open sheet, as another member's retraction would arrive.
            val retracted = NodeController.submitChat(
                JSONObject().put("command", "group_retract").put("group", group).put("target_msg_id", messageId)
            ) { _ -> }.get(10, TimeUnit.SECONDS)
            assertTrue(retracted.toString(), retracted.optBoolean("ok"))
            assertTrue("the sheet closed", device.wait(Until.gone(res("link_host")), 15_000))
            assertTrue(device.wait(Until.hasObject(res("group_chat_row").text(context.getString(R.string.group_chat_retracted))), 10_000))
        } finally {
            NodeController.submit("group_forget", JSONObject().put("group", group)).get(10, TimeUnit.SECONDS)
        }
    }

    /**
     * Design B: with no app able to open the link, Open says so in the sheet and keeps it open.
     * Nothing on the device is changed: a no-argument monitor throws ActivityNotFoundException
     * inside startActivity for VIEW (the app's own catch handles it), so no browser can open.
     */
    @Test fun q_openWithNoAppAvailableSaysSoInTheSheet() {
        val peer = anna()
        startNetwork()
        open(GroupChatActivity.EXTRA_CONTACT, peer.getString("id"), "Anna")
        val url = "https://example.com/a"
        sendOwn(url)
        val monitor = object : Instrumentation.ActivityMonitor() {
            override fun onStartActivity(intent: Intent): Instrumentation.ActivityResult? {
                if (intent.action != Intent.ACTION_VIEW) return null
                throw ActivityNotFoundException()
            }
        }
        instrumentation.addMonitor(monitor)
        try {
            tapText(url, 0.5, 0.25)
            assertEquals(url, view("link_address").text)
            SystemClock.sleep(700)
            dialogButton("button1", "Open").click()
            find(By.text(context.getString(R.string.link_no_app)), "the no-app message")
            assertEquals("example.com", view("link_host").text)
            assertEquals(packageName, device.currentPackageName)
            dialogButton("button2", "Cancel").click()
            assertTrue(device.wait(Until.gone(res("link_host")), 5000))
        } finally {
            instrumentation.removeMonitor(monitor)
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
