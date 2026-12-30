package org.estudely.pathweft

import android.Manifest
import android.app.Instrumentation
import android.app.KeyguardManager
import android.content.Intent
import android.os.Build
import android.os.Bundle
import android.os.SystemClock
import androidx.test.platform.app.InstrumentationRegistry
import androidx.test.uiautomator.*
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Assume
import org.junit.Test
import java.util.concurrent.TimeUnit

/**
 * Opt-in end-to-end test: a phone that follows a feed and is configured with a catch-up relay fetches the posts
 * it missed. Run it only through scripts/android_feed_demo.py, which starts the desktop relay (it publishes the
 * feed and serves list/get) and passes `-e feedCatchup true -e feedCard <card> -e relay 10.0.2.2:<port>`.
 * Without `feedCatchup=true` the test is skipped. Use a disposable emulator, or (with the isolated build and
 * `relay` = 127.0.0.1:<port> reached through `adb reverse`) one handset that is awake and not behind a secure lock.
 *
 * Everything goes through the real UI: Start, Feeds, paste the card and Follow, Stop, Connection settings and
 * Catch-up relays, Apply, Start, then Feeds and the feed's posts. The phone is never pushed to (the relay has no
 * neighbours) and never serves, so the posts can only arrive by catch-up.
 *
 * The post texts below must match scripts/android_feed_demo.py. The relay publishes 4 posts, a correction of
 * post 2 and a retraction of post 3, so the phone must show posts 4, 2 (corrected) and 1, newest first.
 */
class FeedCatchupHardwareTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val context = instrumentation.targetContext
    // A person agrees to the terms before the network can start (Terms.kt); these tests start it.
    init { Terms.agree(context); Guide.markSeen(context) }
    private val device = UiDevice.getInstance(instrumentation)
    private val packageName = context.packageName

    private fun view(name: String): UiObject2 {
        val selector = By.res(packageName, name)
        if (!device.wait(Until.hasObject(selector), 2000) && device.hasObject(By.scrollable(true))) {
            UiScrollable(UiSelector().scrollable(true)).scrollIntoView(
                UiSelector().resourceId("$packageName:id/$name"))
        }
        val found = settled(selector, "view $name")
        // A control left half-hidden under the status bar swallows the tap; reach top-of-page controls from the top.
        if (found.visibleBounds.top < 100 && device.hasObject(By.scrollable(true))) {
            UiScrollable(UiSelector().scrollable(true)).scrollToBeginning(10)
            return settled(selector, "view $name")
        }
        return found
    }

    /** Wait until the object's position is stable for 200 ms: taps during scroll or dialog animation are swallowed. */
    private fun settled(selector: BySelector, what: String): UiObject2 {
        var bounds = (device.wait(Until.findObject(selector), 5000) ?: error("Missing $what")).visibleBounds
        val deadline = SystemClock.elapsedRealtime() + 3000
        while (SystemClock.elapsedRealtime() < deadline) {
            SystemClock.sleep(200)
            val now = (device.findObject(selector) ?: break).visibleBounds
            if (now == bounds) break
            bounds = now
        }
        return device.findObject(selector) ?: error("Missing $what")
    }

    private fun diagnostics() = "snapshot feeds=${NodeController.snapshot.optJSONObject("feeds")}; message=${NodeController.lastMessage}"

    private fun await(description: String, seconds: Int = 10, condition: () -> Boolean) {
        val deadline = SystemClock.elapsedRealtime() + seconds * 1000L
        while (!condition()) {
            check(SystemClock.elapsedRealtime() < deadline) { "Timed out: $description; ${diagnostics()}" }
            SystemClock.sleep(100)
        }
    }

    /** A real handset: wake the screen, refuse a secure lock, dismiss only a plain swipe lock (like BleHardwareTest). */
    private fun wakeAndVerifyUnlocked() {
        device.wakeUp()
        val keyguard = context.getSystemService(KeyguardManager::class.java)
        check(!keyguard.isDeviceLocked) { "Unlock the test phone before running this test" }
        if (keyguard.isKeyguardLocked && !keyguard.isDeviceSecure) device.pressMenu()
        await("unlocked test screen", 10) { device.isScreenOn && !keyguard.isKeyguardLocked }
    }

    private fun allowPrompts() {
        device.findObject(By.res("com.android.permissioncontroller", "permission_allow_button"))?.click()
        device.findObject(By.res("com.android.permissioncontroller", "permission_allow_foreground_only_button"))?.click()
        device.findObject(By.res("android", "button1").text("Continue"))?.click()
    }

    /** Granting never restarts the app process, so the Start button never meets a permission dialog. */
    private fun grantStartPermissions() {
        if (Build.VERSION.SDK_INT >= 33) instrumentation.uiAutomation.grantRuntimePermission(packageName, Manifest.permission.POST_NOTIFICATIONS)
        if (Build.VERSION.SDK_INT >= 37) instrumentation.uiAutomation.grantRuntimePermission(packageName, LOCAL_NETWORK)
        if (Build.VERSION.SDK_INT >= 31) listOf(BlePermissions.CONNECT, BlePermissions.ADVERTISE, BlePermissions.SCAN)
            .forEach { instrumentation.uiAutomation.grantRuntimePermission(packageName, it) }
    }

    private fun launch() {
        context.startActivity(Intent(context, SettingsActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        assertTrue(device.wait(Until.hasObject(By.res(packageName, "raw_settings_title")), 10_000))
    }

    private fun awaitRunning(running: Boolean) {
        // A permission prompt that still appears is answered; the grants above normally prevent it.
        await("running=$running", 20) { if (running) allowPrompts(); NodeController.running == running && PathweftService.active == running }
    }

    private fun switchNetworkThroughUi(on: Boolean) {
        context.startActivity(Intent(context, MainActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        assertTrue(device.wait(Until.hasObject(By.res(packageName, "network_switch")), 10_000))
        view("network_switch").click()
        awaitRunning(on)
    }

    private fun startNetworkFromUi() {
        switchNetworkThroughUi(true)
        await("feeds in node status", 15) { NodeController.snapshot.optJSONObject("feeds") != null }
        launch()
    }

    private fun stopNetworkFromUi() {
        switchNetworkThroughUi(false)
        launch()
    }

    private fun request(operation: String, payload: JSONObject = JSONObject()): JSONObject {
        val response = NodeController.submit(operation, payload).get(15, TimeUnit.SECONDS)
        check(response.optBoolean("ok")) { "$operation: $response" }
        return response
    }

    private fun feedRow(key: String): JSONObject? {
        val list = request("feed_list").getJSONArray("result")
        return (0 until list.length()).map { list.getJSONObject(it) }.firstOrNull { it.getString("key") == key }
    }

    private fun relaysSaved(): List<String> = CatchupRelays.relaysIn(JSONObject(NodeController.settings()))

    private fun feedsStatus(): JSONObject = NodeController.snapshot.getJSONObject("feeds")

    private fun waitForPosts(key: String, seconds: Int): Boolean {
        val deadline = SystemClock.elapsedRealtime() + seconds * 1000L
        while (SystemClock.elapsedRealtime() < deadline) {
            if (feedRow(key)?.optInt("posts") == EXPECTED_POSTS) return true
            SystemClock.sleep(500)
        }
        return false
    }

    @Test fun catchUpFromTheConfiguredRelayShowsThePostsMissedWhileOffline() {
        val args = InstrumentationRegistry.getArguments()
        Assume.assumeTrue("Use scripts/android_feed_demo.py", args.getString("feedCatchup") == "true")
        val card = checkNotNull(args.getString("feedCard")) { "feedCard is required" }
        val relay = checkNotNull(args.getString("relay")) { "relay is required" }
        check(Regex("pathweft:feed/1/[0-9a-f]{64}/[0-9a-f]{4}/[A-Za-z0-9_-]{1,32}").matches(card)) { "not a feed card: $card" }
        val key = card.split('/')[2]
        val name = card.substringAfterLast('/')
        assertEquals("the relay must be one valid address", CatchupRelays.Parsed.Relays(listOf(relay)), CatchupRelays.parse(relay))

        wakeAndVerifyUnlocked()
        grantStartPermissions()
        NodeController.initialize(context)
        check(!PathweftService.active && !NodeController.running) { "Stop Pathweft before this test" }
        val original = NodeController.settings()
        check(CatchupRelays.relaysIn(JSONObject(original)).isEmpty()) { "Clean the phone's catch-up relays before this test" }
        try {
            // The catch-up relay of this test speaks plain links, so the phone turns the three off, which only a
            // debug build can (D-129). The `finally` below restores `original`.
            NodeSwitches.setChoicesForTest(true)
            for (key in NodeSwitches.ALWAYS_ON) {
                assertTrue(NodeController.setSwitch(key, false).get(10, TimeUnit.SECONDS).optBoolean("ok"))
            }
            launch()
            // 1. Start the network with no relay: nothing can reach the feed yet.
            startNetworkFromUi()
            feedRow(key)?.let { request("feed_unfollow", JSONObject().put("key", key)) } // clean state from an earlier attempt
            assertNull(feedRow(key))
            assertEquals(0, feedsStatus().getJSONArray("sync_from").length())
            assertFalse(feedsStatus().getBoolean("serve_neighbours"))

            // 2. Feeds -> Follow a feed -> paste the card -> Follow.
            view("feeds").click()
            settled(By.res("android", "button1"), "Follow a feed").click()
            settled(By.res(packageName, "feed_card_input"), "feed card input").text = card
            settled(By.res("android", "button1"), "Follow").click()
            val followed = settled(By.res(packageName, "feed_row").textStartsWith("$name ·"), "followed feed row")
            assertEquals("$name · 0 posts", followed.text)
            assertEquals(0, feedRow(key)!!.getInt("posts"))
            settled(By.res("android", "button2"), "Close").click()
            assertTrue(device.wait(Until.gone(By.res(packageName, "feed_row")), 5000))

            // 3. Stop, set Catch-up relays, Apply.
            stopNetworkFromUi()
            view("connection_settings").click()
            settled(By.res(packageName, "catchup_relays"), "catch-up relays field").text = relay
            settled(By.res("android", "button1"), "Apply").click()
            await("catch-up relay saved") { relaysSaved() == listOf(relay) }
            assertTrue(device.wait(Until.gone(By.res(packageName, "catchup_relays")), 5000))

            // 4. Start again: the node runs a catch-up round with the relay as it starts.
            startNetworkFromUi()
            await("relay in node status", 15) { feedsStatus().getJSONArray("sync_from").toString().contains(relay) }
            val status = feedsStatus()
            assertFalse("a phone must never serve catch-up", status.getBoolean("serve_neighbours"))
            assertTrue(status.getBoolean("trusted_wall_clock"))
            assertEquals(listOf(relay), (0 until status.getJSONArray("sync_from").length()).map { status.getJSONArray("sync_from").getString(it) })

            // 5. Wait for the posts. The startup round happens once; if it lost a race with the emulator's
            //    network, one more Stop/Start (through the UI) runs another startup round.
            var restarts = 0
            var reached = waitForPosts(key, 30)
            if (!reached) {
                restarts = 1
                stopNetworkFromUi()
                startNetworkFromUi()
                reached = waitForPosts(key, 45)
            }
            check(reached) { "feed did not reach $EXPECTED_POSTS posts after $restarts restart(s): ${diagnostics()}" }
            await("synced items in node status") { feedsStatus().optLong("synced_items") > 0 }
            val after = feedsStatus()
            assertTrue("catch-up round ran: $after", after.getLong("sync_rounds") >= 1)
            assertEquals("posts must arrive by catch-up, never by push: $after", 0L, after.getLong("pushes_received"))
            // pushes_stored counts every first acceptance, including items fetched by catch-up,
            // so with no pushes it must equal synced_items.
            assertEquals("every stored item came from catch-up: $after", after.getLong("synced_items"), after.getLong("pushes_stored"))
            assertFalse(after.getBoolean("serve_neighbours"))

            // 6. Feeds shows the feed with 3 posts; open it and read the exact posts.
            view("feeds").click()
            val row = settled(By.res(packageName, "feed_row").textStartsWith("$name ·"), "caught-up feed row")
            assertEquals("$name · $EXPECTED_POSTS posts", row.text)
            row.click()
            settled(By.res(packageName, "feed_post"), "first post")
            val posts = device.wait(Until.findObjects(By.res(packageName, "feed_post")), 5000).map { it.text }
            assertEquals(posts.toString(), EXPECTED_POSTS, posts.size)
            val header = Regex("""Post (\d+)( · corrected)? · expires .+""")
            val shown = posts.map { text ->
                val parts = text.split('\n', limit = 2)
                val match = checkNotNull(header.matchEntire(parts[0])) { "unexpected post header: $text" }
                Triple(match.groupValues[1].toInt(), parts.getOrElse(1) { "" }, match.groupValues[2].isNotEmpty())
            }
            // Newest first: 4, 2 (corrected), 1. The retracted post 3 and the uncorrected text of post 2 are absent.
            assertEquals(listOf(Triple(4, POST_4, false), Triple(2, POST_2_CORRECTED, true), Triple(1, POST_1, false)), shown)
            assertFalse(device.hasObject(By.textContains(POST_3_RETRACTED)))
            assertFalse(device.hasObject(By.textContains(POST_2_ORIGINAL)))
            // The node agrees with the screen.
            val read = request("feed_read", JSONObject().put("key", key)).getJSONObject("result")
            val posts2 = read.getJSONArray("posts")
            assertEquals(listOf(1, 2, 4), (0 until posts2.length()).map { posts2.getJSONObject(it).getInt("number") })
            assertEquals(listOf(POST_1, POST_2_CORRECTED, POST_4), (0 until posts2.length()).map { posts2.getJSONObject(it).getString("text") })
            assertEquals(listOf(false, true, false), (0 until posts2.length()).map { posts2.getJSONObject(it).getBoolean("corrected") })
            assertTrue(read.isNull("warning"))
            settled(By.res("android", "button1"), "Back").click()
            settled(By.res("android", "button2"), "Close").click()
            instrumentation.sendStatus(0, Bundle().apply {
                putString(Instrumentation.REPORT_KEY_STREAMRESULT, "\nFEED_CATCHUP_OK posts=$EXPECTED_POSTS restarts=$restarts synced=${after.getLong("synced_items")}\n")
            })
        } finally {
            // Restore the phone: forget the feed while the node still runs, stop it, put the saved settings back.
            // Each step runs even if an earlier one fails; only a failed settings restore is allowed to surface.
            try {
                if (NodeController.running) NodeController.submit("feed_unfollow", JSONObject().put("key", key)).get(10, TimeUnit.SECONDS)
            } catch (_: Exception) { }
            try {
                PathweftService.stopForGood(context)
                await("service stopped", 15) { !PathweftService.active && !NodeController.running }
            } catch (_: Exception) { }
            try {
                NodeController.submit("configure", JSONObject(original)).get(10, TimeUnit.SECONDS)
            } finally {
                NodeSwitches.setChoicesForTest(false)
                device.pressHome()
            }
        }
    }

    private companion object {
        const val LOCAL_NETWORK = "android.permission.ACCESS_LOCAL_NETWORK"
        const val EXPECTED_POSTS = 3
        // Keep identical to scripts/android_feed_demo.py.
        const val POST_1 = "Welcome to the catch-up demo"
        const val POST_2_ORIGINAL = "Room 12 is open at noon"
        const val POST_2_CORRECTED = "Room 14 is open at noon"
        const val POST_3_RETRACTED = "Picnic on Friday"
        const val POST_4 = "Bus leaves at 9"
    }
}
