package org.estudely.pathweft

import android.Manifest
import android.app.KeyguardManager
import android.app.NotificationManager
import android.content.ComponentName
import android.content.Intent
import android.os.Build
import android.os.Bundle
import android.os.SystemClock
import androidx.test.platform.app.InstrumentationRegistry
import androidx.test.uiautomator.*
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Assume.assumeTrue
import org.junit.Test
import java.io.File
import java.util.UUID
import java.util.concurrent.TimeUnit

/** Run only on a disposable device with both approval-probe APKs. */
class AppApprovalUiTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val args = InstrumentationRegistry.getArguments()
    private val context = instrumentation.targetContext
    // A person agrees to the terms before the network can start (Terms.kt); these tests start it.
    init {
        Terms.agree(context)
        Guide.markSeen(context)
    }
    private val device = UiDevice.getInstance(instrumentation)
    private val isolated = context.packageName.endsWith(".approvaltest")
    private val probePrefix = if (isolated)
        "org.estudely.approvalprobe.isolated" else "org.estudely.approvalprobe"
    private val first = "$probePrefix.first"
    private val second = "$probePrefix.second"

    private fun wakeTestScreen() {
        device.wakeUp()
        val keyguard = context.getSystemService(KeyguardManager::class.java)
        if (keyguard.isKeyguardLocked && !keyguard.isDeviceSecure) device.pressMenu()
        check(!keyguard.isDeviceLocked) { "Unlock the test phone before running app approval" }
    }

    private fun probe(pkg: String, operation: String, vararg extras: Pair<String, String>): JSONObject {
        val marker = UUID.randomUUID().toString()
        context.startActivity(Intent().apply {
            component = ComponentName(pkg, "org.estudely.approvalprobe.ProbeActivity")
            flags = Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK
            putExtra("operation", operation)
            putExtra("marker", marker)
            extras.forEach { (key, value) -> putExtra(key, value) }
        })
        val output = device.wait(Until.findObject(By.pkg(pkg).textStartsWith(marker)), 9000)
            ?: error("Probe did not answer $operation from $pkg")
        return JSONObject(output.text.substringAfter('\n'))
    }

    private fun assertStatus(status: String, response: JSONObject) {
        assertTrue(response.toString(), response.optBoolean("ok"))
        assertEquals(status, response.getJSONObject("result").getString("status"))
    }

    private fun assertDenied(reason: String, response: JSONObject) {
        assertFalse(response.toString(), response.optBoolean("ok"))
        assertTrue(response.toString(), response.optString("error").contains(reason))
    }

    private fun assertContacts(expected: List<String>, response: JSONObject) {
        assertTrue(response.toString(), response.optBoolean("ok"))
        val array = response.getJSONObject("result").getJSONArray("contacts")
        assertEquals(expected, List(array.length(), array::getString))
    }

    private fun view(name: String): UiObject2 {
        val selector = By.res(context.packageName, name)
        if (!device.wait(Until.hasObject(selector), 2000) && device.hasObject(By.scrollable(true))) {
            UiScrollable(UiSelector().scrollable(true)).scrollIntoView(
                UiSelector().resourceId("${context.packageName}:id/$name"))
        }
        val found = settled(selector, "view $name")
        if (found.visibleBounds.top < 100 && device.hasObject(By.scrollable(true))) {
            UiScrollable(UiSelector().scrollable(true)).scrollToBeginning(10)
            return settled(selector, "view $name")
        }
        return found
    }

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

    private fun tap(selector: BySelector) {
        device.waitForIdle(1500)
        val button = device.wait(Until.findObject(selector), 5000)
            ?: error("Missing approval control $selector")
        button.click()
    }

    private fun launchOwner() {
        context.startActivity(Intent(context, MainActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        assertTrue(device.wait(Until.hasObject(By.res(context.packageName, "network_switch")), 5000))
    }

    /** The Apps place: from the bar at the bottom of the Network screen, or as the notification of a request opens it. */
    private fun openApprovals(fromMainMenu: Boolean = false) {
        if (fromMainMenu) {
            context.startActivity(Intent(context, MainActivity::class.java)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
            settled(By.res(context.packageName, "nav_apps"), "Apps in the bar").click()
        } else {
            context.startActivity(Intent(context, AppApprovalsActivity::class.java)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        }
        assertTrue("The Apps place did not open",
            device.wait(Until.hasObject(By.res(context.packageName, "app_access_list")), 7000))
    }

    /** The page of one app, as a tap on its row opens it. */
    private fun openPage(pkg: String) {
        // A page that is still open is left first, or the lookups below can find it while it closes.
        if (device.hasObject(By.res(context.packageName, "apps_page"))) {
            device.pressBack()
            assertTrue("the open page closes", device.wait(Until.gone(By.res(context.packageName, "apps_page")), 5000))
        }
        context.startActivity(Intent(context, AppsPageActivity::class.java).putExtra(AppsPageActivity.EXTRA_APP, pkg)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        assertTrue("The page of $pkg did not open", device.wait(Until.hasObject(By.res(context.packageName, "apps_page")), 7000))
    }

    /** A person on the page of an app. Contacts without a name are shown by the start of their ID. */
    private fun contactRow(id: String) =
        By.res(context.packageName, "apps_page_person").hasDescendant(By.text(SavedMessages.shortId(id)))

    // Both probes have the same name, so the row of each also shows its package (always while an app asks).
    private fun approvalRow(pkg: String) = By.res(context.packageName, "apps_row")
        .hasDescendant(By.res(context.packageName, "apps_row_package").desc(pkg))

    private fun button(name: String) = By.res(context.packageName, name)

    @Test fun prepareSyntheticIdentity() {
        assumeTrue(args.getString("approval_phase") == "prepare")
        NodeController.initialize(context)
        val reply = NodeController.submit("identity").get(10, TimeUnit.SECONDS)
        assertTrue(reply.toString(), reply.getBoolean("ok"))
        instrumentation.sendStatus(0, Bundle().apply {
            putString("pathweft_test_identity", reply.getJSONObject("result").toString())
        })
    }

    @Test fun requestsUseTheCallingPackageAndGrantOnlySelectedContacts() {
        assumeTrue(args.getString("approval_phase") == "exercise")
        wakeTestScreen()
        val keyA = requireNotNull(args.getString("peer_a_key"))
        val keyB = requireNotNull(args.getString("peer_b_key"))
        NodeController.initialize(context)
        // A node ID is derived from both keys of the identity; the bridge (Rust) is the only place that does it.
        fun nodeId(key: String): String {
            val parsed = NodeController.submit("contact_parse", JSONObject().put("peer", key)).get(10, TimeUnit.SECONDS)
            assertTrue(parsed.toString(), parsed.optBoolean("ok"))
            return parsed.getJSONObject("result").getString("id")
        }
        val alice = nodeId(keyA)
        val bob = nodeId(keyB)
        if (Build.VERSION.SDK_INT >= 33) instrumentation.uiAutomation.grantRuntimePermission(
            context.packageName, Manifest.permission.POST_NOTIFICATIONS)
        if (Build.VERSION.SDK_INT >= 37) instrumentation.uiAutomation.grantRuntimePermission(
            context.packageName, "android.permission.ACCESS_LOCAL_NETWORK")
        if (Build.VERSION.SDK_INT >= 31) listOf(BlePermissions.CONNECT, BlePermissions.ADVERTISE, BlePermissions.SCAN)
            .forEach { instrumentation.uiAutomation.grantRuntimePermission(context.packageName, it) }
        val routes = JSONArray()
        for ((id, arg) in listOf(alice to "peer_a_route", bob to "peer_b_route")) {
            routes.put(JSONObject().put("destination", id).put("via", requireNotNull(args.getString(arg))))
        }
        val listen = if (isolated) requireNotNull(args.getString("listen")) else "0.0.0.0:47051"
        val settings = JSONObject().put("listen", listen)
            .put("contacts", JSONArray(listOf(keyA, keyB))).put("routes", routes)
            .put("protected_links", false).put("forward_secrecy", false).put("discovery", false)
        NodeSwitches.setChoicesForTest(true) // plain links and fixed routes, for the coordinator's two nodes
        val configured = NodeController.submit("configure", settings).get(10, TimeUnit.SECONDS)
        assertTrue(configured.toString(), configured.getBoolean("ok"))
        launchOwner()
        tap(By.res(context.packageName, "network_switch"))
        assertTrue(device.wait(Until.hasObject(By.res(context.packageName, "network_line")
            .textStartsWith("On")), 7000))
        try {
            instrumentation.sendStatus(0, Bundle().apply { putString("pathweft_test_listening", "true") })
            assertDenied("SecurityException", probe(first, "owner_screen"))
            assertStatus("none", probe(first, "access_status"))
            assertStatus("pending", probe(first, "request_access"))
            assertStatus("pending", probe(second, "request_access"))
            assertTrue(context.getSystemService(NotificationManager::class.java).activeNotifications
                .any { it.notification.channelId == "app_access" })
            assertDenied("not approved", probe(first, "inbox"))
            assertDenied("not approved", probe(first, "contacts"))
            assertDenied("not approved", probe(first, "send", "to" to alice, "message" to "pending"))
            assertDenied("Unknown app operation", probe(first, "approve"))
            assertDenied("Invalid app request fields", probe(second, "inbox", "channel" to first))

            openApprovals(fromMainMenu = true)
            tap(approvalRow(first))
            tap(contactRow(alice))
            tap(button("apps_allow"))
            assertStatus("approved", probe(first, "access_status"))
            assertStatus("pending", probe(second, "access_status"))
            assertContacts(listOf(alice), probe(first, "contacts"))
            assertDenied("not approved", probe(second, "contacts"))
            assertDenied("not approved", probe(second, "inbox"))
            assertDenied("outside the app grant", probe(first, "send", "to" to bob, "message" to "blocked"))
            val sent = probe(first, "send", "to" to alice, "message" to "approved by Pathweft")
            assertTrue(sent.toString(), sent.optBoolean("ok"))
            assertTrue(sent.getJSONObject("result").getString("receipt_id").isNotBlank())

            val listing = probe(first, "inbox").getJSONObject("result")
            // E-15: an app sees how many of its own messages expired, and never the other apps' shares.
            assertEquals(listing.toString(), 0, listing.getInt("expired"))
            assertFalse(listing.toString(), listing.has("shares"))
            val inbox = listing.getJSONArray("entries")
            assertEquals(inbox.toString(), 1, inbox.length())
            val row = inbox.getJSONObject(0)
            assertEquals(alice, row.getString("source"))
            assertEquals(first, row.getString("channel"))
            val id = row.getString("message_id")
            val read = probe(first, "inbox_read", "message_id" to id)
            assertEquals("allowed inbound", read.getJSONObject("result").getString("text"))
            assertDenied("not approved", probe(second, "inbox_read", "message_id" to id))

            openApprovals()
            tap(approvalRow(first))
            tap(contactRow(alice))
            tap(contactRow(bob))
            tap(button("apps_save"))
            assertTrue("saved", device.wait(Until.gone(button("apps_save")), 5000))
            assertContacts(listOf(bob), probe(first, "contacts"))
            assertDenied("unknown retained message", probe(first, "inbox_forget", "message_id" to id))
            val edited = probe(first, "inbox").getJSONObject("result").getJSONArray("entries")
            assertEquals(1, edited.length())
            assertEquals(bob, edited.getJSONObject(0).getString("source"))
            val bobId = edited.getJSONObject(0).getString("message_id")
            assertTrue(probe(first, "inbox_forget", "message_id" to bobId).getBoolean("ok"))

            openApprovals()
            tap(approvalRow(first))
            view("apps_page_end").click()
            tap(By.res("android", "button1"))
            assertTrue("back on the Apps place", device.wait(Until.hasObject(By.res(context.packageName, "app_access_list")), 5000))
            assertStatus("none", probe(first, "access_status"))
            assertDenied("not approved", probe(first, "contacts"))
            assertDenied("not approved", probe(first, "inbox"))
        } finally {
            PathweftService.stopForGood(context)
            NodeSwitches.setChoicesForTest(false)
        }
    }

    /** D-17: the owner can approve 32 contacts but not 33, and can swap one later. The network stays stopped. */
    @Test fun pickerAllows32ContactsAndRefusesOneMore() {
        assumeTrue("needs the first approval probe installed", args.getString("approval_phase") == "picker")
        wakeTestScreen()
        NodeController.initialize(context)
        val limit = AppAccess.MAX_CONTACTS
        val saved = NodeController.settings()
        val folder = File(context.cacheDir, "picker-contacts")
        fun configure(settings: JSONObject) {
            val reply = NodeController.submit("configure", settings).get(30, TimeUnit.SECONDS)
            assertTrue(reply.toString(), reply.getBoolean("ok"))
        }
        fun revokeProbe() = AppAccess.list(context).filter { it.caller.packageName == first }
            .forEach { AppAccess.revoke(context, it.caller) }
        fun row(id: String): UiObject2 {
            val label = SavedMessages.shortId(id)
            if (!device.hasObject(By.text(label))) UiScrollable(UiSelector().scrollable(true)).scrollTextIntoView(label)
            return settled(contactRow(id), label)
        }
        // The button at the bottom counts the people chosen: "Allow for 3 people", or "Save for 3 people" after a change.
        fun awaitChosen(count: Int, verb: Int = R.plurals.apps_allow_for) = assertTrue("$count of $limit chosen",
            device.wait(Until.hasObject(By.text(context.resources.getQuantityString(verb, count, count))), 5000))
        fun openPicker() = openPage(first)
        fun granted(): Set<String> {
            val reply = probe(first, "contacts")
            assertTrue(reply.toString(), reply.optBoolean("ok"))
            val array = reply.getJSONObject("result").getJSONArray("contacts")
            assertEquals(limit, array.length())
            return List(array.length(), array::getString).toSet()
        }
        revokeProbe()
        try {
            // Real identities, so that the bridge accepts them as contacts.
            val people = List(limit + 1) {
                JSONObject(NativeBridge.call(File(folder, "$it").path, "identity", "{}")).getJSONObject("result")
            }
            val ids = people.map { it.getString("id") }
            configure(JSONObject(saved).put("contacts", JSONArray(people.map { it.getString("public_key") })))
            assertStatus("pending", probe(first, "request_access"))

            openPicker()
            ids.take(limit).forEachIndexed { index, id ->
                row(id).click()
                awaitChosen(index + 1)
            }
            row(ids.last()).click()
            device.waitForIdle(1500)
            awaitChosen(limit)
            assertFalse("one more stays off", row(ids.last()).isChecked)
            tap(button("apps_allow"))
            assertEquals(ids.take(limit).toSet(), granted())

            openPicker()
            assertTrue(row(ids.first()).isChecked)
            assertFalse("nothing to save before a change", device.hasObject(button("apps_save")))
            row(ids.first()).click()
            awaitChosen(limit - 1, R.plurals.apps_save_for)
            row(ids.last()).click()
            awaitChosen(limit, R.plurals.apps_save_for)
            tap(button("apps_save"))
            assertTrue("saved", device.wait(Until.gone(button("apps_save")), 5000))
            assertEquals(ids.drop(1).toSet(), granted())
        } finally {
            revokeProbe()
            configure(JSONObject(saved))
            folder.deleteRecursively()
        }
    }

    @Test fun pendingAndRevokedStateSurviveAProcessRestart() {
        assumeTrue(args.getString("approval_phase") == "verify")
        wakeTestScreen()
        assertStatus("none", probe(first, "access_status"))
        assertStatus("pending", probe(second, "access_status"))
        assertDenied("not approved", probe(first, "inbox"))
    }
}
