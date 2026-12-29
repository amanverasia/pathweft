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
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import java.io.File
import java.util.UUID
import java.util.concurrent.TimeUnit

/**
 * Screenshots for the 0.3.23 search review, taken on a virtual phone whose display the wrapper configures
 * between methods (320 dp at 200% text, dark theme, right-to-left locale, landscape). Each method captures
 * one named PNG into the app's external files folder for the wrapper to pull; a method asserts only what it needs to reach
 * the screen it photographs.
 */
class SearchShotsUiTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val context = instrumentation.targetContext
    private val device = UiDevice.getInstance(instrumentation)
    private val packageName = context.packageName
    private val settings = context.getSharedPreferences("node", 0)
    private val names = context.getSharedPreferences("contacts", 0)
    private var savedSettings: String? = null
    private var savedNames: String? = null
    private val folder = File(context.cacheDir, "shots-contact")
    private val shots = File(context.getExternalFilesDir(null), "pw-shots")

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
        shots.mkdirs()
    }

    @After fun restore() {
        stopEverything()
        settings.edit().apply { savedSettings?.let { putString("settings", it) } ?: remove("settings") }.commit()
        names.edit().apply { savedNames?.let { putString("names", it) } ?: remove("names") }.commit()
        folder.deleteRecursively()
    }

    private fun stopEverything() {
        PathweftService.stopForGood(context)
        val deadline = android.os.SystemClock.elapsedRealtime() + 15_000
        while (PathweftService.active || NodeController.running) {
            check(android.os.SystemClock.elapsedRealtime() < deadline) { "Timed out: stopped" }
            Thread.sleep(100)
        }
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

    /** One real identity never in reach, saved as the contact "Anna". Returns its node ID. */
    private fun anna(): String {
        val peer = JSONObject(NativeBridge.call(folder.path, "identity", "{}")).getJSONObject("result")
        val json = JSONObject().put("name", "Android").put("listen", "127.0.0.1:0").put("relay", true)
            .put("contacts", JSONArray().put(peer.getString("public_key")))
            .put("routes", JSONArray())
        assertTrue(settings.edit().putString("settings", json.toString()).commit())
        assertTrue(names.edit().putString("names", JSONObject()
            .put(peer.getString("public_key"), "Anna").toString()).commit())
        return peer.getString("id")
    }

    /** From a screen in front, with the network then running and Chats open behind it. */
    private fun chatsReady(): String {
        val id = anna()
        context.startActivity(Intent(context, MainActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        find(res("network_switch"), "the Network screen")
        context.startForegroundService(Intent(context, PathweftService::class.java))
        await("the network runs") { NodeController.running && PathweftService.active }
        return id
    }

    private fun queue(to: String, text: String) {
        val reply = submit("queue", JSONObject().put("to", to).put("message", text).put("ttl_ms", 3_600_000))
        assertTrue(reply.toString(), reply.optBoolean("ok"))
    }

    private fun toChats() {
        find(res("nav_chats"), "Chats").click()
        find(res("inbox_root"), "the Chats place")
    }

    private fun shot(name: String) {
        device.waitForIdle()
        assertTrue("screenshot $name", device.takeScreenshot(File(shots, name)))
    }

    @Test fun a_listWithSearchIcon() {
        val id = chatsReady()
        try {
            queue(id, "Meet under the maple tree at nine")
            toChats()
            find(res("inbox_search"), "the search icon")
            find(res("inbox_row").descStartsWith("Anna"), "Anna's row")
            shot("a-list.png")
        } finally {
            runCatching { submit("personal_forget", JSONObject().put("contact", id)) }
        }
    }

    @Test fun b_results() {
        val id = chatsReady()
        val word = "lantern" + UUID.randomUUID().toString().take(4)
        try {
            queue(id, "Meet under the $word at nine, bring a torch")
            toChats()
            find(res("inbox_row").descStartsWith("Anna"), "Anna's row")
            find(res("inbox_search"), "the search icon").click()
            find(res("chat_search_field"), "the search field").text = word
            await("the hit") { device.hasObject(res("chat_search_message_row")) }
            shot("b-results.png")
        } finally {
            runCatching { submit("personal_forget", JSONObject().put("contact", id)) }
        }
    }

    @Test fun c_darkMarkedMessage() {
        val id = chatsReady()
        val word = "harbour" + UUID.randomUUID().toString().take(4)
        try {
            queue(id, "The $word is quiet today")
            toChats()
            find(res("inbox_row").descStartsWith("Anna"), "Anna's row")
            find(res("inbox_search"), "the search icon").click()
            find(res("chat_search_field"), "the search field").text = word
            await("the hit") { device.hasObject(res("chat_search_message_row")) }
            device.findObjects(res("chat_search_message_row")).first().click()
            find(By.textContains(word), "the marked message")
            shot("c-dark-marked.png") // straight away, while the mark is up
        } finally {
            runCatching { submit("personal_forget", JSONObject().put("contact", id)) }
        }
    }

    @Test fun d_rtlMixedText() {
        val id = chatsReady()
        val word = "willow" + UUID.randomUUID().toString().take(4)
        try {
            queue(id, "hello नमस्ते world مرحبا near the $word tree")
            toChats()
            find(res("inbox_row").descStartsWith("Anna"), "Anna's row")
            find(res("inbox_search"), "the search icon").click()
            find(res("chat_search_field"), "the search field").text = word
            await("the hit") { device.hasObject(res("chat_search_message_row")) }
            shot("d-rtl.png")
        } finally {
            runCatching { submit("personal_forget", JSONObject().put("contact", id)) }
        }
    }

    @Test fun e_landscapeKeyboardInChat() {
        val id = chatsReady()
        try {
            queue(id, "An ordinary message about weather")
            toChats()
            find(res("inbox_row").descStartsWith("Anna"), "Anna's row").click()
            find(res("group_chat_root"), "Anna's chat")
            val field = find(res("group_chat_input"), "the write field")
            // A real touch, not an accessibility click: only a touch raises the keyboard on the emulator.
            device.click(field.visibleCenter.x, field.visibleCenter.y)
            Thread.sleep(1_500)
            device.waitForIdle()
            shot("e-landscape.png")
        } finally {
            runCatching { submit("personal_forget", JSONObject().put("contact", id)) }
        }
    }
}
