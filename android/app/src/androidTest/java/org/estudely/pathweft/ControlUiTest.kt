package org.estudely.pathweft

import android.Manifest
import android.app.KeyguardManager
import android.app.NotificationManager
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.os.SystemClock
import androidx.test.platform.app.InstrumentationRegistry
import androidx.test.uiautomator.*
import org.json.JSONArray
import org.json.JSONObject
import org.junit.*
import org.junit.Assert.*
import org.junit.runners.MethodSorters
import java.io.File
import java.net.InetAddress
import java.util.UUID
import java.util.concurrent.TimeUnit
import java.util.regex.Pattern

/** Run on a disposable emulator: exercises real buttons and the OS permission dialog. */
@FixMethodOrder(MethodSorters.NAME_ASCENDING)
class ControlUiTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val context = instrumentation.targetContext
    // A person agrees to the terms before the network can start (Terms.kt); these tests start it.
    init { Terms.agree(context) }
    private val device = UiDevice.getInstance(instrumentation)
    private val packageName = context.packageName

    private fun view(name: String): UiObject2 {
        val selector = By.res(packageName, name)
        if (!device.wait(Until.hasObject(selector), 2000) && device.hasObject(By.scrollable(true))) {
            UiScrollable(UiSelector().scrollable(true)).scrollIntoView(
                UiSelector().resourceId("$packageName:id/$name"))
        }
        val found = settled(selector, "view $name")
        // A long page can leave a control half-hidden under the status bar after an earlier scroll; the tap
        // would then land on the system bar and be lost. Controls at the top of the page are reached from the top.
        if (found.visibleBounds.top < 100 && device.hasObject(By.scrollable(true))) {
            scrollToTop()
            return settled(selector, "view $name")
        }
        return found
    }
    /** The result line sits at the bottom of the page, off-screen on a phone, and UiAutomator only sees on-screen nodes. */
    private fun resultLine(): BySelector {
        view("operation_result")
        return By.res(packageName, "operation_result")
    }
    /**
     * Find an object and wait until its position has been stable for 200 ms. Scrolling views keep gliding
     * after a scroll call returns, and dialogs/system prompts animate in; a tap during that motion is
     * swallowed (seen on the API 37 emulator and the Moto g52).
     */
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
    private fun await(description: String, condition: () -> Boolean) {
        val deadline = SystemClock.elapsedRealtime() + 5000
        while (!condition()) {
            check(SystemClock.elapsedRealtime() < deadline) { "Timed out: $description; ${NodeController.lastMessage}" }
            SystemClock.sleep(50)
        }
    }
    /** A ScrollView whose content fits the screen is not exposed as scrollable, so only scroll when it is. */
    private fun scrollToTop() {
        if (device.hasObject(By.scrollable(true))) UiScrollable(UiSelector().scrollable(true)).scrollToBeginning(10)
    }
    private fun assertRunning(running: Boolean) {
        await("running=$running") { NodeController.running == running && PathweftService.active == running }
        // A dialog that is still closing can take the scroll (its own ScrollView), leaving the main
        // page scrolled down with the status line off screen; scroll again until it is shown.
        val selector = By.res(packageName, "network_status").textStartsWith(if (running) "Running" else "Network stopped")
        val deadline = SystemClock.elapsedRealtime() + 5000
        var shown = false
        while (!shown && SystemClock.elapsedRealtime() < deadline) {
            scrollToTop()
            shown = device.wait(Until.hasObject(selector), 500)
        }
        assertTrue("expected running=$running; node=${NodeController.running} service=${PathweftService.active} " +
            "status='${device.findObject(By.res(packageName, "network_status"))?.text}' " +
            "message='${NodeController.lastMessage}' windows=${windowSummary()}", shown)
    }
    /** Which packages and texts are on screen, for a failed visibility check. */
    private fun windowSummary(): String {
        val out = java.io.ByteArrayOutputStream()
        runCatching { device.dumpWindowHierarchy(out) }
        val xml = out.toString()
        val packages = Regex("package=\"([^\"]+)\"").findAll(xml).map { it.groupValues[1] }.toSet()
        val texts = Regex("text=\"([^\"]+)\"").findAll(xml).map { it.groupValues[1] }.take(12).toList()
        return "packages=$packages texts=$texts"
    }
    /** Granting never restarts the app process (revoking would), so tests that only need a running network set it up. */
    private fun grantStartPermissions() {
        if (Build.VERSION.SDK_INT >= 33) instrumentation.uiAutomation.grantRuntimePermission(packageName, Manifest.permission.POST_NOTIFICATIONS)
        if (Build.VERSION.SDK_INT >= 37) instrumentation.uiAutomation.grantRuntimePermission(packageName, LOCAL_NETWORK)
    }
    /** A real handset: wake the screen, refuse a secure lock, dismiss only a plain swipe lock (like BleHardwareTest). */
    private fun wakeAndVerifyUnlocked() {
        device.wakeUp()
        val keyguard = context.getSystemService(KeyguardManager::class.java)
        check(!keyguard.isDeviceLocked) { "Unlock the test phone before running this test" }
        if (keyguard.isKeyguardLocked && !keyguard.isDeviceSecure) device.pressMenu()
        val deadline = SystemClock.elapsedRealtime() + 10_000
        while (!(device.isScreenOn && !keyguard.isKeyguardLocked)) {
            check(SystemClock.elapsedRealtime() < deadline) { "Timed out: unlocked test screen" }
            SystemClock.sleep(100)
        }
    }
    private fun launch() {
        context.startActivity(Intent(context, SettingsActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
        assertTrue(device.wait(Until.hasObject(By.res(packageName, "start_network")), 5000))
    }
    @After fun stopTestService() {
        PathweftService.stopForGood(context)
        await("test service stopped") { !PathweftService.active && !NodeController.running }
    }

    /** Android 17+, fresh install only. Runs first: the other tests grant access. Refuses twice, then checks the Settings path. */
    @Test fun a0_localNetworkExplanationRefusalAndSettingsPath() {
        Assume.assumeTrue(Build.VERSION.SDK_INT >= 37)
        Assume.assumeTrue(context.checkSelfPermission(LOCAL_NETWORK) == PackageManager.PERMISSION_DENIED)
        launch()
        // Dialog buttons may be shown in capitals, so use the framework's stable button IDs. Wait for the
        // titled dialog to appear and to close, so a closing dialog's button is never tapped by mistake.
        fun answer(title: String, positive: Boolean) {
            view("start_network").click()
            assertTrue("Missing dialog: $title", device.wait(Until.hasObject(By.text(title)), 5000))
            settled(By.res("android", if (positive) "button1" else "button2"), "dialog button").click()
            assertTrue(device.wait(Until.gone(By.text(title)), 5000))
        }
        fun expectRefusalNotice() {
            assertTrue(device.wait(Until.hasObject(resultLine().textContains("needs local network access")), 5000))
            assertFalse(NodeController.running)
        }
        // "Not now" on our explanation: no system prompt, clear message.
        answer("Allow local connections", positive = false)
        expectRefusalNotice()
        // Continue, then refuse in Android's own prompt, twice.
        repeat(2) {
            answer("Allow local connections", positive = true)
            // The second prompt offers "Don't allow" with a different ID: deny and don't ask again.
            settled(By.res(Pattern.compile(
                "com\\.android\\.permissioncontroller:id/permission_deny(_and_dont_ask_again)?_button")),
                "Android's local network prompt").click()
            expectRefusalNotice()
        }
        // Android no longer asks: the app offers Settings instead.
        answer("Local connections are turned off", positive = true)
        assertTrue(device.wait(Until.hasObject(By.pkg("com.android.settings")), 5000))
        device.pressBack()
        instrumentation.uiAutomation.grantRuntimePermission(packageName, LOCAL_NETWORK)
        launch()
        assertTrue(device.wait(Until.gone(resultLine().textContains("needs local network access")), 5000))
    }

    @Test fun a_permissionDenialRelayPersistenceAndBackgroundLifecycle() {
        // This test deliberately requires a fresh install, rather than silently
        // granting permissions or resetting a real user's app state.
        Assume.assumeTrue(Build.VERSION.SDK_INT == 36)
        launch()
        await("identity") { NodeController.publicIdentity.optString("id").length == 64 }
        val identity = NodeController.publicIdentity.toString()
        assertTrue(view("relay_enabled").isChecked)
        assertEquals(PackageManager.PERMISSION_DENIED, context.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS))
        view("start_network").click()
        settled(By.res("com.android.permissioncontroller", "permission_deny_button"),
            "notification permission dialog on a fresh install").click()
        assertRunning(true)
        assertEquals(PackageManager.PERMISSION_DENIED, context.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS))
        view("relay_enabled").click()
        await("relay opt-out") { !NodeController.snapshot.optBoolean("relay", true) && !JSONObject(NodeController.settings()).getBoolean("relay") }
        device.pressHome()
        assertTrue(NodeController.running && PathweftService.active)
        launch()
        view("stop_network").click()
        assertRunning(false)
        assertFalse(File(context.filesDir, "pathweft/control.sock").exists())
        view("start_network").click()
        assertRunning(true)
        assertFalse(view("relay_enabled").isChecked)
        assertEquals(identity, NodeController.publicIdentity.toString())
        view("relay_enabled").click()
        await("relay opt-in") { NodeController.snapshot.optBoolean("relay", false) }
    }

    @Test fun b_invalidSettingsPreserveSavedConfigurationAndRunningListener() {
        grantStartPermissions()
        launch()
        val settings = NodeController.settings()
        fun applyInvalid() {
            view("connection_settings").click()
            view("settings_json").text = """{"name":"bad name"}"""
            settled(By.res("android", "button1"), "dialog Apply button").click()
            await("invalid settings error") { NodeController.lastMessage.contains("node name must") }
            assertEquals(settings, NodeController.settings())
        }
        applyInvalid()
        assertRunning(false)
        view("start_network").click()
        assertRunning(true)
        val listener = NodeController.snapshot.getString("listen")
        // Clear the previous error before checking the second application.
        NodeController.submit("relay", JSONObject().put("enabled", true)).get(5, TimeUnit.SECONDS)
        applyInvalid()
        assertRunning(true)
        assertEquals(listener, NodeController.snapshot.getString("listen"))
    }

    @Test fun c_buttonsKeepTheirPositionWhenTheNetworkStarts() {
        grantStartPermissions()
        launch()
        assertRunning(false)
        val stopped = view("start_network").visibleBounds
        view("start_network").click()
        assertRunning(true)
        assertEquals(stopped, view("start_network").visibleBounds)
        view("stop_network").click()
        assertRunning(false)
        assertEquals(stopped, view("start_network").visibleBounds)
    }

    @Test fun c1_findRoutesSwitchIsOnByDefaultAndSavesItsSetting() {
        grantStartPermissions()
        launch()
        assertRunning(false)
        // D-49: a setting the saved settings never named means on.
        fun saved() = NodeSwitches.discovery(JSONObject(NodeController.settings()))
        assertTrue(view("discovery_enabled").isChecked)
        assertTrue(saved())
        try {
            view("discovery_enabled").click()
            await("discovery saved off") { !saved() }
            assertFalse(view("discovery_enabled").isChecked)
            // A running node restarts to apply it and then reports discovery in its status.
            view("start_network").click()
            assertRunning(true)
            await("discovery disabled in node status") {
                NodeController.snapshot.optJSONObject("discovery")?.optBoolean("enabled") == false }
            view("discovery_enabled").click()
            await("discovery saved on") { saved() }
            assertRunning(true)
            await("discovery enabled in node status") {
                NodeController.snapshot.optJSONObject("discovery")?.optBoolean("enabled") == true }
            assertTrue(view("discovery_enabled").isChecked)
        } finally {
            // Leave the saved setting on (the default) so later tests, and a real install, are unaffected.
            if (!saved()) NodeController.setSwitch(NodeSwitches.DISCOVERY, true).get(10, TimeUnit.SECONDS)
        }
    }

    @Test fun c2_protectedLinksSwitchIsOnByDefaultAndSavesItsSetting() {
        grantStartPermissions()
        launch()
        assertRunning(false)
        fun saved() = NodeSwitches.protectedLinks(JSONObject(NodeController.settings()))
        val adapterSocket = File(context.filesDir, "pathweft/adapter.sock")
        assertTrue(view("protected_links_enabled").isChecked)
        assertTrue(saved())
        try {
            view("start_network").click()
            assertRunning(true)
            await("protected_links enabled in node status") {
                NodeController.snapshot.optBoolean("protected_links") &&
                    !NodeController.snapshot.optBoolean("public_relay") &&
                    adapterSocket.exists()
            }
            view("protected_links_enabled").click()
            await("protected_links saved off") { !saved() }
            assertRunning(true)
            await("protected_links disabled in node status") {
                !NodeController.snapshot.optBoolean("protected_links") &&
                    !adapterSocket.exists()
            }
            assertFalse(view("protected_links_enabled").isChecked)
            view("protected_links_enabled").click()
            await("protected_links saved on") { saved() }
            assertTrue(view("protected_links_enabled").isChecked)
        } finally {
            if (!saved()) NodeController.setSwitch(NodeSwitches.PROTECTED_LINKS, true).get(10, TimeUnit.SECONDS)
        }
    }

    @Test fun c3_forwardSecrecySwitchIsOnByDefaultCarriesTheExperimentalNoteAndSavesItsSetting() {
        grantStartPermissions()
        launch()
        assertRunning(false)
        fun saved() = NodeSwitches.forwardSecrecy(JSONObject(NodeController.settings()))
        // E-42: on by default, and the owner sees that it is experimental (S-5).
        assertTrue(view("forward_secrecy_enabled").isChecked)
        assertTrue(view("forward_secrecy_enabled").text.contains("experimental", ignoreCase = true))
        assertTrue(saved())
        try {
            view("start_network").click()
            assertRunning(true)
            await("forward secrecy on in node status") { NodeController.snapshot.optBoolean("forward_secrecy") }
            // Turning it off first asks: "Keep on" leaves it on, "Turn off" saves it.
            view("forward_secrecy_enabled").click()
            assertTrue(device.wait(Until.hasObject(By.text(NodeSwitches.FORWARD_SECRECY_OFF_TITLE)), 5000))
            settled(By.res("android", "button2"), "Keep on").click()
            assertTrue(device.wait(Until.gone(By.text(NodeSwitches.FORWARD_SECRECY_OFF_TITLE)), 5000))
            await("switch back on after Keep on") { view("forward_secrecy_enabled").isChecked }
            assertTrue(saved())
            view("forward_secrecy_enabled").click()
            assertTrue(device.wait(Until.hasObject(By.text(NodeSwitches.FORWARD_SECRECY_OFF_TITLE)), 5000))
            settled(By.res("android", "button1"), "Turn off").click()
            await("forward_secrecy saved off") { !saved() }
            assertRunning(true)
            await("forward secrecy off in node status") { !NodeController.snapshot.optBoolean("forward_secrecy") }
            assertFalse(view("forward_secrecy_enabled").isChecked)
            view("forward_secrecy_enabled").click()
            await("forward_secrecy saved on") { saved() }
            await("forward secrecy on again in node status") { NodeController.snapshot.optBoolean("forward_secrecy") }
        } finally {
            if (!saved()) NodeController.setSwitch(NodeSwitches.FORWARD_SECRECY, true).get(10, TimeUnit.SECONDS)
        }
    }

    /** E-54: what ended without the owner comes back when the app opens. What they stopped stays off. */
    @Test fun c4_theNetworkComesBackWhenTheAppOpensUntilTheOwnerStopsIt() {
        grantStartPermissions()
        launch()
        assertRunning(false)
        assertFalse(NodeController.networkWanted(context))
        view("start_network").click()
        assertRunning(true)
        device.pressHome()
        context.stopService(Intent(context, PathweftService::class.java))
        await("service ended") { !PathweftService.active && !NodeController.running }
        launch()
        assertRunning(true)
        // The same intent as a tap on Stop in the notification.
        device.pressHome()
        val shown = context.getSystemService(NotificationManager::class.java).activeNotifications
        shown.single { it.id == 1 }.notification.actions.single().actionIntent.send()
        await("service stopped") { !PathweftService.active && !NodeController.running }
        assertFalse(NodeController.networkWanted(context))
        launch()
        assertRunning(false)
    }

    @Test fun d_savedMessageControlsRequireNetworkAndOpenEmptyDialogs() {
        grantStartPermissions()
        // This test is about the forward-secrecy-off screen, so it names the switch off itself and
        // puts the saved settings back afterwards (c3 and a real install keep the default on).
        val original = NodeController.settings()
        assertTrue(NodeController.setSwitch(NodeSwitches.FORWARD_SECRECY, false).get(10, TimeUnit.SECONDS).optBoolean("ok"))
        try {
            savedMessageControlsBody()
        } finally {
            PathweftService.stopForGood(context)
            await("saved-message test service stopped") { !PathweftService.active && !NodeController.running }
            NodeController.submit("configure", JSONObject(original)).get(10, TimeUnit.SECONDS)
        }
    }

    private fun savedMessageControlsBody() {
        // Earlier tests in the same install (c3 now starts the node with forward secrecy on) may
        // leave an outbox file behind; remove it so the check below is about this tap only.
        File(context.filesDir, "pathweft/control.sock.outbox.json").delete()
        launch()
        assertRunning(false)
        view("queue_message").click()
        assertFalse(NodeController.running)
        assertFalse(File(context.filesDir, "pathweft/control.sock.outbox.json").exists())
        view("saved_outgoing").click()
        assertFalse(device.hasObject(By.text("No saved outgoing messages.")))
        view("start_network").click()
        assertRunning(true)
        view("saved_outgoing").click()
        assertTrue(device.wait(Until.hasObject(By.text("No saved outgoing messages.")), 5000))
        device.pressBack()
        assertTrue(device.wait(Until.gone(By.text("No saved outgoing messages.")), 5000))
        view("saved_incoming").click()
        assertTrue(device.wait(Until.hasObject(By.text("No saved incoming messages.")), 5000))
        device.pressBack()
        assertTrue(device.wait(Until.gone(By.text("No saved incoming messages.")), 5000))
        // Secure sessions with the real node: forward secrecy is saved off for this test, so the screen says so.
        view("secure_sessions").click()
        assertTrue(device.wait(Until.hasObject(By.text(RestartWording.DISABLED)), 5000))
        assertFalse(device.hasObject(By.clazz(android.widget.Switch::class.java.name).text("Ask me before a new session starts (strict)")))
        device.pressBack()
        assertTrue(device.wait(Until.gone(By.text(RestartWording.DISABLED)), 5000))
    }

    /**
     * App-filesystem durability, in two separate instrumentation runs (so two app processes):
     *   am instrument -e durability write  ...  queues a message that cannot be sent (no route);
     *   am instrument -e durability verify ...  in a new process, the same entry must still be queued.
     * Skipped unless the argument is given. Verify cancels/forgets the entry and restores settings.
     */
    @Test fun e_savedOutgoingSurvivesAppProcessRestart() {
        val phase = InstrumentationRegistry.getArguments().getString("durability")
        Assume.assumeTrue(phase == "write" || phase == "verify")
        grantStartPermissions()
        val marker = File(context.filesDir, "durability-test.json")
        if (phase == "write") {
            val original = NodeController.settings()
            val settings = JSONObject(original).put("contacts", org.json.JSONArray().put(TEST_CONTACT_KEY))
            assertTrue(NodeController.submit("configure", settings).get(10, TimeUnit.SECONDS).optBoolean("ok"))
            launch()
            view("start_network").click()
            assertRunning(true)
            val queued = NodeController.submit("queue", JSONObject().put("to", TEST_CONTACT_ID)
                .put("message", "durability check").put("ttl_ms", 3_600_000)).get(10, TimeUnit.SECONDS)
            assertTrue(queued.toString(), queued.optBoolean("ok"))
            val id = queued.getJSONObject("result").getString("message_id")
            marker.writeText(JSONObject().put("message_id", id).put("settings", original).toString())
        } else {
            val saved = JSONObject(marker.readText())
            val id = saved.getString("message_id")
            launch()
            view("start_network").click()
            assertRunning(true)
            val outbox = NodeController.submit("outbox").get(10, TimeUnit.SECONDS)
            assertTrue(outbox.toString(), outbox.optBoolean("ok"))
            val entries = outbox.getJSONObject("result").getJSONArray("entries")
            val entry = (0 until entries.length())
                .map { entries.getJSONObject(it) }
                .filter(SavedMessages::isMessage)
                .single { it.optString("message_id") == id }
            assertEquals("queued", entry.getString("state"))
            assertTrue(NodeController.submit("cancel", JSONObject().put("message_id", id)).get(10, TimeUnit.SECONDS).optBoolean("ok"))
            assertTrue(NodeController.submit("forget", JSONObject().put("message_id", id)).get(10, TimeUnit.SECONDS).optBoolean("ok"))
            assertTrue(NodeController.submit("configure", JSONObject(saved.getString("settings"))).get(10, TimeUnit.SECONDS).optBoolean("ok"))
            marker.delete()
        }
    }

    /** Name and show the own QR card, then add a contact from a pasted card after seeing its code, and rename it. */
    @Test fun f_contactCardQrAndAddFromPastedCard() {
        val settings = NodeController.settings()
        val preferences = context.getSharedPreferences("contacts", 0)
        val saved = listOf("names", "own_name").associateWith { preferences.getString(it, null) }
        preferences.edit().clear().commit()
        fun name() = ContactNames.read(context)[TEST_CONTACT_KEY]
        try {
            grantStartPermissions()
            launch()
            view("start_network").click()
            assertRunning(true)
            val listener = NodeController.snapshot.getString("listen")
            view("my_contact_card").click()
            settled(By.res(packageName, "contact_name"), "own name").text = "Test Phone"
            settled(By.res("android", "button1"), "Show my card").click()
            repeat(2) { time ->
                if (time > 0) view("my_contact_card").click() // The name is asked only once.
                assertTrue(device.wait(Until.hasObject(By.res(packageName, "contact_qr")), 5000))
                val card = settled(By.res(packageName, "contact_card_text"), "card text").text
                assertTrue(card, card.startsWith("pathweft:contact/2/") && card.endsWith("/Test-Phone"))
                if (time == 0) { // Turning the phone, for example to show the code, keeps the card open.
                    device.setOrientationLeft()
                    await("phone turned") { device.displayWidth > device.displayHeight }
                    settled(By.res(packageName, "contact_qr"), "card after turning")
                    device.setOrientationNatural()
                    await("phone turned back") { device.displayWidth < device.displayHeight }
                }
                settled(By.res("android", "button2"), "Close").click()
                assertTrue(device.wait(Until.gone(By.res(packageName, "contact_qr")), 5000))
            }

            view("add_contact").click()
            settled(By.res(packageName, "contact_card_input"), "card input").text = TEST_CONTACT_CARD
            settled(By.res("android", "button1"), "Check").click()
            // The safety code is a grid of six groups, read out as one text.
            val code = settled(By.res(packageName, "contact_code"), "verification code").contentDescription
            assertTrue(code, Regex("""Safety code: \d{5}(, \d{5}){5}""").matches(code))
            val label = view("contact_name")
            assertEquals("the name on their card", "tester", label.text)
            label.text = "Tess"
            settled(By.text("Add tester").clickable(true), "Add contact").click()
            val deadline = SystemClock.elapsedRealtime() + 5000
            while (!JSONObject(NodeController.settings()).getJSONArray("contacts").toString().contains(TEST_CONTACT_KEY)) {
                check(SystemClock.elapsedRealtime() < deadline) { "contact was not added" }
                SystemClock.sleep(50)
            }
            // Added live: the node kept running on the same listener (no restart).
            assertTrue(NodeController.running)
            assertEquals(listener, NodeController.snapshot.getString("listen"))
            await("name saved") { name() == "Tess" }
            // The list of people, then the page of the person, where Rename is in the menu at the top.
            view("contacts").click()
            view("person_list_row").click()
            view("person_block") // The menu offers Rename once the person was read.
            view("person_more").click()
            view("contact_rename").click()
            settled(By.res(packageName, "contact_name"), "new name").text = "Tessa"
            settled(By.res("android", "button1"), "Save").click()
            assertTrue(device.wait(Until.hasObject(By.res(packageName, "person_title").text("Tessa")), 5000))
            assertEquals("Tessa", name())
        } finally {
            device.setOrientationNatural()
            device.unfreezeRotation()
            NodeController.submit("configure", JSONObject(settings)).get(10, TimeUnit.SECONDS)
            preferences.edit().clear().apply { saved.forEach { (key, value) -> putString(key, value) } }.commit()
        }
    }

    /**
     * Add contact -> Scan opens the camera scanner, and Back returns without adding anything.
     * With -e scan_expect true (emulator started with the test card's QR as its virtual-scene poster),
     * waits for a real camera scan to reach the verification screen instead.
     */
    @Test fun g_scanOpensCameraAndReturns() {
        instrumentation.uiAutomation.grantRuntimePermission(packageName, Manifest.permission.CAMERA)
        val expectScan = InstrumentationRegistry.getArguments().getString("scan_expect") == "true"
        launch()
        view("add_contact").click()
        settled(By.res("android", "button3"), "Scan button").click()
        assertTrue("scanner did not open", device.wait(Until.hasObject(By.res(packageName, "scanner_hint")), 5000))
        if (expectScan) {
            val code = device.wait(Until.findObject(By.res(packageName, "contact_code")), 60_000)
                ?: error("no card scanned within 60 s")
            assertTrue(code.contentDescription, Regex("""Safety code: \d{5}(, \d{5}){5}""").matches(code.contentDescription))
            settled(By.text("Cancel"), "Cancel").click()
        } else {
            device.pressBack()
            assertTrue("scanner did not return to Add contact",
                device.wait(Until.hasObject(By.res(packageName, "add_contact")), 5000))
            assertFalse(device.hasObject(By.res(packageName, "contact_code")))
        }
    }

    /** Exercise the visible mailbox queue and app-owned settings on a disposable emulator. */
    @Test fun h_mailboxQueueSurvivesNetworkServiceRestart() {
        Assume.assumeTrue(InstrumentationRegistry.getArguments().getString("mailbox_smoke") == "true")
        grantStartPermissions()
        launch()
        assertRunning(false)
        val original = NodeController.settings()
        val label = UUID.randomUUID().toString()
        val text = "Android mailbox smoke test"
        fun submit(action: String, payload: JSONObject = JSONObject()): JSONObject {
            val response = NodeController.submit(action, payload).get(10, TimeUnit.SECONDS)
            assertTrue(response.toString(), response.optBoolean("ok"))
            return response.getJSONObject("result")
        }
        fun entries(): List<JSONObject> {
            val list = submit("outbox").getJSONArray("entries")
            return (0 until list.length()).map(list::getJSONObject).filter(SavedMessages::isMessage)
        }

        try {
            view("connection_settings").click()
            settled(By.res("android", "button3"), "Mailbox key").click()
            val title = By.text("Mailbox public key")
            assertTrue(device.wait(Until.hasObject(title), 5000))
            val mailboxKey = submit("mailbox_identity").getString("public_key")
            assertTrue(Regex("[0-9a-f]{128}").matches(mailboxKey))
            assertNotEquals(submit("identity").getString("public_key"), mailboxKey)
            assertTrue(device.hasObject(By.textContains(mailboxKey)))
            settled(By.res("android", "button2"), "Close mailbox key").click()
            assertTrue(device.wait(Until.gone(title), 5000))
            submit("configure", JSONObject().put("listen", "127.0.0.1:0")
                .put("contacts", JSONArray().put(TEST_CONTACT_KEY))
                .put("discovery", true)
                .put("protected_links", false)
                .put("forward_secrecy", false)
                .put("mailbox_client", JSONObject()
                    .put("relay", JSONObject().put("public_key", TEST_MAILBOX_RELAY_KEY))))
            view("start_network").click()
            assertRunning(true)
            val previous = entries().map { it.getString("message_id") }.toSet()

            view("recipient_id").text = TEST_CONTACT_ID
            view("message_text").text = text
            view("queue_mailbox").click()
            settled(By.res(packageName, "mailbox_deposit_label"), "Deposit label").text = label
            settled(By.res("android", "button1"), "Save via mailbox").click()
            await("mailbox entry persisted") { entries().any { it.getString("message_id") !in previous } }
            val first = entries().single { it.getString("message_id") !in previous }
            val id = first.getString("message_id")
            assertEquals(TEST_CONTACT_ID, first.getString("recipient"))
            assertTrue(first.has("mailbox"))
            assertTrue(first.isNull("receipt_id"))
            assertEquals(86_400_000L, first.getLong("expires_at_ms") - first.getLong("created_at_ms"))

            view("stop_network").click()
            assertRunning(false)
            view("start_network").click()
            assertRunning(true)
            val restored = entries().single { it.getString("message_id") == id }
            assertEquals(first.getLong("expires_at_ms"), restored.getLong("expires_at_ms"))
            assertTrue(restored.has("mailbox"))
            assertTrue(restored.isNull("receipt_id"))
            assertEquals(mailboxKey, submit("mailbox_identity").getString("public_key"))
            await("queued copy ready to forget") {
                entries().single { it.getString("message_id") == id }.getString("state") == "unconfirmed"
            }
            submit("forget", JSONObject().put("message_id", id))
        } finally {
            PathweftService.stopForGood(context)
            assertRunning(false)
            submit("configure", JSONObject(original))
        }
    }

    /**
     * Feeds on a personal phone: the Feeds button needs a running network; a pasted feed card is followed,
     * listed, read ("No posts yet.") and unfollowed after a confirmation; a contact card is refused with the
     * node's error and nothing is followed. The node starts with a private feed store that never serves.
     */
    @Test fun i_feedsDialogFollowsReadsAndUnfollowsAndRefusesAContactCard() {
        wakeAndVerifyUnlocked()
        grantStartPermissions()
        launch()
        assertRunning(false)
        fun feedList(): JSONArray {
            val response = NodeController.submit("feed_list").get(10, TimeUnit.SECONDS)
            assertTrue(response.toString(), response.optBoolean("ok"))
            return response.getJSONArray("result")
        }
        fun closeDialog() = settled(By.res("android", "button2"), "dialog Close/Cancel").click()

        view("feeds").click()
        val notice = settled(By.res(packageName, "feeds_notice"), "start-the-network notice")
        assertTrue(notice.text, notice.text.contains("Start the network first"))
        closeDialog()
        assertTrue(device.wait(Until.gone(By.res(packageName, "feeds_notice")), 5000))

        view("start_network").click()
        assertRunning(true)
        try {
            await("feeds in node status") { NodeController.snapshot.optJSONObject("feeds") != null }
            val feeds = NodeController.snapshot.getJSONObject("feeds")
            assertTrue(feeds.toString(), feeds.optBoolean("enabled"))
            assertFalse(feeds.getBoolean("serve_neighbours"))
            assertTrue(feeds.getBoolean("trusted_wall_clock"))
            assertEquals(0, feeds.getJSONArray("sync_from").length())
            assertEquals(0, feedList().length())

            view("feeds").click()
            assertTrue(settled(By.res(packageName, "feeds_empty"), "empty feeds list").text.contains("not following"))
            settled(By.res("android", "button1"), "Follow a feed").click()
            settled(By.res(packageName, "feed_card_input"), "feed card input").text = TEST_FEED_CARD
            settled(By.res("android", "button1"), "Follow").click()
            val row = settled(By.res(packageName, "feed_row"), "followed feed row")
            assertEquals("news \u00b7 0 posts", row.text)
            assertEquals(1, feedList().length())

            row.click()
            assertEquals("No posts yet.", settled(By.res(packageName, "feed_no_posts"), "no posts yet").text)
            assertFalse(device.hasObject(By.res(packageName, "feed_post")))
            settled(By.res("android", "button3"), "Unfollow").click()
            assertTrue(device.wait(Until.hasObject(By.text("Unfollow this feed?")), 5000))
            // Cancel keeps the feed.
            settled(By.res("android", "button2"), "Cancel").click()
            settled(By.res(packageName, "feed_no_posts"), "read dialog after Cancel")
            assertEquals(1, feedList().length())
            settled(By.res("android", "button3"), "Unfollow").click()
            assertTrue(device.wait(Until.hasObject(By.text("Unfollow this feed?")), 5000))
            settled(By.res("android", "button1"), "confirm Unfollow").click()
            settled(By.res(packageName, "feeds_empty"), "empty feeds list after unfollow")
            assertEquals(0, feedList().length())

            // A contact card is not a feed card: the node's message is shown and the dialog stays open.
            settled(By.res("android", "button1"), "Follow a feed").click()
            settled(By.res(packageName, "feed_card_input"), "feed card input").text = TEST_CONTACT_CARD
            settled(By.res("android", "button1"), "Follow").click()
            val problem = settled(By.res(packageName, "feeds_error").textContains("feed card"), "refusal message")
            assertTrue(problem.text, problem.text.isNotEmpty())
            assertTrue(device.hasObject(By.res(packageName, "feed_card_input")))
            assertEquals(0, feedList().length())
            closeDialog()
        } finally {
            if (NodeController.running) NodeController.submit("feed_unfollow",
                JSONObject().put("key", TEST_FEED_KEY)).get(10, TimeUnit.SECONDS)
        }
    }

    /**
     * "Catch-up relays" in Connection settings: one address per line, saved as feeds.sync_from and shown again
     * next time, an invalid line is refused inside the dialog without changing the saved settings, and the
     * running node reports the relays. Relays are loopback ports, so no other device is contacted.
     */
    @Test fun j_catchUpRelaysPersistAndRejectAnInvalidLine() {
        wakeAndVerifyUnlocked()
        grantStartPermissions()
        launch()
        assertRunning(false)
        val original = NodeController.settings()
        fun saved(): List<String> = CatchupRelays.relaysIn(JSONObject(NodeController.settings()))
        fun apply() = settled(By.res("android", "button1"), "dialog Apply button").click()
        try {
            view("connection_settings").click()
            val field = settled(By.res(packageName, "catchup_relays"), "catch-up relays field")
            assertTrue(device.hasObject(By.res(packageName, "catchup_relays_help")
                .text("Relays you choose here will learn which feeds you follow.")))
            // An invalid line stays in the dialog with a message and changes nothing.
            field.text = "relay.example.org:47001"
            apply()
            val problem = settled(By.res(packageName, "catchup_relays_error").textContains("Line 1"), "invalid line message")
            assertTrue(problem.text, problem.text.isNotEmpty())
            assertTrue(device.hasObject(By.res(packageName, "settings_json")))
            assertEquals(original, NodeController.settings())
            // Valid lines are saved without touching the rest of the settings.
            settled(By.res(packageName, "catchup_relays"), "catch-up relays field").text = "127.0.0.1:9\n\n127.0.0.1:19\n"
            apply()
            await("catch-up relays saved") { saved() == listOf("127.0.0.1:9", "127.0.0.1:19") }
            val before = JSONObject(original)
            val now = JSONObject(NodeController.settings())
            before.keys().forEach { assertEquals(it, before.get(it).toString(), now.get(it).toString()) }
            assertEquals(setOf("feeds"), now.keys().asSequence().toSet() - before.keys().asSequence().toSet())
            assertTrue(device.wait(Until.gone(By.res(packageName, "catchup_relays")), 5000))

            // They are shown again, and the JSON editor leaves them to their own field.
            view("connection_settings").click()
            assertEquals("127.0.0.1:9\n127.0.0.1:19", settled(By.res(packageName, "catchup_relays"), "saved relays").text)
            assertFalse(settled(By.res(packageName, "settings_json"), "settings JSON").text.contains("sync_from"))
            settled(By.res("android", "button2"), "Cancel").click()
            assertTrue(device.wait(Until.gone(By.res(packageName, "catchup_relays")), 5000))

            view("start_network").click()
            assertRunning(true)
            await("catch-up relays in node status") {
                NodeController.snapshot.optJSONObject("feeds")?.optJSONArray("sync_from")?.length() == 2 }
            val feeds = NodeController.snapshot.getJSONObject("feeds")
            assertEquals(listOf("127.0.0.1:9", "127.0.0.1:19"),
                (0 until feeds.getJSONArray("sync_from").length()).map { feeds.getJSONArray("sync_from").getString(it) })
            assertFalse(feeds.getBoolean("serve_neighbours"))

            // Emptying the field turns catch-up off again (the default).
            view("connection_settings").click()
            settled(By.res(packageName, "catchup_relays"), "catch-up relays field").text = ""
            apply()
            await("catch-up relays cleared") { saved().isEmpty() && !JSONObject(NodeController.settings()).has("feeds") }
            assertRunning(true)
        } finally {
            PathweftService.stopForGood(context)
            await("service stopped") { !PathweftService.active && !NodeController.running }
            NodeController.submit("configure", JSONObject(original)).get(10, TimeUnit.SECONDS)
        }
    }

    /**
     * Identity v2: an app whose saved identity is an older single-key one still opens, explains itself and
     * sets the old files aside only when the owner says so. Opt-in (`-e old_identity true`) because it replaces
     * the app's identity for the length of the test: the real identity, its state files, the saved settings and the
     * app approvals are moved to a backup folder first and put back at the end. Run on a disposable device only.
     *   plant a version 1 identity.key -> open the app -> "Older identity" dialog -> Not now (nothing changes,
     *   status line shown) -> the status line's button reopens the dialog -> Start fresh -> the old file is in an
     *   old-identity-* folder, a two-key identity exists, and the network starts.
     */
    @Test fun k_olderIdentityDialogNotNowThenStartFresh() {
        Assume.assumeTrue(InstrumentationRegistry.getArguments().getString("old_identity") == "true")
        wakeAndVerifyUnlocked()
        grantStartPermissions()
        NodeController.initialize(context)
        check(!NodeController.running && !PathweftService.active) { "Stop Pathweft before this test" }
        // Let the first identity load finish, so the state folder and the real identity file exist before files move.
        assertTrue(NodeController.submit("identity").get(10, TimeUnit.SECONDS).optBoolean("ok"))
        val state = File(context.filesDir, "pathweft")
        val backup = File(context.filesDir, "old-identity-test-backup")
        check(!backup.exists()) { "A previous run left $backup; put its files back into $state first" }
        fun isIdentityState(file: File) = file.isFile && (file.name.endsWith(".key") || listOf(
            ".inbox.json", ".outbox.json", ".discovery.json", ".apps.json", ".mailbox.json", ".mailbox-client.json")
            .any { file.name.contains(it) })
        fun archives() = state.listFiles { file -> file.isDirectory && file.name.startsWith("old-identity-") }.orEmpty().toSet()
        val archivesBefore = archives()
        val settingsPrefs = context.getSharedPreferences("node", 0)
        val approvalPrefs = context.getSharedPreferences("app_access", 0)
        val originalSettings = settingsPrefs.getString("settings", null)
        val originalApprovals = approvalPrefs.getString("records", null)
        assertTrue(backup.mkdir())
        try {
            for (file in state.listFiles().orEmpty().filter(::isIdentityState)) assertTrue(file.renameTo(File(backup, file.name)))
            // Plant the old file exactly as an older app version wrote it (owner-only, like the real one).
            val planted = File(state, "identity.key")
            planted.writeText(OLD_IDENTITY_FILE)
            android.system.Os.chmod(planted.path, 384)
            assertTrue(settingsPrefs.edit().putString("settings", DEFAULT_TEST_SETTINGS).commit())
            // An app approval made under the old identity: Start fresh must set it aside, not delete it.
            val oldApprovals = """{"org.example.old":{"signers":["aa"],"installed_at":1,"contacts":["${"0".repeat(64)}"]}}"""
            assertTrue(approvalPrefs.edit().putString("records", oldApprovals).commit())

            context.startActivity(Intent(context, SettingsActivity::class.java)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
            // The app opens and shows the dialog by itself instead of failing.
            assertTrue("Missing dialog: Older identity", device.wait(Until.hasObject(By.text("Older identity")), 15_000))
            assertTrue(device.hasObject(By.text("This app was created with an older single-key identity, which cannot be used " +
                "any more. Start fresh? Saved messages, contacts and app approvals tied to the old identity will be set aside, not deleted.")))
            assertTrue(NodeController.oldIdentity)

            // Not now: nothing is touched, and a status line stays on the main screen.
            settled(By.res("android", "button2"), "Not now").click()
            assertTrue(device.wait(Until.gone(By.text("Older identity")), 5000))
            assertEquals("Older identity not archived \u2014 start fresh to use Pathweft", view("old_identity_status").text)
            assertEquals(OLD_IDENTITY_FILE, planted.readText())
            assertEquals(archivesBefore, archives())
            // Starting the network offers the dialog again instead of failing with the node's error.
            view("start_network").click()
            assertTrue(device.wait(Until.hasObject(By.text("Older identity")), 5000))
            settled(By.res("android", "button2"), "Not now").click()
            assertTrue(device.wait(Until.gone(By.text("Older identity")), 5000))
            assertFalse(NodeController.running)

            // The status line's button opens the dialog again; Start fresh sets the old files aside.
            view("old_identity_review").click()
            assertTrue(device.wait(Until.hasObject(By.text("Older identity")), 5000))
            settled(By.res("android", "button1"), "Start fresh").click()
            assertTrue(device.wait(Until.gone(By.text("Older identity")), 5000))
            val deadline = SystemClock.elapsedRealtime() + 15_000
            while (NodeController.oldIdentity || NodeController.publicIdentity.optString("public_key").isEmpty()) {
                check(SystemClock.elapsedRealtime() < deadline) { "No new identity: ${NodeController.lastMessage}" }
                SystemClock.sleep(100)
            }
            val created = (archives() - archivesBefore).single()
            assertTrue(created.name, created.name.startsWith("old-identity-"))
            // Nothing was deleted: the old file is in the archive folder byte for byte.
            assertEquals(OLD_IDENTITY_FILE, File(created, "identity.key").readText())
            // A fresh two-key identity exists, and the app says where the old files went.
            val fresh = File(state, "identity.key").readText()
            assertTrue(fresh, fresh.contains("\"version\":2") && !fresh.contains("secret_key"))
            assertEquals(128, NodeController.publicIdentity.getString("public_key").length)
            assertEquals(64, NodeController.publicIdentity.getString("id").length)
            assertTrue(device.wait(Until.gone(By.res(packageName, "old_identity_status")), 5000))
            // The old approval is kept under its own key and the live registry starts empty.
            assertEquals("{}", approvalPrefs.getString("records", null))
            assertEquals(oldApprovals, approvalPrefs.getString("set_aside_" + created.name, null))
            assertTrue(device.wait(Until.hasObject(resultLine().textContains(created.name)), 5000))

            // The app starts normally with the new identity.
            view("start_network").click()
            assertRunning(true)
        } finally {
            // Always put the real files back, even when the service takes long to stop.
            try {
                PathweftService.stopForGood(context)
                await("service stopped") { !PathweftService.active && !NodeController.running }
            } finally {
                // Remove only what this test created, then put the real files back.
                state.listFiles().orEmpty().filter(::isIdentityState).forEach { it.delete() }
                (archives() - archivesBefore).forEach { it.deleteRecursively() }
                for (file in backup.listFiles().orEmpty()) file.renameTo(File(state, file.name))
                backup.delete()
                settingsPrefs.edit().apply { if (originalSettings == null) remove("settings") else putString("settings", originalSettings) }.commit()
                approvalPrefs.edit().apply {
                    approvalPrefs.all.keys.filter { it.startsWith("set_aside_") }.forEach { remove(it) }
                    if (originalApprovals == null) remove("records") else putString("records", originalApprovals)
                }.commit()
                NodeController.submit("identity").get(10, TimeUnit.SECONDS)
            }
        }
    }

    /** Mailbox dialog requires a running network and keeps invalid pasted invite cards open with an error. */
    @Test fun l_mailboxDialogRequiresNetworkAndRejectsInvalidInviteCard() {
        wakeAndVerifyUnlocked()
        grantStartPermissions()
        launch()
        assertRunning(false)

        view("mailbox").click()
        val notice = settled(By.res(packageName, "mailbox_notice"), "mailbox network notice")
        assertTrue(notice.text, notice.text.contains("Start the network first"))
        settled(By.res("android", "button2"), "Close").click()
        assertTrue(device.wait(Until.gone(By.res(packageName, "mailbox_notice")), 5000))

        view("start_network").click()
        assertRunning(true)

        view("mailbox").click()
        assertTrue(settled(By.res(packageName, "mailbox_empty"), "empty mailbox dialog")
            .text.contains("No offline mailbox configured yet"))
        settled(By.res("android", "button1"), "Redeem invite").click()
        settled(By.res(packageName, "mailbox_invite_input"), "invite card input").text = TEST_CONTACT_CARD
        settled(By.res("android", "button1"), "Redeem").click()
        val problem = settled(By.res(packageName, "mailbox_error"), "invite error text")
        assertTrue(problem.text, problem.text.isNotEmpty())
        assertTrue(device.hasObject(By.res(packageName, "mailbox_invite_input")))
        settled(By.res("android", "button2"), "Cancel").click()
    }

    /**
     * Opt-in live invite-code UI check (`-e mailbox_invite_card <card>`): redeems a real one-time
     * invite from the Mailbox dialog, adds an extra deposit label, removes it, leaves the mailbox, and
     * restores prior client state, mailbox key and settings on teardown.
     */
    @Test fun m_mailboxDialogRedeemsLiveInviteAndManagesLabels() {
        val inviteCard = InstrumentationRegistry.getArguments().getString("mailbox_invite_card")
        Assume.assumeTrue(!inviteCard.isNullOrEmpty())
        val useProtectedLinks = InstrumentationRegistry.getArguments().getString("mailbox_protected_links") == "true"
        wakeAndVerifyUnlocked()
        grantStartPermissions()
        NodeController.initialize(context)
        assertTrue(NodeController.submit("identity").get(10, TimeUnit.SECONDS).optBoolean("ok"))

        val originalSettings = NodeController.settings()
        val stateDir = File(context.filesDir, "pathweft")
        val clientState = File(stateDir, "control.sock.mailbox-client.json")
        val clientStateBackup = if (clientState.exists()) clientState.readBytes() else null
        // Leave deletes the mailbox key, so keep it and put it back afterwards (S-25).
        val mailboxKey = File(stateDir, "mailbox.key")
        val mailboxKeyBackup = if (mailboxKey.exists()) mailboxKey.readBytes() else null

        try {
            PathweftService.stopForGood(context)
            await("service stopped before live mailbox invite UI test") {
                !PathweftService.active && !NodeController.running
            }
            if (clientState.exists()) assertTrue(clientState.delete())
            val cleanSettings = JSONObject()
                .put("name", "Android")
                .put("listen", "127.0.0.1:0")
                .put("relay", true)
                .put("contacts", JSONArray())
                .put("routes", JSONArray())
                .put("protected_links", useProtectedLinks)
                .put("forward_secrecy", false)
                .put("discovery", false)
            assertTrue(NodeController.submit("configure", cleanSettings).get(10, TimeUnit.SECONDS).optBoolean("ok"))

            launch()
            view("start_network").click()
            assertRunning(true)

            view("mailbox").click()
            assertTrue(settled(By.res(packageName, "mailbox_empty"), "empty mailbox dialog")
                .text.contains("No offline mailbox configured yet"))
            settled(By.res("android", "button1"), "Redeem invite").click()
            settled(By.res(packageName, "mailbox_invite_input"), "invite card input").text = inviteCard!!
            settled(By.res("android", "button1"), "Redeem").click()
            // S-25: the relay is shown before redeeming; confirm it.
            assertTrue(settled(By.res("android", "message"), "redeem confirmation").text.contains("Relay "))
            settled(By.res("android", "button1"), "Redeem (confirm)").click()

            assertNotNull("mailbox status did not appear after redeem",
                device.wait(Until.findObject(By.res(packageName, "mailbox_status")), 15_000))
            val redeemedStatus = settled(By.res(packageName, "mailbox_status"), "redeemed mailbox status").text
            assertTrue(redeemedStatus, redeemedStatus.contains("Mailbox account active (invite redeemed)"))
            assertTrue(redeemedStatus, redeemedStatus.contains("Labels used: 0 /"))

            settled(By.res("android", "button3"), "Add label").click()
            assertNotNull("deposit label row did not appear after add",
                device.wait(Until.findObject(By.res(packageName, "mailbox_label_row")), 15_000))
            val afterAdd = settled(By.res(packageName, "mailbox_status"), "mailbox status after add").text
            assertTrue(afterAdd, afterAdd.contains("Labels used: 1 /"))

            settled(By.res(packageName, "mailbox_label_row"), "deposit label row").click()
            assertTrue("Missing Deposit label dialog", device.wait(Until.hasObject(By.text("Deposit label")), 5000))
            settled(By.res("android", "button3"), "Remove label").click()
            assertTrue("Missing Remove confirmation dialog", device.wait(Until.hasObject(By.text("Remove deposit label?")), 5000))
            settled(By.res("android", "button1"), "confirm Remove").click()

            assertTrue("deposit label row did not disappear",
                device.wait(Until.gone(By.res(packageName, "mailbox_label_row")), 15_000))
            assertTrue("label count did not return to zero",
                device.wait(Until.hasObject(By.res(packageName, "mailbox_status").textContains("Labels used: 0 /")), 15_000))

            // S-25: leave the mailbox, after reading what it does.
            settled(By.res(packageName, "mailbox_leave"), "Leave this mailbox").click()
            assertTrue("Missing Leave confirmation dialog", device.wait(Until.hasObject(By.text("Leave this mailbox?")), 5000))
            settled(By.res("android", "button1"), "confirm Leave").click()
            assertNotNull("empty mailbox dialog did not return after leaving",
                device.wait(Until.findObject(By.res(packageName, "mailbox_empty")), 15_000))
            assertTrue(settled(By.res(packageName, "mailbox_empty"), "empty mailbox dialog after leave")
                .text.contains("No offline mailbox configured yet"))
            assertFalse("client state remained after leaving", clientState.exists())
            assertFalse("mailbox key remained after leaving", mailboxKey.exists())
            settled(By.res("android", "button2"), "Close").click()
            assertTrue(device.wait(Until.gone(By.res(packageName, "mailbox_empty")), 5000))
        } finally {
            try {
                PathweftService.stopForGood(context)
                await("service stopped after live mailbox invite UI test") {
                    !PathweftService.active && !NodeController.running
                }
            } finally {
                if (clientStateBackup != null) {
                    clientState.writeBytes(clientStateBackup)
                    android.system.Os.chmod(clientState.path, 384)
                } else if (clientState.exists()) {
                    clientState.delete()
                }
                if (mailboxKeyBackup != null) {
                    mailboxKey.writeBytes(mailboxKeyBackup)
                    android.system.Os.chmod(mailboxKey.path, 384)
                }
                NodeController.submit("configure", JSONObject(originalSettings)).get(10, TimeUnit.SECONDS)
            }
        }
    }

    /** The list of people, the page of the person, and Mailbox drop-off in its menu at the top. */
    private fun openMailboxDrop() {
        view("contacts").click()
        view("person_list_row").click()
        view("person_block") // The menu offers Mailbox drop-off once the person was read.
        view("person_more").click()
        view("contact_mailbox_drop").click()
    }

    @Test fun n_contactMailboxDropNeedsRunningNetwork() = withMailboxDropContact {
        openMailboxDrop()
        assertTrue(view("contact_mailbox_drop_status").text.contains("Start the network first"))
        assertFalse(device.hasObject(By.text("Set manual target")))
        device.pressBack()
        device.pressBack()
        device.pressBack()
    }

    @Test fun o_contactMailboxDropSetsAndClearsTargetAndDisablesRetry() = withMailboxDropContact {
        view("start_network").click()
        assertRunning(true)

        val contact = JSONObject().put("contact", TEST_CONTACT_ID)
        val initial = mailboxDropRequest("mailbox_drop_status", contact)
        assertEquals("unset", initial.getString("source"))
        try {
            openMailboxDrop()
            fun statusHas(words: String) {
                // The dialog is rebuilt after each action, so its scroll view can go away between
                // the check and the scroll; that is not a failure.
                try { scrollToTop() } catch (_: UiObjectNotFoundException) {}
                assertTrue(device.wait(Until.hasObject(
                    By.res(packageName, "contact_mailbox_drop_status").textContains(words),
                ), 5000))
            }
            fun action(title: String): UiObject2 {
                val selector = By.text(title)
                if (!device.hasObject(selector)) {
                    UiScrollable(UiSelector().scrollable(true)).scrollIntoView(UiSelector().text(title))
                }
                return settled(selector, title)
            }
            statusHas("Latest outgoing update: none")
            assertFalse(action("Retry last update").isEnabled)
            scrollToTop()
            action("Set manual target").click()
            val label = UUID.randomUUID().toString()
            view("contact_mailbox_drop_relay_key").text = TEST_MAILBOX_RELAY_KEY
            view("contact_mailbox_drop_address").text = requireNotNull(InetAddress.getLoopbackAddress().hostAddress).let {
                if (':' in it) "[$it]:47001" else "$it:47001"
            }
            view("contact_mailbox_drop_label").text = label
            settled(By.res("android", "button1"), "Save manual target").click()
            statusHas("Source: set by you")
            assertTrue(view("contact_mailbox_drop_status").text.contains(label))
            assertFalse(mailboxDropRequest("mailbox_drop_status", contact).isNull("target"))

            action("Clear target").click()
            statusHas("You paused automatic drop-off")
            assertTrue(view("contact_mailbox_drop_status").text.contains("Usable target: none"))
            assertFalse(action("Retry last update").isEnabled)
            device.pressBack()
            device.pressBack()
            device.pressBack()
        } finally {
            mailboxDropRequest("mailbox_drop_automatic", contact)
        }
    }

    private fun withMailboxDropContact(test: () -> Unit) {
        grantStartPermissions()
        launch()
        assertRunning(false)
        val original = NodeController.settings()
        try {
            mailboxDropRequest("configure", JSONObject(DEFAULT_TEST_SETTINGS)
                .put("contacts", JSONArray().put(TEST_CONTACT_KEY)))
            test()
        } finally {
            PathweftService.stopForGood(context)
            await("mailbox drop test service stopped") { !PathweftService.active && !NodeController.running }
            mailboxDropRequest("configure", JSONObject(original))
        }
    }

    private fun mailboxDropRequest(command: String, payload: JSONObject): JSONObject {
        val response = NodeController.submit(command, payload).get(10, TimeUnit.SECONDS)
        assertTrue(response.optString("error"), response.optBoolean("ok"))
        return response.getJSONObject("result")
    }

    private companion object {
        const val LOCAL_NETWORK = "android.permission.ACCESS_LOCAL_NETWORK"
        // Fixed two-key (identity v2) test identities, public data only, made from seeds 0x11.. and 0x22.. with
        // scripts/identity_v2_reference.py and the card checksum of docs/identity-v2-spec.md, and checked with
        // `pathweft contact parse`. A public key is 128 hex characters; a node ID is still 64. Nothing is ever sent
        // to them because no route exists.
        const val TEST_CONTACT_KEY = "b27ea1fffe635725ef4748e2e990c9ba3be8eb8087443c602a4fbdf43132065e3339ee5bc85e982fc3223a66d9e55b1276e41a94746402ae8531c76cead3eb69"
        const val TEST_CONTACT_ID = "d21a63e356374198df8dc5f30f0b4c2087aff4bb43242f8730256d2574ed37f6"
        const val TEST_CONTACT_CARD = "pathweft:contact/2/b27ea1fffe635725ef4748e2e990c9ba3be8eb8087443c602a4fbdf43132065e3339ee5bc85e982fc3223a66d9e55b1276e41a94746402ae8531c76cead3eb69/afae/tester"
        // A fixed public feed key (RFC 8032 test vector 1) with a valid card checksum; nobody publishes to it.
        const val TEST_FEED_KEY = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
        const val TEST_FEED_CARD = "pathweft:feed/1/d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a/4f42/news"
        const val TEST_MAILBOX_RELAY_KEY = "34ccb62d497c118bd4c3f4ccaabec8f4ba71f5d7752a4175889e33a525010e3cd7421f58ab3206b061d48d1480c22e1a7495a9b5f5b540d46edcbc0ebaf9becb"
        // The version 1 identity file an older app version left behind: a bare X25519 secret.
        const val OLD_IDENTITY_FILE = """{"version":1,"secret_key":"0102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f20"}"""
        const val DEFAULT_TEST_SETTINGS = """{"name":"Android","listen":"127.0.0.1:0","relay":true,"contacts":[],"routes":[],"protected_links":false,"forward_secrecy":false,"discovery":false}"""
    }
}
