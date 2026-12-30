package org.estudely.pathweft

import android.Manifest
import android.app.KeyguardManager
import android.content.ComponentName
import android.content.Intent
import android.os.Build
import android.os.ParcelFileDescriptor
import android.os.SystemClock
import androidx.test.platform.app.InstrumentationRegistry
import androidx.test.uiautomator.*
import org.json.JSONArray
import org.json.JSONObject
import org.junit.After
import org.junit.Assert.*
import org.junit.Assume.assumeTrue
import org.junit.FixMethodOrder
import org.junit.Test
import org.junit.runners.MethodSorters
import java.io.File
import java.util.UUID
import java.util.concurrent.CompletableFuture
import java.util.concurrent.TimeUnit

/**
 * E-7 part 2c on Android and D-39: the Groups screens and the per-app Groups switch, on a disposable emulator.
 * Run on the office-linux emulator pw37 (API 37) on 7 December 2026. The key-approval and invitation-accept paths
 * need a second node and are covered by the node's own tests and the JVM model tests, not here.
 */
@FixMethodOrder(MethodSorters.NAME_ASCENDING)
class GroupsUiTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val args = InstrumentationRegistry.getArguments()
    private val context = instrumentation.targetContext
    // A person agrees to the terms before the network can start (Terms.kt); these tests start it.
    init { Terms.agree(context); Guide.markSeen(context) }
    private val device = UiDevice.getInstance(instrumentation)
    private val packageName = context.packageName
    private val isolated = packageName.endsWith(".approvaltest")
    private val probes = if (isolated) "org.estudely.approvalprobe.isolated" else "org.estudely.approvalprobe"
    private val probe = "$probes.first"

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

    private fun view(name: String): UiObject2 {
        val selector = By.res(packageName, name)
        if (!device.wait(Until.hasObject(selector), 2000) && device.hasObject(By.scrollable(true))) {
            UiScrollable(UiSelector().scrollable(true)).scrollIntoView(UiSelector().resourceId("$packageName:id/$name"))
        }
        return settled(selector, "view $name")
    }

    private fun await(description: String, condition: () -> Boolean) {
        val deadline = SystemClock.elapsedRealtime() + 8000
        while (!condition()) {
            check(SystemClock.elapsedRealtime() < deadline) { "Timed out: $description; ${NodeController.lastMessage}" }
            SystemClock.sleep(50)
        }
    }

    private fun wake() {
        device.wakeUp()
        val keyguard = context.getSystemService(KeyguardManager::class.java)
        if (keyguard.isKeyguardLocked && !keyguard.isDeviceSecure) device.pressMenu()
        check(!keyguard.isDeviceLocked) { "Unlock the test phone before running this test" }
    }

    private fun grantStartPermissions() {
        if (Build.VERSION.SDK_INT >= 33) instrumentation.uiAutomation.grantRuntimePermission(packageName, Manifest.permission.POST_NOTIFICATIONS)
        if (Build.VERSION.SDK_INT >= 37) instrumentation.uiAutomation.grantRuntimePermission(packageName, "android.permission.ACCESS_LOCAL_NETWORK")
        if (Build.VERSION.SDK_INT >= 31) listOf(BlePermissions.CONNECT, BlePermissions.ADVERTISE, BlePermissions.SCAN)
            .forEach { instrumentation.uiAutomation.grantRuntimePermission(packageName, it) }
    }

    private fun launchMain() {
        context.startActivity(Intent(context, MainActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        assertTrue(device.wait(Until.hasObject(By.res(packageName, "network_switch")), 5000))
    }

    private fun startNetwork() {
        grantStartPermissions()
        launchMain()
        view("network_switch").click()
        await("network running") { NodeController.running && PathweftService.active }
    }

    private fun openGroups() {
        // The way of the new design (D-56): the Chats place, then "Join a group", so the entry point is tested too.
        context.startActivity(Intent(context, InboxActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        view("inbox_groups").click()
        assertTrue("Groups screen did not open", device.wait(Until.hasObject(By.res(packageName, "groups_screen_root")), 5000))
    }

    /** Whether a row of the new look is on the page, scrolled through when the page scrolls. */
    private fun shown(name: String, start: String): Boolean {
        if (device.hasObject(By.res(packageName, name).descStartsWith(start))) return true
        if (!device.hasObject(By.scrollable(true))) return false
        return UiScrollable(UiSelector().scrollable(true))
            .scrollIntoView(UiSelector().resourceId("$packageName:id/$name").descriptionStartsWith(start))
    }

    /** A row of the new look: one spoken thing, found by the start of its description, scrolled to if needed. */
    private fun row(name: String, start: String, what: String): UiObject2 {
        val selector = By.res(packageName, name).descStartsWith(start)
        if (!device.wait(Until.hasObject(selector), 2000) && device.hasObject(By.scrollable(true))) {
            UiScrollable(UiSelector().scrollable(true))
                .scrollIntoView(UiSelector().resourceId("$packageName:id/$name").descriptionStartsWith(start))
        }
        return settled(selector, what)
    }

    private fun submit(operation: String, payload: JSONObject = JSONObject()): JSONObject =
        NodeController.submit(operation, payload).get(10, TimeUnit.SECONDS)

    @After fun stopTestService() {
        PathweftService.stopForGood(context)
        await("test service stopped") { !PathweftService.active && !NodeController.running }
    }

    /** With the network stopped the screen says so, and offers no list that could be stale. */
    @Test fun a_stoppedNetworkShowsTheStartNotice() {
        wake()
        NodeController.initialize(context)
        PathweftService.stopForGood(context)
        await("network stopped") { !PathweftService.active && !NodeController.running }
        // As the invitation notification opens it; Chats itself shows only the way to the switch while off.
        context.startActivity(Intent(context, GroupsActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        assertTrue(device.wait(Until.hasObject(By.res(packageName, "groups_screen_root")), 5000))
        assertTrue(device.wait(Until.hasObject(By.res(packageName, "groups_stopped")), 5000))
        assertFalse(device.hasObject(By.res(packageName, "group_invite_import")))
    }

    /** A group made through the node shows in the list with its name, and Forget needs the "no undo" confirmation. */
    @Test fun b_groupListDetailAndForgetWithConfirmation() {
        wake()
        NodeController.initialize(context)
        startNetwork()
        val name = "UI test " + UUID.randomUUID().toString().take(6)
        val created = submit("group_create", JSONObject().put("name", name).put("channel", "org.estudely.groupstest"))
        assertTrue(created.toString(), created.optBoolean("ok"))
        openGroups()
        val row = row("group_row", name, "group row")
        assertTrue(row.contentDescription, row.contentDescription.contains("You are a member"))
        // The limits are the last line of the page: scrolled to, and then back to the row.
        assertTrue(view("groups_capacity").text.contains("Group places used"))
        row("group_row", name, "group row").click()
        assertTrue(device.wait(Until.hasObject(By.res(packageName, "group_detail_root")), 5000))
        assertTrue(device.wait(Until.hasObject(By.res(packageName, "group_detail_summary").textStartsWith(name)), 5000))
        assertFalse("another app's group must not open in chat", device.hasObject(By.res(packageName, "group_chat_open")))
        assertTrue(view("group_detail_gaps").text.contains("Known log gaps: 0"))
        // Cancel keeps the group.
        view("group_forget").click()
        assertTrue(device.wait(Until.hasObject(By.textContains("There is no undo")), 5000))
        settled(By.res("android", "button2"), "Cancel").click()
        assertTrue(device.wait(Until.gone(By.textContains("There is no undo")), 5000))
        // Wait and scroll: the summary can be above the scrolled-to Forget button, and the screen
        // can be re-read while the dialog window closes (failed once on pw37 without the wait).
        view("group_detail_summary")
        // Confirming forgets it and returns to the list, which no longer has the row.
        view("group_forget").click()
        assertTrue(device.wait(Until.hasObject(By.textContains("There is no undo")), 5000))
        settled(By.res("android", "button1"), "Forget group").click()
        // The detail screen closes after the node confirms; wait for the list first, because the
        // detail screen has no group rows and "gone" would pass at once there.
        assertTrue(device.wait(Until.hasObject(By.res(packageName, "groups_screen_root")), 8000))
        // Gone from the node, and then from the list, looked for through the whole page: a row out of view would
        // make a plain "gone" pass at once. Only this test's row must go; other groups may stay.
        val group = created.getJSONObject("result").getString("group")
        await("the node forgot the group") { group !in groupIds() }
        await("the row of the forgotten group left the list") { !shown("group_row", name) }
    }

    @Test fun e_builtinChatCreatesSavesAndRetracts() {
        wake()
        NodeController.initialize(context)
        startNetwork()
        openGroups()
        val name = "Chat " + UUID.randomUUID().toString().take(6)
        view("groups_create").click()
        view("group_name").text = name
        settled(By.res("android", "button1"), "Create").click()
        val summary = view("group_detail_summary").text
        assertTrue(summary, summary.startsWith(name))
        // Not this build's package name: the same in all builds, or the groups of two builds do not find each other.
        assertTrue(view("group_detail_channel").text.endsWith("(com.pathweft.app)"))
        view("group_invite_contact")
        view("group_chat_open").click()
        val message = "Message in $name"
        view("group_chat_input").text = message
        view("group_chat_send").click()
        assertEquals(message, view("group_chat_row").text)
        assertTrue(view("group_chat_status").text.contains("here only"))
        // D-56: the line below an own message is its time and how far it got.
        assertTrue(view("chat_delivery").text, view("chat_delivery").text.endsWith(", saved here only"))
        device.pressBack()
        view("group_detail_summary")
        device.pressBack()
        view("groups_screen_root")
        device.pressBack()
        view("inbox_root")
        val thread = row("inbox_row", name, "built-in chat preview")
        assertTrue(thread.contentDescription, thread.contentDescription.contains("You: $message"))
        assertFalse(thread.contentDescription, thread.contentDescription.contains("unread"))
        thread.click()
        // D-56: Retract is in what happened to the message, which a tap on it opens.
        view("group_chat_row").click()
        view("group_chat_retract").click()
        settled(By.res("android", "button1"), "Retract").click()
        assertTrue(device.wait(Until.hasObject(By.res(packageName, "group_chat_row")
            .text(context.getString(R.string.group_chat_retracted))), 5000))
        assertFalse(device.hasObject(By.text(message)))
        device.pressBack()
        assertTrue(device.wait(Until.hasObject(By.res(packageName, "inbox_row").descContains(context.getString(R.string.group_chat_retracted))), 8000))
        val retracted = row("inbox_row", name, "updated preview")
        assertTrue(retracted.contentDescription, retracted.contentDescription.contains(context.getString(R.string.group_chat_retracted)))
        assertFalse(retracted.contentDescription.contains(message))
        view("inbox_groups").click()
        row("group_row", name, "group row").click()
        view("group_forget").click()
        settled(By.res("android", "button1"), "Forget group").click()
        assertTrue(device.wait(Until.hasObject(By.res(packageName, "groups_screen_root")), 8000))
    }

    /** E-49: a personal chat goes as a whole, with the messages that still wait to be sent. */
    @Test fun e_personalChatCanBeDeleted() {
        wake()
        NodeController.initialize(context)
        val saved = NodeController.settings()
        val folder = File(context.cacheDir, "chat-contact")
        fun chats(): List<ChatInbox.Row> {
            val result = CompletableFuture<ChatInbox.Snapshot?>()
            NodeController.loadInbox { result.complete(it) }
            return requireNotNull(result.get(10, TimeUnit.SECONDS)).rows.filter { !it.key.group }
        }
        try {
            // A real identity that is never in reach.
            val peer = JSONObject(NativeBridge.call(folder.path, "identity", "{}")).getJSONObject("result")
            val settings = JSONObject(saved).put("contacts", JSONArray().put(peer.getString("public_key")))
            assertTrue(submit("configure", settings).getBoolean("ok"))
            startNetwork()
            context.startActivity(Intent(context, GroupChatActivity::class.java)
                .putExtra(GroupChatActivity.EXTRA_CONTACT, peer.getString("id"))
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
            view("group_chat_input").text = "Never sent"
            view("group_chat_send").click()
            assertEquals("Never sent", view("group_chat_row").text)
            assertEquals(1, chats().size)
            // D-56: Delete chat is in the menu at the top.
            view("chat_menu").click()
            view("chat_delete").click()
            settled(By.res("android", "button2"), "Cancel").click()
            assertEquals(1, chats().size)
            view("chat_menu").click()
            view("chat_delete").click()
            settled(By.res("android", "button1"), "Delete chat").click()
            await("chat deleted") { chats().isEmpty() }
            val entries = submit("outbox").getJSONObject("result").getJSONArray("entries")
            assertTrue(entries.toString(), (0 until entries.length()).map(entries::getJSONObject).none {
                it.getString("recipient") == peer.getString("id") && it.getString("kind") == "message"
            })
        } finally {
            submit("configure", JSONObject(saved))
            folder.deleteRecursively()
        }
    }

    /** Text that cannot be a reference is refused on the screen; nothing reaches the node. */
    @Test fun c_importRefusesTextThatIsNotAReference() {
        wake()
        NodeController.initialize(context)
        startNetwork()
        openGroups()
        view("group_invite_input").text = "hello"
        view("group_invite_import").click()
        assertTrue(device.wait(Until.hasObject(By.res(packageName, "group_invite_error").textContains("PGI1")), 5000))
        assertTrue(device.hasObject(By.res(packageName, "group_invite_note").textContains("refused automatically")))
    }

    private fun probeCall(operation: String, vararg fields: Pair<String, String>, app: String = probe): JSONObject {
        val marker = UUID.randomUUID().toString()
        context.startActivity(Intent().apply {
            component = ComponentName(app, "org.estudely.approvalprobe.ProbeActivity")
            flags = Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK
            putExtra("operation", operation)
            putExtra("marker", marker)
            for ((field, value) in fields) putExtra(field, value)
        })
        val output = device.wait(Until.findObject(By.pkg(app).textStartsWith(marker)), 9000)
            ?: error("Probe did not answer $operation")
        return JSONObject(output.text.substringAfter('\n'))
    }

    /** The page of [app] on the Apps place, as a tap on its row opens it. */
    private fun openApproval(app: String) {
        // A page that is still open is left first, or the lookups below can find it while it closes.
        if (device.hasObject(By.res(packageName, "apps_page"))) {
            device.pressBack()
            assertTrue("the open page closes", device.wait(Until.gone(By.res(packageName, "apps_page")), 5000))
        }
        context.startActivity(Intent(context, AppsPageActivity::class.java).putExtra(AppsPageActivity.EXTRA_APP, app)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        settled(By.res(packageName, "apps_page"), "page of $app")
    }

    private fun grant(app: String = probe) = AppAccess.list(context).singleOrNull { it.caller.packageName == app }

    /** The owner turns Groups on while [app] asks, and allows it without contacts: Allow approves first, then turns Groups on. */
    private fun approveWithGroups(app: String) {
        assertEquals("pending", probeCall("request_access", app = app).getJSONObject("result").getString("status"))
        openApproval(app)
        settled(By.res(packageName, "app_groups_switch"), "Groups switch").click()
        settled(By.res(packageName, "apps_allow"), "Allow").click()
        await("Groups on for $app") { grant(app)?.let { it.contacts != null && it.groups } == true }
    }

    /**
     * How many copies of texts of [group] are on disk: in its history, and in what waits for delivery. Records
     * whose text was erased stay: the field "sealed" is then missing in the history and empty in the other file.
     */
    private fun storedTexts(group: String): Int = context.dataDir.walk()
        .filter { it.isFile && it.name == "$group.json" }
        .mapNotNull { file -> runCatching { JSONObject(file.readText()).optJSONArray("records") }.getOrNull() }
        .sumOf { rows -> (0 until rows.length()).count { rows.getJSONObject(it).optString("sealed").isNotEmpty() } }

    private fun shell(command: String): String =
        ParcelFileDescriptor.AutoCloseInputStream(instrumentation.uiAutomation.executeShellCommand(command))
            .bufferedReader().use { it.readText() }.trim()

    private fun groupIds(): List<String> {
        val rows = submit("groups_overview").getJSONObject("result").getJSONArray("groups")
        return List(rows.length()) { rows.getJSONObject(it).getString("group") }
    }

    /** D-39: the switch is off after approval and group requests are refused, then answered while it is on. */
    @Test fun d_appGroupsSwitchGatesGroupStatus() {
        assumeTrue("needs the approval probe installed", args.getString("approval_phase") == "groups")
        wake()
        NodeController.initialize(context)
        startNetwork()
        var switchGroup: String? = null
        var appGroup: String? = null
        try {
            val made = submit("group_create", JSONObject().put("name", "Switch test").put("channel", probe))
            assertTrue(made.toString(), made.optBoolean("ok"))
            switchGroup = made.getJSONObject("result").getString("group")
            assertEquals("pending", probeCall("request_access").getJSONObject("result").getString("status"))
            // Allowed without contacts and with the switch left off.
            openApproval(probe)
            assertFalse(settled(By.res(packageName, "app_groups_switch"), "Groups switch").isChecked)
            settled(By.res(packageName, "apps_allow"), "Allow").click()
            await("approved") { grant()?.contacts != null }
            assertFalse(grant()!!.groups)
            // Off by default: refused without naming any group.
            val refused = probeCall("group_status")
            assertFalse(refused.toString(), refused.optBoolean("ok"))
            assertTrue(refused.toString(), refused.optString("error").contains("no groups permission"))
            // Turn it on from the app's page: it changes at once.
            openApproval(probe)
            settled(By.res(packageName, "app_groups_switch"), "Groups switch").click()
            await("Groups on") { grant()?.groups == true }
            assertTrue(settled(By.res(packageName, "app_groups_switch"), "Groups switch").isChecked)
            // The app's own groups are listed on its page: the one made in its channel.
            assertTrue("the probe's group on its page", device.wait(Until.hasObject(By.res(packageName, "apps_page_group")
                .hasDescendant(By.text("Switch test"))), 12000))
            val answered = probeCall("group_status")
            assertTrue(answered.toString(), answered.optBoolean("ok"))
            val rows = answered.getJSONObject("result").getJSONArray("groups")
            assertEquals(answered.toString(), "Switch test", rows.getJSONObject(0).getString("name"))
            assertFalse(rows.getJSONObject(0).toString(), rows.getJSONObject(0).has("members"))
            // The app's own group: created in its package's channel, written to and read back.
            val created = probeCall("group_create", "name" to "Made by the probe")
            assertTrue(created.toString(), created.optBoolean("ok"))
            val probeGroup = created.getJSONObject("result").getString("group")
            appGroup = probeGroup
            val text = "Hello from the probe"
            val sent = probeCall("group_send", "group" to probeGroup, "text" to text)
            assertTrue(sent.toString(), sent.getJSONObject("result").getBoolean("queued"))
            val history = probeCall("group_messages", "group" to probeGroup).getJSONObject("result").getJSONArray("messages")
            assertEquals(history.toString(), text, history.getJSONObject(0).getString("text"))
            // The built-in chat's groups belong to Pathweft, not to the probe.
            val own = submit("group_create", JSONObject().put("name", "Private").put("channel", AppAccessProtocol.CHAT_CHANNEL))
                .getJSONObject("result").getString("group")
            try {
                val foreign = probeCall("group_messages", "group" to own)
                assertEquals("group unavailable to this app", foreign.optString("error"))
                // The probe's page lists the group it made, and not the chat's.
                openApproval(probe)
                assertTrue("the group the probe made", device.wait(Until.hasObject(By.res(packageName, "apps_page_group")
                    .hasDescendant(By.text("Made by the probe"))), 12000))
                assertFalse(device.hasObject(By.res(packageName, "apps_page_group").hasDescendant(By.text("Private"))))
            } finally {
                submit("group_forget", JSONObject().put("group", own))
            }
            // Off again: refused again.
            openApproval(probe)
            settled(By.res(packageName, "app_groups_switch"), "Groups switch").click()
            await("Groups off") { grant()?.groups == false }
            assertFalse(probeCall("group_status").optBoolean("ok"))
            val hidden = probeCall("group_messages", "group" to probeGroup)
            assertFalse(hidden.toString(), hidden.optBoolean("ok") || hidden.toString().contains(text))
            // End the access: the whole record goes, and the next request starts with the switch off.
            openApproval(probe)
            view("apps_page_end").click()
            settled(By.res("android", "button1"), "End access").click()
            await("access ended") { grant() == null }
        } finally {
            // Leave nothing behind, so the test can run again: the group is forgotten and the probe is revoked.
            listOfNotNull(switchGroup, appGroup).forEach { submit("group_forget", JSONObject().put("group", it)) }
            AppAccess.list(context).filter { it.caller.packageName == probe }.forEach { AppAccess.revoke(context, it.caller) }
            PathweftService.stopForGood(context)
        }
    }

    /**
     * D-17: the text an app wrote in its groups goes with the app, and the groups stay. One probe is uninstalled while
     * the network runs, the other while it is stopped. Install both probes again before another run.
     */
    @Test fun f_uninstallErasesTheAppsGroupText() {
        assumeTrue("needs both approval probes installed", args.getString("approval_phase") == "uninstall")
        wake()
        NodeController.initialize(context)
        startNetwork()
        val groups = mutableListOf<String>()
        try {
            val apps = listOf(probe, "$probes.second")
            for (app in apps) {
                approveWithGroups(app)
                val made = probeCall("group_create", "name" to "Uninstalled app", app = app)
                assertTrue(made.toString(), made.optBoolean("ok"))
                val group = made.getJSONObject("result").getString("group")
                groups += group
                val sent = probeCall("group_send", "group" to group, "text" to "Gone with the app", app = app)
                assertTrue(sent.toString(), sent.getJSONObject("result").getBoolean("queued"))
                assertTrue("the text is saved first", storedTexts(group) > 0)
            }
            val saved = groups.map(::storedTexts)
            for ((index, app) in apps.withIndex()) {
                val group = groups[index]
                val stopped = index > 0
                if (stopped) {
                    PathweftService.stopForGood(context)
                    await("network stopped") { !PathweftService.active && !NodeController.running }
                }
                assertEquals("Success", shell("pm uninstall $app"))
                await("approval of $app ended") { AppAccess.list(context).none { it.caller.packageName == app } }
                if (stopped) {
                    assertEquals("nothing can be erased while the network is stopped", saved[index], storedTexts(group))
                    startNetwork()
                }
                await("text of $app erased") { storedTexts(group) == 0 }
                if (!stopped) assertEquals("the other app keeps its text", saved.last(), storedTexts(groups.last()))
                assertTrue("the group itself stays", group in groupIds())
            }
        } finally {
            if (!NodeController.running) startNetwork()
            groups.forEach { submit("group_forget", JSONObject().put("group", it)) }
            PathweftService.stopForGood(context)
        }
    }
}
