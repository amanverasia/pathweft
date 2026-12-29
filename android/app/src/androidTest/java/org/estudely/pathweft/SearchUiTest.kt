package org.estudely.pathweft

import android.Manifest
import android.content.Intent
import android.os.Build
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
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.FixMethodOrder
import org.junit.Test
import org.junit.runners.MethodSorters
import java.io.File
import java.util.UUID
import java.util.concurrent.TimeUnit

/**
 * Search in chats (0.3.23) on a disposable emulator: from the Chats place a word finds the messages that carry
 * it (and the people named like it), a tap opens the chat at that message; in an open chat the same word finds
 * only that chat's messages; a word in no message says "Nothing found" and closing takes the results away.
 */
@FixMethodOrder(MethodSorters.NAME_ASCENDING)
class SearchUiTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val context = instrumentation.targetContext
    private val device = UiDevice.getInstance(instrumentation)
    private val packageName = context.packageName
    private val settings = context.getSharedPreferences("node", 0)
    private val names = context.getSharedPreferences("contacts", 0)
    private var savedSettings: String? = null
    private var savedNames: String? = null
    private val folder = File(context.cacheDir, "search-contact")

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
        val deadline = android.os.SystemClock.elapsedRealtime() + seconds * 1000
        while (!condition()) {
            check(android.os.SystemClock.elapsedRealtime() < deadline) { "Timed out: $what; ${NodeController.lastMessage}" }
            Thread.sleep(100)
        }
    }

    private fun res(name: String): BySelector = By.res(packageName, name)

    private fun find(selector: BySelector, what: String): UiObject2 =
        device.wait(Until.findObject(selector), 15_000) ?: error("Missing $what")

    private fun submit(operation: String, payload: JSONObject = JSONObject()): JSONObject =
        NodeController.submit(operation, payload).get(15, TimeUnit.SECONDS)

    /** Two real identities never in reach, saved as the contacts "Anna" and "Bert". Returns their node IDs. */
    private fun people(): Pair<String, String> {
        fun peer(name: String): JSONObject =
            JSONObject(NativeBridge.call(File(folder, name).path, "identity", "{}")).getJSONObject("result")
        val first = peer("one")
        val second = peer("two")
        val json = JSONObject().put("name", "Android").put("listen", "127.0.0.1:0").put("relay", true)
            .put("contacts", JSONArray().put(first.getString("public_key")).put(second.getString("public_key")))
            .put("routes", JSONArray())
        assertTrue(settings.edit().putString("settings", json.toString()).commit())
        assertTrue(names.edit().putString("names", JSONObject()
            .put(first.getString("public_key"), "Anna")
            .put(second.getString("public_key"), "Bert").toString()).commit())
        return first.getString("id") to second.getString("id")
    }

    /** [count] real identities never in reach, saved as P00, P01, … (at most 16 may wait for each, 64 in all). */
    private fun peopleMany(count: Int): List<String> {
        val peers = (0 until count).map { n ->
            JSONObject(NativeBridge.call(File(folder, "many$n").path, "identity", "{}")).getJSONObject("result")
        }
        val json = JSONObject().put("name", "Android").put("listen", "127.0.0.1:0").put("relay", true)
            .put("contacts", JSONArray().also { list -> peers.forEach { list.put(it.getString("public_key")) } })
            .put("routes", JSONArray())
        assertTrue(settings.edit().putString("settings", json.toString()).commit())
        val namesJson = JSONObject()
        peers.forEachIndexed { n, peer -> namesJson.put(peer.getString("public_key"), "P%02d".format(n)) }
        assertTrue(names.edit().putString("names", namesJson.toString()).commit())
        return peers.map { it.getString("id") }
    }

    private fun startNetwork() {
        context.startForegroundService(Intent(context, PathweftService::class.java))
        await("the network runs") { NodeController.running && PathweftService.active }
    }

    /** From a screen in front, as Android allows a foreground service only then (as in ChatsUiTest). */
    private fun openNetwork() {
        context.startActivity(Intent(context, MainActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        find(res("network_switch"), "the Network screen")
    }

    private fun toChats() {
        find(res("nav_chats"), "Chats").click()
        find(res("inbox_root"), "the Chats place")
    }

    private fun queue(to: String, text: String) {
        val reply = submit("queue", JSONObject().put("to", to).put("message", text).put("ttl_ms", 3_600_000))
        assertTrue(reply.toString(), reply.optBoolean("ok"))
    }

    private fun queueMany(to: String, word: String, count: Int) {
        for (n in 0 until count) queue(to, "filler $n ${if (n == count - 1) word else "ordinary"}")
    }

    private fun searchFromChats(word: String) {
        find(res("inbox_search"), "the search button").click()
        val field = find(res("chat_search_field"), "the search field")
        field.text = word
    }

    @Test fun h_bothShowingNotesUseTheirPlurals() {
        val res = context.resources
        assertEquals("Showing the newest 1 message",
            res.getQuantityString(R.plurals.chat_search_showing_messages, 1, 1))
        assertEquals("Showing the newest 200 messages",
            res.getQuantityString(R.plurals.chat_search_showing_messages, 200, 200))
        assertEquals("Showing the first 1 chat and person",
            res.getQuantityString(R.plurals.chat_search_showing_chats, 1, 1))
        assertEquals("Showing the first 3 chats and people",
            res.getQuantityString(R.plurals.chat_search_showing_chats, 3, 3))
    }

    @Test fun a_searchInChatsFindsMessagesAndOpensTheChatAtOne() {
        val (anna, bert) = people()
        val word = "lantern" + UUID.randomUUID().toString().take(4)
        try {
            openNetwork()
            startNetwork()
            queue(anna, "Meet under the $word at nine")
            queue(bert, "Another $word message")
            toChats()
            find(res("inbox_row").descStartsWith("Anna"), "Anna's row")
            searchFromChats(word)
            // Both chats carry the word: two message hits.
            device.wait(Until.hasObject(res("chat_search_message_row")), 15_000)
            var rows = device.findObjects(res("chat_search_message_row"))
            await("both message hits") { rows.size == 2 }
            assertEquals(2, rows.size)
            // The name of a person is a hit of its own, above the messages.
            find(res("chat_search_field"), "the search field").text = "Bert"
            await("Bert as a name hit") { device.hasObject(res("chat_search_chat_row")) }
            assertEquals(1, device.findObjects(res("chat_search_chat_row")).size)
            // Back to the word, then tap Anna's hit: her chat opens at that message.
            find(res("chat_search_field"), "the search field").text = word
            await("the message hits again") { device.findObjects(res("chat_search_message_row")).size == 2 }
            rows = device.findObjects(res("chat_search_message_row"))
            rows.first { it.contentDescription?.contains("Anna") == true }.click()
            find(res("group_chat_root"), "Anna's chat")
            find(By.textContains(word), "the found message in the chat")
            assertFalse("the search panel is gone", device.hasObject(res("chat_search_field")))
        } finally {
            runCatching { submit("personal_forget", JSONObject().put("contact", anna)) }
            runCatching { submit("personal_forget", JSONObject().put("contact", bert)) }
        }
    }

    @Test fun b_nothingFoundAndClosingTakesTheResultsAway() {
        val (anna, _) = people()
        val absent = "zephyr" + UUID.randomUUID().toString().take(4)
        try {
            openNetwork()
            startNetwork()
            queue(anna, "An ordinary message about weather")
            toChats()
            find(res("inbox_row").descStartsWith("Anna"), "Anna's row")
            searchFromChats(absent)
            find(By.text("Nothing found"), "the Nothing found state")
            device.pressBack() // the first Back may only hide the keyboard
            Thread.sleep(500)
            if (device.hasObject(res("chat_search_field"))) device.pressBack()
            find(res("inbox_row").descStartsWith("Anna"), "the chat list again")
            assertFalse("no results after closing", device.hasObject(res("chat_search_message_row")))
            assertFalse("no search field after closing", device.hasObject(res("chat_search_field")))
        } finally {
            runCatching { submit("personal_forget", JSONObject().put("contact", anna)) }
        }
    }

    @Test fun c_searchInAnOpenChatFindsOnlyThatChat() {
        val (anna, bert) = people()
        val word = "harbour" + UUID.randomUUID().toString().take(4)
        try {
            openNetwork()
            startNetwork()
            queue(anna, "The $word is quiet today")
            queue(bert, "The $word is busy today")
            toChats()
            device.wait(Until.hasObject(res("inbox_row").descStartsWith("Anna")), 15_000)
            find(res("inbox_row").descStartsWith("Anna"), "Anna's row").click()
            find(res("group_chat_root"), "Anna's chat")
            find(res("chat_menu"), "the chat menu button").click()
            find(By.text("Search in this chat"), "Search in this chat").click()
            find(res("chat_search_field"), "the search field").text = word
            await("one hit in this chat") { device.hasObject(res("chat_search_message_row")) }
            val rows = device.findObjects(res("chat_search_message_row"))
            assertEquals("only Anna's message", 1, rows.size)
            assertTrue(rows[0].contentDescription, rows[0].contentDescription.contains("Anna"))
            rows[0].click()
            find(res("group_chat_root"), "back in Anna's chat")
            find(By.textContains(word), "the found message in the chat")
        } finally {
            runCatching { submit("personal_forget", JSONObject().put("contact", anna)) }
            runCatching { submit("personal_forget", JSONObject().put("contact", bert)) }
        }
    }

    @Test fun d_leaveAndRotateDuringTheLoadTenTimes() {
        val contacts = peopleMany(4)
        val word = "willow" + UUID.randomUUID().toString().take(4)
        try {
            openNetwork()
            startNetwork()
            contacts.forEach { queueMany(it, word, 8) }
            toChats()
            find(res("inbox_row"), "a chat row")
            repeat(10) { round ->
                find(res("inbox_search"), "the search button").click()
                find(res("chat_search_field"), "the search field").text = word
                // As soon as the first chat's results arrive the load is still running on the rest.
                await("the first partial results") {
                    device.hasObject(res("chat_search_message_row")) || device.hasObject(res("chat_search_incomplete"))
                }
                if (round % 2 == 0) {
                    device.setOrientationRight()
                    Thread.sleep(150)
                    device.setOrientationLeft()
                }
                device.pressBack()
                Thread.sleep(200)
                if (device.hasObject(res("chat_search_field"))) device.pressBack() // close the panel
                Thread.sleep(200)
                if (device.hasObject(res("chat_search_field"))) device.pressBack() // leave Chats
                Thread.sleep(300)
                if (!device.hasObject(res("inbox_root"))) {
                    find(res("nav_chats"), "Chats").click()
                    find(res("inbox_root"), "Chats again")
                }
                device.setOrientationNatural()
            }
            // The process survived every interruption, and a fresh search still works.
            find(res("inbox_search"), "the search button").click()
            find(res("chat_search_field"), "the search field").text = word
            await("the messages found again") { device.findObjects(res("chat_search_message_row")).size == 4 }
        } finally {
            contacts.forEach { runCatching { submit("personal_forget", JSONObject().put("contact", it)) } }
        }
    }

    @Test fun e_closeDuringTheLoadDeleteAChatReopen() {
        val (anna, bert) = people()
        val word = "maple" + UUID.randomUUID().toString().take(4)
        try {
            openNetwork()
            startNetwork()
            queueMany(anna, word, 16)
            queueMany(bert, word, 16)
            toChats()
            find(res("inbox_row").descStartsWith("Anna"), "Anna's row")
            find(res("inbox_search"), "the search button").click()
            find(res("chat_search_field"), "the search field").text = word
            await("the first partial results") {
                device.hasObject(res("chat_search_message_row")) || device.hasObject(res("chat_search_incomplete"))
            }
            find(res("chat_search_close"), "close search").click()
            submit("personal_forget", JSONObject().put("contact", anna))
            find(res("inbox_search"), "the search button").click()
            find(res("chat_search_field"), "the search field").text = word
            await("only Bert's messages remain") {
                val rows = device.findObjects(res("chat_search_message_row"))
                rows.size == 1 && rows[0].contentDescription.contains("Bert")
            }
            val rows = device.findObjects(res("chat_search_message_row"))
            assertEquals(1, rows.size)
            assertFalse("Anna's deleted texts are not found", rows[0].contentDescription.contains("Anna"))
        } finally {
            runCatching { submit("personal_forget", JSONObject().put("contact", anna)) }
            runCatching { submit("personal_forget", JSONObject().put("contact", bert)) }
        }
    }

    @Test fun f_aHitWhoseChatWasDeletedSaysSo() {
        val (anna, _) = people()
        val word = "juniper" + UUID.randomUUID().toString().take(4)
        try {
            openNetwork()
            startNetwork()
            queue(anna, "Under the $word tree")
            toChats()
            searchFromChats(word)
            await("the hit") { device.hasObject(res("chat_search_message_row")) }
            submit("personal_forget", JSONObject().put("contact", anna))
            device.findObjects(res("chat_search_message_row")).first().click()
            find(res("group_chat_root"), "Anna's former chat")
            find(By.text("This message is no longer here."), "the gone-message words")
        } finally {
            runCatching { submit("personal_forget", JSONObject().put("contact", anna)) }
        }
    }

    @Test fun g_backFromAFoundChatResumesTheSameQuery() {
        val (anna, _) = people()
        val word = "hazel" + UUID.randomUUID().toString().take(4)
        try {
            openNetwork()
            startNetwork()
            queue(anna, "By the $word hedge")
            toChats()
            searchFromChats(word)
            await("the hit") { device.hasObject(res("chat_search_message_row")) }
            device.findObjects(res("chat_search_message_row")).first().click()
            find(res("group_chat_root"), "Anna's chat")
            find(By.textContains(word), "the found message")
            device.pressBack()
            find(res("inbox_root"), "back on Chats")
            // The panel is open again with the same query, searched anew.
            val field = find(res("chat_search_field"), "the search field again")
            assertEquals(word, field.text)
            await("the hit found anew") { device.hasObject(res("chat_search_message_row")) }
        } finally {
            runCatching { submit("personal_forget", JSONObject().put("contact", anna)) }
        }
    }
}
