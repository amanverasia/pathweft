package org.estudely.pathweft

import android.Manifest
import android.content.Intent
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Paint
import android.os.Build
import android.os.SystemClock
import android.util.Log
import android.view.View
import android.view.ViewGroup
import androidx.test.platform.app.InstrumentationRegistry
import org.json.JSONArray
import org.json.JSONObject
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import java.io.ByteArrayOutputStream
import java.io.File
import java.util.UUID
import java.util.concurrent.TimeUnit

/**
 * Photos across the pages of the real chat screen (a real group on the node, a fake photo store): every photo
 * stands on exactly one page, after a search jump and after new texts arrive while an older page is open.
 */
class PhotoPagesUiTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val context = instrumentation.targetContext
    private val packageName = context.packageName
    private val settings = context.getSharedPreferences("node", 0)
    private var savedSettings: String? = null
    private var activity: GroupChatActivity? = null

    @Before fun prepare() {
        savedSettings = settings.getString("settings", null)
        val grant = { permission: String -> instrumentation.uiAutomation.grantRuntimePermission(packageName, permission) }
        if (Build.VERSION.SDK_INT >= 33) grant(Manifest.permission.POST_NOTIFICATIONS)
        if (Build.VERSION.SDK_INT >= 37) grant(StartFlow.LOCAL_NETWORK)
        Terms.agree(context)
        Guide.markSeen(context)
        NodeController.initialize(context)
        stopEverything()
        assertTrue(settings.edit().putString("settings", JSONObject().put("name", "Android").put("listen", "127.0.0.1:0")
            .put("relay", true).put("contacts", JSONArray()).put("routes", JSONArray()).toString()).commit())
        context.startForegroundService(Intent(context, PathweftService::class.java))
        await("the network runs") { NodeController.running && PathweftService.active }
    }

    @After fun restore() {
        activity?.let { open -> instrumentation.runOnMainSync { open.finish() } }
        stopEverything()
        settings.edit().apply { savedSettings?.let { putString("settings", it) } ?: remove("settings") }.commit()
    }

    private fun stopEverything() {
        PathweftService.stopForGood(context)
        await("stopped") { !PathweftService.active && !NodeController.running }
    }

    private fun await(what: String, seconds: Int = 30, condition: () -> Boolean) {
        val deadline = SystemClock.elapsedRealtime() + seconds * 1000
        while (!condition()) {
            check(SystemClock.elapsedRealtime() < deadline) { "Timed out: $what" }
            SystemClock.sleep(100)
        }
    }

    private fun chat(request: JSONObject): JSONObject {
        val reply = NodeController.submitChat(request) {}.get(30, TimeUnit.SECONDS)
        assertTrue(reply.toString(), reply.optBoolean("ok"))
        return reply.getJSONObject("result")
    }

    private fun group(): String {
        val made = NodeController.submit("group_create", JSONObject().put("name", "Pages " + UUID.randomUUID().toString().take(6))
            .put("channel", AppAccessProtocol.CHAT_CHANNEL)).get(30, TimeUnit.SECONDS)
        assertTrue(made.toString(), made.optBoolean("ok"))
        return made.getJSONObject("result").getString("group")
    }

    private fun send(group: String, numbers: IntRange) = numbers.forEach {
        SystemClock.sleep(12) // room for a photo between two texts
        chat(JSONObject().put("command", "group_send").put("group", group).put("text", "m%02d".format(it)))
    }

    /** The time of every text, by its number. */
    private fun times(group: String): Map<Int, Long> {
        val times = HashMap<Int, Long>()
        var start = 0
        while (true) {
            val result = chat(JSONObject().put("command", "group_messages").put("group", group).put("start", start))
            val rows = result.getJSONArray("messages")
            for (n in 0 until rows.length()) rows.getJSONObject(n).let {
                times[it.getString("text").drop(1).toInt()] = it.getLong("received_at_ms")
            }
            val next = result.optInt("next_start", -1)
            if (next <= start) return times
            start = next
        }
    }

    private fun picture(label: String): ByteArray {
        val bitmap = Bitmap.createBitmap(800, 400, Bitmap.Config.ARGB_8888)
        val canvas = Canvas(bitmap)
        canvas.drawColor(android.graphics.Color.rgb(40, 110, 150))
        val paint = Paint().apply { color = android.graphics.Color.WHITE; textSize = 56f }
        canvas.drawText(label, 30f, 210f, paint)
        val out = ByteArrayOutputStream()
        bitmap.compress(Bitmap.CompressFormat.JPEG, 80, out)
        bitmap.recycle()
        return JpegMarkers.stripForbiddenSegments(out.toByteArray())!!
    }

    private fun photos(group: String, at: Map<String, Long>) {
        val fake = FakePhotoNode(photosEnabled = true)
        for ((id, time) in at) fake.add(PhotoItem(id, false, group, PhotoStatus.RECEIVED, 100, 800, 400,
            bytesVersion = 1, createdMs = time), picture(id))
        PhotoBitmaps.evictAll()
        PhotoNodeHolder.useForTest(fake)
    }

    private fun open(group: String, extras: Intent.() -> Unit = {}): GroupChatActivity {
        val monitor = instrumentation.addMonitor(GroupChatActivity::class.java.name, null, false)
        context.startActivity(Intent(context, GroupChatActivity::class.java)
            .putExtra(GroupDetailActivity.EXTRA_GROUP, group).putExtra("name", "Pages").apply(extras)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        return (instrumentation.waitForMonitorWithTimeout(monitor, 30_000) as GroupChatActivity?)!!.also { activity = it }
    }

    /** The first text and the photos of the page the screen shows. */
    private data class Shown(val first: String?, val photos: List<String>, val waiting: Boolean)

    private fun shown(screen: GroupChatActivity): Shown {
        var result = Shown(null, emptyList(), true)
        instrumentation.runOnMainSync {
            var first: String? = null
            val photos = mutableListOf<String>()
            var waiting = false
            fun walk(view: View) {
                if (view is ChatSayRow && first == null) first = view.body.text.toString()
                if (view is PhotoBubbleRow) PhotoBubbleRow::class.java.getDeclaredField("shown")
                    .apply { isAccessible = true }.get(view)?.let { photos += (it as ChatItem.Photo).id }
                if ((view.id == R.id.group_chat_older || view.id == R.id.group_chat_newer) && !view.isEnabled) waiting = true
                if (view is ViewGroup) for (n in 0 until view.childCount) walk(view.getChildAt(n))
            }
            walk(screen.window.decorView)
            result = Shown(first, photos, waiting)
        }
        return result
    }

    /** The page with [first] as its first text, once the screen has stood still on it. */
    private fun page(screen: GroupChatActivity, first: String): Shown {
        var last: Shown? = null
        var since = 0L
        await("page from $first, shows $last") {
            val now = shown(screen)
            if (now != last) { last = now; since = SystemClock.elapsedRealtime() }
            now.first == first && !now.waiting && SystemClock.elapsedRealtime() - since > 4_000
        }
        Log.i("PhotoPages", "from $first: ${last!!.photos}")
        return last!!
    }

    private fun turn(screen: GroupChatActivity, id: Int) = instrumentation.runOnMainSync {
        screen.findViewById<View>(id).performClick()
    }

    private fun older(screen: GroupChatActivity) = turn(screen, R.id.group_chat_older)
    private fun newer(screen: GroupChatActivity) = turn(screen, R.id.group_chat_newer)

    private fun exactlyOnce(expected: Set<String>, pages: List<Shown>) {
        // Every visit of a page shows the same photos, the first one after a jump too.
        for ((first, visits) in pages.groupBy { it.first })
            assertEquals("page from $first, visit by visit", 1, visits.map { it.photos }.distinct().size)
        val seen = pages.associate { it.first to it.photos }
        assertEquals("on the pages $seen", expected.sorted(), seen.values.flatten().sorted())
    }

    private fun screenshot(screen: GroupChatActivity, name: String) {
        instrumentation.runOnMainSync {
            fun scroll(view: View) {
                if (view is android.widget.ScrollView && view.isShown) view.scrollTo(0, view.getChildAt(0).height)
                if (view is ViewGroup) for (n in 0 until view.childCount) scroll(view.getChildAt(n))
            }
            scroll(screen.window.decorView)
        }
        SystemClock.sleep(2_000)
        val folder = context.getExternalFilesDir("pictures")!!
        File(folder, name).outputStream().use {
            instrumentation.uiAutomation.takeScreenshot().compress(Bitmap.CompressFormat.PNG, 100, it)
        }
    }

    @Test fun afterASearchJumpEveryPhotoIsOnOnePage() {
        val group = group()
        send(group, 0..69)
        val t = times(group)
        val at = mapOf("oldest" to t[0]!! - 5, "edge-5" to t[5]!! + 2, "edge-37" to t[37]!! + 2,
            "mid" to t[50]!! + 2, "newest" to t[69]!! + 5)
        photos(group, at)
        val target = chat(JSONObject().put("command", "group_messages").put("group", group).put("start", 32))
            .getJSONArray("messages").getJSONObject(14).getString("message_id")
        val screen = open(group) {
            putExtra(GroupChatActivity.EXTRA_HIGHLIGHT_ID, target)
            putExtra(GroupChatActivity.EXTRA_HIGHLIGHT_START, 32)
        }
        val pages = mutableListOf(page(screen, "m06"))
        screenshot(screen, "04-after-jump-page-edge.png")
        newer(screen); pages += page(screen, "m38")
        older(screen); pages += page(screen, "m06")
        older(screen); pages += page(screen, "m00")
        exactlyOnce(at.keys, pages)
    }

    @Test fun textsArrivingOnAnOlderPageLoseNoPhoto() {
        val group = group()
        send(group, 0..69)
        val t = times(group)
        val at = mapOf("oldest" to t[0]!! - 5, "edge-8" to t[8]!! + 2, "edge-37" to t[37]!! + 2,
            "edge-39" to t[39]!! + 2, "edge-40" to t[40]!! + 2, "newest" to t[69]!! + 5)
        photos(group, at)
        val screen = open(group)
        page(screen, "m38")
        older(screen); page(screen, "m06")
        send(group, 70..72) // the pages slide by three texts while the older one is open
        val pages = mutableListOf(page(screen, "m09"))
        older(screen); pages += page(screen, "m00")
        newer(screen); pages += page(screen, "m09")
        newer(screen); pages += page(screen, "m41")
        exactlyOnce(at.keys, pages)
    }
}
