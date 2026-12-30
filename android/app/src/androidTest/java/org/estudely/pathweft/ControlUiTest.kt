package org.estudely.pathweft

import android.Manifest
import android.app.KeyguardManager
import android.app.NotificationManager
import android.content.ClipData
import android.content.ClipboardManager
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
        // A long page can leave a control half-hidden under the status bar after an earlier scroll; the tap
        // would then land on the system bar and be lost. Controls at the top of the page are reached from the top.
        if (found.visibleBounds.top < 100 && device.hasObject(By.scrollable(true))) {
            scrollToTop()
            return settled(selector, "view $name")
        }
        return found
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
        val deadline = SystemClock.elapsedRealtime() + 5000
        var shown = false
        while (!shown && SystemClock.elapsedRealtime() < deadline) {
            if (device.hasObject(By.res(packageName, "network_status"))) {
                scrollToTop()
                val selector = By.res(packageName, "network_status")
                    .textStartsWith(if (running) "Running" else "Network stopped")
                shown = device.wait(Until.hasObject(selector), 500)
            } else if (device.hasObject(By.res(packageName, "network_switch"))) {
                shown = device.hasObject(By.res(packageName, "network_switch").checked(running)) &&
                    device.hasObject(By.res(packageName, "network_line")
                        .textStartsWith(if (running) "On" else "Off."))
            } else {
                SystemClock.sleep(100)
            }
        }
        assertTrue("expected running=$running; node=${NodeController.running} service=${PathweftService.active} " +
            "status='${device.findObject(By.res(packageName, "network_status"))?.text}' " +
            "line='${device.findObject(By.res(packageName, "network_line"))?.text}' " +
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
        if (Build.VERSION.SDK_INT >= 31) listOf(BlePermissions.CONNECT, BlePermissions.ADVERTISE, BlePermissions.SCAN)
            .forEach { instrumentation.uiAutomation.grantRuntimePermission(packageName, it) }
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
    /** Opens the Network screen, whose switch starts and stops the network (E-120). */
    private fun launchMain() {
        context.startActivity(Intent(context, MainActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        assertTrue(device.wait(Until.hasObject(By.res(packageName, "network_switch")), 5000))
    }

    /** Opens Developer & advanced below Settings (E-120). */
    private fun launch() {
        context.startActivity(Intent(context, SettingsActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        assertTrue(device.wait(Until.hasObject(By.res(packageName, "raw_settings_title")), 5000))
    }

    /** Starts Pathweft directly through its service for tests about the screens below Settings. */
    private fun startNetworkService() {
        context.startForegroundService(Intent(context, PathweftService::class.java))
        await("running") { NodeController.running && PathweftService.active }
    }
    @After fun stopTestService() {
        PathweftService.stopForGood(context)
        await("test service stopped") { !PathweftService.active && !NodeController.running }
        NodeSwitches.setChoicesForTest(false)
    }

    /** Android 17+, fresh install only. Runs first: the other tests grant access. Refuses twice, then checks the Settings path. */
    @Test fun a0_localNetworkExplanationRefusalAndSettingsPath() {
        Assume.assumeTrue(Build.VERSION.SDK_INT >= 37)
        Assume.assumeTrue(context.checkSelfPermission(LOCAL_NETWORK) == PackageManager.PERMISSION_DENIED)
        if (Build.VERSION.SDK_INT >= 31) listOf(BlePermissions.CONNECT, BlePermissions.ADVERTISE, BlePermissions.SCAN)
            .forEach { instrumentation.uiAutomation.grantRuntimePermission(packageName, it) }
        launchMain()
        val needLocal = context.getString(R.string.network_need_local_network)
        fun expectRefusalNotice() {
            assertTrue(device.wait(Until.hasObject(By.text(needLocal)), 5000))
            assertFalse(NodeController.running)
        }
        // No question of our own (D-122): Android's prompt comes at once. Refused twice.
        repeat(2) {
            view("network_switch").click()
            // The second prompt offers "Don't allow" with a different ID: deny and don't ask again.
            settled(By.res(Pattern.compile(
                "com\\.android\\.permissioncontroller:id/permission_deny(_and_dont_ask_again)?_button")),
                "Android's local network prompt").click()
            expectRefusalNotice()
        }
        // Android no longer asks: the app offers Settings instead.
        view("network_switch").click()
        assertTrue("Missing dialog: Local connections are turned off",
            device.wait(Until.hasObject(By.text("Local connections are turned off")), 5000))
        settled(By.res("android", "button1"), "Open settings").click()
        assertTrue(device.wait(Until.gone(By.text("Local connections are turned off")), 5000))
        assertTrue(device.wait(Until.hasObject(By.pkg("com.android.settings")), 5000))
        device.pressBack()
        instrumentation.uiAutomation.grantRuntimePermission(packageName, LOCAL_NETWORK)
        launchMain()
        assertTrue(device.wait(Until.gone(By.text(needLocal)), 5000))
    }

    @Test fun a_permissionDenialRelayAlwaysOnAndBackgroundLifecycle() {
        // This test deliberately requires a fresh install, rather than silently
        // granting permissions or resetting a real user's app state.
        Assume.assumeTrue(Build.VERSION.SDK_INT == 36)
        // The Network switch also asks for Bluetooth on a fresh install; grant only those, so the
        // notification question below still comes up as on a fresh install.
        listOf(BlePermissions.CONNECT, BlePermissions.ADVERTISE, BlePermissions.SCAN)
            .forEach { instrumentation.uiAutomation.grantRuntimePermission(packageName, it) }
        launchMain()
        await("identity") { NodeController.publicIdentity.optString("id").length == 64 }
        val identity = NodeController.publicIdentity.toString()
        assertEquals(PackageManager.PERMISSION_DENIED, context.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS))
        view("network_switch").click()
        settled(By.res("com.android.permissioncontroller", "permission_deny_button"),
            "notification permission dialog on a fresh install").click()
        assertRunning(true)
        assertEquals(PackageManager.PERMISSION_DENIED, context.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS))
        // Passing on is always on (D-108): there is no switch for it.
        assertTrue(NodeController.snapshot.optBoolean("relay", false))
        device.pressHome()
        assertTrue(NodeController.running && PathweftService.active)
        launchMain()
        view("network_switch").click()
        assertRunning(false)
        assertFalse(File(context.filesDir, "pathweft/control.sock").exists())
        view("network_switch").click()
        assertRunning(true)
        assertTrue(NodeController.snapshot.optBoolean("relay", false))
        assertEquals(identity, NodeController.publicIdentity.toString())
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
        launchMain()
        view("network_switch").click()
        assertRunning(true)
        launch()
        val listener = NodeController.snapshot.getString("listen")
        // Clear the previous error before checking the second application.
        NodeController.submit("settings").get(5, TimeUnit.SECONDS)
        applyInvalid()
        assertRunning(true)
        assertEquals(listener, NodeController.snapshot.getString("listen"))
    }

    @Test fun c_buttonsKeepTheirPositionWhenTheNetworkStarts() {
        grantStartPermissions()
        launchMain()
        assertRunning(false)
        val stopped = view("network_switch").visibleBounds
        view("network_switch").click()
        assertRunning(true)
        assertEquals(stopped, view("network_switch").visibleBounds)
        view("network_switch").click()
        assertRunning(false)
        assertEquals(stopped, view("network_switch").visibleBounds)
    }

    /** E-119, D-129: no switch here, and neither an older version's saved `false` nor the raw editor turns them off. */
    @Test fun c1_pathsProtectedLinksAndChangingKeysAreAlwaysOn() {
        grantStartPermissions()
        val prefs = context.getSharedPreferences("node", 0)
        val original = prefs.getString("settings", null)
        val adapterSocket = File(context.filesDir, "pathweft/adapter.sock")
        fun allOn(what: String) = await(what) {
            val status = NodeController.snapshot
            status.optJSONObject("discovery")?.optBoolean("enabled") == true && status.optBoolean("protected_links") &&
                !status.optBoolean("public_relay") && status.optBoolean("forward_secrecy") && adapterSocket.exists()
        }
        try {
            val old = JSONObject(NodeController.settings())
                .put("discovery", false).put("protected_links", false).put("forward_secrecy", false)
            assertTrue(prefs.edit().putString("settings", old.toString()).commit())
            launchMain()
            assertRunning(false)
            view("network_switch").click()
            assertRunning(true)
            allOn("all three on after an older version saved them off")
            launch()
            view("connection_settings").click()
            val shown = JSONObject(view("settings_json").text)
            for (key in NodeSwitches.ALWAYS_ON) assertFalse(key, shown.has(key))
            val changed = shown.put("name", "Android-raw").put("discovery", false).put("protected_links", false).put("forward_secrecy", false)
            view("settings_json").text = changed.toString()
            settled(By.res("android", "button1"), "dialog Apply button").click()
            await("the raw settings saved") { JSONObject(NodeController.settings()).optString("name") == "Android-raw" }
            // The rest is saved, and these keys are not even kept.
            val saved = JSONObject(prefs.getString("settings", "{}")!!)
            for (key in NodeSwitches.ALWAYS_ON) assertFalse(key, saved.has(key))
            assertRunning(true)
            allOn("all three on after the raw editor")
        } finally {
            PathweftService.stopForGood(context)
            await("service stopped") { !PathweftService.active && !NodeController.running }
            prefs.edit().apply { original?.let { putString("settings", it) } ?: remove("settings") }.commit()
        }
    }

    /** E-54: what ended without the owner comes back when the app opens. What they stopped stays off. */
    @Test fun c4_theNetworkComesBackWhenTheAppOpensUntilTheOwnerStopsIt() {
        grantStartPermissions()
        launchMain()
        assertRunning(false)
        assertFalse(NodeController.networkWanted(context))
        view("network_switch").click()
        assertRunning(true)
        device.pressHome()
        context.stopService(Intent(context, PathweftService::class.java))
        await("service ended") { !PathweftService.active && !NodeController.running }
        launchMain()
        assertRunning(true)
        // The same intent as a tap on Stop in the notification.
        device.pressHome()
        val shown = context.getSystemService(NotificationManager::class.java).activeNotifications
        shown.single { it.id == 1 }.notification.actions.single().actionIntent.send()
        await("service stopped") { !PathweftService.active && !NodeController.running }
        assertFalse(NodeController.networkWanted(context))
        launchMain()
        assertRunning(false)
    }

    @Test fun d_savedMessageControlsRequireNetworkAndOpenEmptyDialogs() {
        grantStartPermissions()
        // This test is about the forward-secrecy-off screen, so it turns it off itself and
        // puts the saved settings back afterwards. The app itself always keeps it on (D-129).
        NodeSwitches.setChoicesForTest(true)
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
        // Earlier tests in the same install (they start the node with forward secrecy on) may
        // leave an outbox file behind; remove it so the check below is about this tap only.
        File(context.filesDir, "pathweft/control.sock.outbox.json").delete()
        launch()
        assertRunning(false)
        // E-120 removed the raw queue button; the node request still refuses while Pathweft is off.
        val queued = NodeController.submit("queue", JSONObject().put("to", TEST_CONTACT_ID)
            .put("message", "offline check").put("ttl_ms", 3_600_000)).get(5, TimeUnit.SECONDS)
        assertFalse(queued.toString(), queued.optBoolean("ok"))
        assertFalse(NodeController.running)
        assertFalse(File(context.filesDir, "pathweft/control.sock.outbox.json").exists())
        view("saved_outgoing").click()
        assertFalse(device.hasObject(By.text("No saved outgoing messages.")))
        startNetworkService()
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
            launchMain()
            view("network_switch").click()
            assertRunning(true)
            val queued = NodeController.submit("queue", JSONObject().put("to", TEST_CONTACT_ID)
                .put("message", "durability check").put("ttl_ms", 3_600_000)).get(10, TimeUnit.SECONDS)
            assertTrue(queued.toString(), queued.optBoolean("ok"))
            val id = queued.getJSONObject("result").getString("message_id")
            marker.writeText(JSONObject().put("message_id", id).put("settings", original).toString())
        } else {
            val saved = JSONObject(marker.readText())
            val id = saved.getString("message_id")
            launchMain()
            view("network_switch").click()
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
            launchMain()
            view("network_switch").click()
            assertRunning(true)
            val listener = NodeController.snapshot.getString("listen")
            // My card moved from the raw page to Network → My card (same Together page).
            view("network_my_card").click()
            settled(By.res(packageName, "contact_name"), "own name").text = "Test Phone"
            settled(By.res("android", "button1"), "Show my card").click()
            repeat(2) { time ->
                if (time > 0) view("network_my_card").click() // The name is asked only once.
                assertTrue(device.wait(Until.hasObject(By.res(packageName, "together_qr")), 5000))
                val card = settled(By.res(packageName, "together_card_text"), "card text").text
                assertTrue(card, card.startsWith("pathweft:contact/2/") && card.endsWith("/Test-Phone"))
                if (time == 0) { // Turning the phone, for example to show the card, keeps the card.
                    device.setOrientationLeft()
                    await("phone turned") { device.displayWidth > device.displayHeight }
                    settled(By.res(packageName, "together_qr"), "card after turning")
                    device.setOrientationNatural()
                    await("phone turned back") { device.displayWidth < device.displayHeight }
                }
                device.pressBack()
                assertTrue(device.wait(Until.gone(By.res(packageName, "together_qr")), 5000))
            }

            // Add contact moved to Add a person → I got an invite → paste sheet (nothing usable in clipboard).
            context.getSystemService(ClipboardManager::class.java)
                .setPrimaryClip(ClipData.newPlainText("test", "not a card"))
            view("network_add_person").click()
            settled(By.text(context.getString(R.string.network_add_person)), "Add a person")
            settled(By.descStartsWith("I got an invite, "), "I got an invite").click()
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
            // The list of people moved from the raw page to Settings → Blocked people, then the person's page.
            launchMain()
            settled(By.res(packageName, "nav_settings"), "Settings tab").click()
            assertTrue(device.wait(Until.hasObject(By.res(packageName, "settings_list")), 5000))
            view("settings_blocked_people").click()
            assertTrue(device.wait(Until.hasObject(By.res(packageName, "contacts_screen_list")), 5000))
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
        // Add contact is reached through Add a person → I got an invite → paste sheet (E-120).
        context.getSystemService(ClipboardManager::class.java)
            .setPrimaryClip(ClipData.newPlainText("test", "not a card"))
        // The own name is not what this test sets up; keep it so TogetherActivity shows its scan button directly.
        val savedOwn = ContactNames.own(context)
        ContactNames.saveOwn(context, "Scan Tester")
        try {
            context.startActivity(Intent(context, AddPersonActivity::class.java)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
            settled(By.descStartsWith("I got an invite, "), "I got an invite").click()
            settled(By.res("android", "button3"), "Scan button").click()
            // "Scan" on Add a person opens TogetherActivity first; its button opens the camera scanner.
            assertTrue("Together page did not open",
                device.wait(Until.hasObject(By.res(packageName, "together_scan")), 5000))
            settled(By.res(packageName, "together_scan"), "Scan their code").click()
            assertTrue("scanner did not open", device.wait(Until.hasObject(By.res(packageName, "scanner_hint")), 5000))
            if (expectScan) {
                val code = device.wait(Until.findObject(By.res(packageName, "contact_code")), 60_000)
                    ?: error("no card scanned within 60 s")
                assertTrue(code.contentDescription, Regex("""Safety code: \d{5}(, \d{5}){5}""").matches(code.contentDescription))
                settled(By.text("Cancel"), "Cancel").click()
            } else {
                device.pressBack()
                assertTrue("scanner did not return to Together",
                    device.wait(Until.hasObject(By.res(packageName, "together_scan")), 5000))
                assertFalse(device.hasObject(By.res(packageName, "contact_code")))
            }
        } finally {
            if (savedOwn == null) ContactNames.saveOwn(context, "") else ContactNames.saveOwn(context, savedOwn)
        }
    }

    /** Exercise the visible mailbox queue and app-owned settings on a disposable emulator. */
    @Test fun h_mailboxQueueSurvivesNetworkServiceRestart() {
        Assume.assumeTrue(InstrumentationRegistry.getArguments().getString("mailbox_smoke") == "true")
        NodeSwitches.setChoicesForTest(true)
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
            startNetworkService()
            assertRunning(true)
            val previous = entries().map { it.getString("message_id") }.toSet()

            // E-120 removed the raw queue box; the same operation is sent directly to the node.
            submit("queue_mailbox", JSONObject().put("to", TEST_CONTACT_ID).put("message", text).put("label", label))
            await("mailbox entry persisted") { entries().any { it.getString("message_id") !in previous } }
            val first = entries().single { it.getString("message_id") !in previous }
            val id = first.getString("message_id")
            assertEquals(TEST_CONTACT_ID, first.getString("recipient"))
            assertTrue(first.has("mailbox"))
            assertTrue(first.isNull("receipt_id"))
            assertEquals(86_400_000L, first.getLong("expires_at_ms") - first.getLong("created_at_ms"))

            launchMain()
            view("network_switch").click()
            assertRunning(false)
            view("network_switch").click()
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

        startNetworkService()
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

            startNetworkService()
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
        NodeSwitches.setChoicesForTest(true)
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

            // Network screen (MainActivity) shows the older-identity notice instead of failing to start.
            launchMain()
            val need = By.text(context.getString(R.string.network_need_older_identity))
            assertTrue("Missing older-identity notice", device.wait(Until.hasObject(need), 15_000))
            assertTrue(NodeController.oldIdentity)

            // Review opens the dialog; Not now touches nothing.
            settled(By.text(context.getString(R.string.network_need_review)).clickable(true), "Review").click()
            assertTrue("Missing dialog: Older identity", device.wait(Until.hasObject(By.text("Older identity")), 15_000))
            assertTrue(device.hasObject(By.text("This app was created with an older single-key identity, which cannot be used " +
                "any more. Start fresh? Saved messages, contacts and app approvals tied to the old identity will be set aside, not deleted.")))
            settled(By.res("android", "button2"), "Not now").click()
            assertTrue(device.wait(Until.gone(By.text("Older identity")), 5000))
            assertTrue("the older-identity notice stays", device.hasObject(need))
            assertEquals(OLD_IDENTITY_FILE, planted.readText())
            assertEquals(archivesBefore, archives())

            // Starting the network offers the dialog again instead of failing with the node's error.
            view("network_switch").click()
            assertTrue(device.wait(Until.hasObject(By.text("Older identity")), 5000))
            settled(By.res("android", "button2"), "Not now").click()
            assertTrue(device.wait(Until.gone(By.text("Older identity")), 5000))
            assertFalse(NodeController.running)

            // Review opens the dialog again; Start fresh sets the old files aside.
            settled(By.text(context.getString(R.string.network_need_review)).clickable(true), "Review").click()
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
            assertTrue(device.wait(Until.gone(need), 5000))
            // The old approval is kept under its own key and the live registry starts empty.
            assertEquals("{}", approvalPrefs.getString("records", null))
            assertEquals(oldApprovals, approvalPrefs.getString("set_aside_" + created.name, null))
            assertTrue("archive result says where files went: ${NodeController.lastMessage}",
                NodeController.lastMessage.contains(created.name))

            // The app starts normally with the new identity.
            view("network_switch").click()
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

        startNetworkService()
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
        NodeSwitches.setChoicesForTest(true)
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
            startNetworkService()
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
        context.startActivity(Intent(context, ContactsActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
        assertTrue(device.wait(Until.hasObject(By.res(packageName, "contacts_screen_list")), 5000))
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
        startNetworkService()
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
        NodeSwitches.setChoicesForTest(true)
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
