package org.estudely.pathweft

import android.app.Activity
import android.content.Intent
import android.os.ParcelFileDescriptor
import android.view.WindowManager
import androidx.test.platform.app.InstrumentationRegistry
import androidx.test.uiautomator.By
import androidx.test.uiautomator.BySelector
import androidx.test.uiautomator.UiDevice
import androidx.test.uiautomator.UiObject2
import androidx.test.uiautomator.UiScrollable
import androidx.test.uiautomator.UiSelector
import androidx.test.uiautomator.Until
import org.json.JSONArray
import org.json.JSONObject
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * The two secure internet pages (invite someone, connection request) with made-up data through the activities'
 * test hooks, so no node is needed: titles, buttons, the spoken safety code, scrolling at 200% text,
 * `FLAG_SECURE`, back behaviour, and a failed approval keeping the typed name. Runs on a wiped emulator.
 */
class InternetPagesUiTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val context = instrumentation.targetContext
    private val device = UiDevice.getInstance(instrumentation)
    private val packageName = context.packageName
    private val settingsPrefs = context.getSharedPreferences("node", 0)
    private var savedSettings: String? = settingsPrefs.getString("settings", null)

    @After fun putBack() {
        settingsPrefs.edit().apply {
            savedSettings?.let { putString("settings", it) } ?: remove("settings")
        }.commit()
        ContactNames.save(context, "c".repeat(64), null)
        ContactNames.save(context, "b".repeat(64), null)
        InviteNames.remove(context, "d".repeat(64))
        InternetInviteActivity.pictureCreated = null
        InternetInviteActivity.pictureStatus = null
        InternetRequestsActivity.pictureRequests = null
        InternetRequestsActivity.pictureStatus = null
        InternetRequestsActivity.pictureChanges = null
        InternetRequestsActivity.pictureDecideError = null
        InternetRequestsActivity.pictureDecideResult = null
        InternetRequestsActivity.pictureDecideCount = 0
        InternetRequestsActivity.pictureDecideDelayMs = 0
        shell("settings put system font_scale 1.0")
        shell("wm size reset")
        shell("wm density reset")
    }

    private fun shell(command: String) {
        ParcelFileDescriptor.AutoCloseInputStream(instrumentation.uiAutomation.executeShellCommand(command)).use { it.readBytes() }
    }

    /**
     * Find [selector], scrolling only while a scrollable is actually on screen (a page that fits its screen has
     * none, and UiScrollable would throw). Reports what was missing instead of a scrolling exception.
     */
    private fun find(selector: BySelector, what: String): UiObject2 {
        device.wait(Until.hasObject(selector), 5000)
        device.findObject(selector)?.let { return it }
        if (device.hasObject(By.scrollable(true))) {
            val scrollable = UiScrollable(UiSelector().scrollable(true))
            var steps = 0
            while (steps < 20) {
                val moved = runCatching { scrollable.scrollForward() }.getOrDefault(false)
                device.findObject(selector)?.let { return it }
                if (!moved) break
                steps++
            }
        }
        error("Missing $what: no object matches $selector")
    }

    private fun res(name: String) = By.res(packageName, name)

    private fun <T : Activity> open(activityClass: Class<T>): T {
        @Suppress("UNCHECKED_CAST")
        return instrumentation.startActivitySync(Intent(context, activityClass)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK)) as T
    }

    private fun assertSecure(activity: Activity) {
        assertTrue("FLAG_SECURE", activity.window.attributes.flags and WindowManager.LayoutParams.FLAG_SECURE != 0)
    }

    private fun request(id: String, code: String) = JSONObject()
        .put("id", id)
        .put("code", code)
        .put("expires", System.currentTimeMillis() / 1000 + 3600)
        .put("relays", JSONArray(listOf("wss://nos.lol/", "wss://nostr.mom/")))
        .put("new_relays", JSONArray())
        .put("public_key", "b".repeat(64))

    private val code = "48213 90577 16342 70951 38826 05417" // as the node sends it
    private val spokenCode = "Safety code: 48213, 90577, 16342, 70951, 38826, 05417"

    /** Made-up status "on", so Approve and Decline are usable, as in the old dialog. */
    private fun statusOn() {
        InternetRequestsActivity.pictureStatus = JSONObject()
            .put("state", "on").put("enabled", true).put("relays", JSONArray())
    }

    private fun invite() {
        val expires = System.currentTimeMillis() / 1000 + 3600
        val id = "1".repeat(64)
        InternetInviteActivity.pictureCreated = JSONObject()
            .put("id", id)
            .put("expires", expires)
            .put("text", "made-up invite for this test")
            .put("relays", JSONArray(listOf("wss://nos.lol/", "wss://nostr.mom/")))
            .put("qr", JSONArray(List(21) { "1".repeat(21) }))
        InternetInviteActivity.pictureStatus = JSONObject()
            .put("state", "on").put("enabled", true)
            .put("invites", JSONArray(listOf(JSONObject().put("id", id).put("expires", expires))))
    }

    @Test fun invitePageTitleButtonsQrAndSecureWindow() {
        invite()
        val activity = instrumentation.startActivitySync(Intent(context, InternetInviteActivity::class.java)
            .putExtra("create", true)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        assertSecure(activity)
        find(By.text("Invite someone"), "the invite title")
        find(By.text("Share invite link"), "Share invite link")
        find(By.text("Copy link"), "Copy link")
        find(By.text("Show QR"), "Show QR").click()
        find(By.desc("QR code of your internet invite"), "the QR code")
    }

    @Test fun requestPageOpensDirectlyWithSpokenCodeButtonsAndSecureWindow() {
        statusOn()
        InternetRequestsActivity.pictureRequests = listOf(request("a".repeat(64), code))
        val activity = open(InternetRequestsActivity::class.java)
        assertSecure(activity)
        find(By.text("Connection request"), "the request title")
        find(By.text("Someone wants to connect"), "the introduction")
        find(By.desc(spokenCode), "the spoken safety code")
        find(res("internet_request_name"), "the name field")
        find(By.text("Decline"), "Decline")
        find(By.text("Approve"), "Approve")
    }

    @Test fun backFromARequestOpenedFromAListReturnsToTheList() {
        statusOn()
        InternetRequestsActivity.pictureRequests = listOf(
            request("a".repeat(64), code),
            request("c".repeat(64), "11122333344445555566667777788888".take(30)))
        open(InternetRequestsActivity::class.java)
        find(By.text("Internet requests"), "the list title")
        find(By.descStartsWith("Someone wants to connect, "), "a request row").click()
        find(By.text("Connection request"), "the request title")
        device.pressBack()
        device.waitForIdle()
        find(By.text("Internet requests"), "the list title after Back")
    }

    @Test fun backFromTheOnlyRequestClosesThePage() {
        statusOn()
        InternetRequestsActivity.pictureRequests = listOf(request("a".repeat(64), code))
        val activity = open(InternetRequestsActivity::class.java)
        find(By.text("Connection request"), "the request title")
        device.pressBack()
        device.waitForIdle()
        assertTrue("the page closed", activity.isFinishing)
        assertTrue(device.wait(Until.gone(By.text("Connection request")), 5000))
    }

    @Test fun bothPagesScrollAtDoubleTextSize() {
        // A small screen at 200% text, so the pages really do not fit even on a tall phone. The size and density
        // are put back in putBack, whatever happens here.
        shell("settings put system font_scale 2.0")
        shell("wm size 720x1280")
        shell("wm density 320")
        statusOn()
        InternetRequestsActivity.pictureRequests = listOf(request("a".repeat(64), code))
        open(InternetRequestsActivity::class.java)
        find(By.text("Connection request"), "the request title")
        find(By.desc(spokenCode), "the spoken safety code")
        find(res("internet_request_name"), "the name field")
        find(By.text("Decline"), "Decline")
        find(By.text("Approve"), "Approve")

        invite()
        instrumentation.startActivitySync(Intent(context, InternetInviteActivity::class.java)
            .putExtra("create", true)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        find(By.text("Invite someone"), "the invite title")
        find(By.text("Share invite link"), "Share invite link")
        find(By.text("Copy link"), "Copy link")
        find(By.text("Show QR"), "Show QR")
    }

    @Test fun aFailedApprovalOrDeclineKeepsThePageAndTheTypedName() {
        statusOn()
        InternetRequestsActivity.pictureRequests = listOf(request("a".repeat(64), code))
        InternetRequestsActivity.pictureDecideError = "internet:busy"
        open(InternetRequestsActivity::class.java)
        // This page opened by itself, so its buttons ignore the first 500 ms.
        Thread.sleep(600)
        val name = find(res("internet_request_name"), "the name field")
        name.text = "Ravi"
        find(By.text("Approve"), "Approve").click()
        assertNotNull("the failure message",
            device.wait(Until.hasObject(By.text("Pathweft is busy. Wait a moment and try again.")), 5000))
        find(By.text("Connection request"), "still on the request page")
        assertEquals("Ravi", find(res("internet_request_name"), "the name field").text)
        assertTrue(find(By.text("Approve"), "Approve still there").isEnabled)
        find(By.text("Decline"), "Decline").click()
        assertEquals("Ravi", find(res("internet_request_name"), "the name field").text)
    }

    private fun decideSucceedsSlowly() {
        statusOn()
        InternetRequestsActivity.pictureDecideResult = JSONObject().put("public_key", "b".repeat(64))
        InternetRequestsActivity.pictureDecideDelayMs = 3000
    }

    @Test fun doubleTapOnApproveMakesOneCall() {
        decideSucceedsSlowly()
        InternetRequestsActivity.pictureRequests = listOf(request("a".repeat(64), code))
        open(InternetRequestsActivity::class.java)
        Thread.sleep(600) // A page opened by itself ignores the first 500 ms.
        val approve = find(By.text("Approve"), "Approve")
        val decline = find(By.text("Decline"), "Decline")
        approve.click()
        assertTrue("Approve looks and reads disabled while deciding", !approve.isEnabled)
        assertTrue("Decline looks and reads disabled while deciding", !decline.isEnabled)
        runCatching { approve.click() }
        assertEquals(1, InternetRequestsActivity.pictureDecideCount)
        // And after the decision the list shows, never the next request by itself.
        find(By.text("Internet requests"), "the list after the decision")
        assertEquals(1, InternetRequestsActivity.pictureDecideCount)
    }

    @Test fun approveThenDeclineMakesOneCall() {
        decideSucceedsSlowly()
        InternetRequestsActivity.pictureRequests = listOf(request("a".repeat(64), code))
        open(InternetRequestsActivity::class.java)
        Thread.sleep(600)
        val approve = find(By.text("Approve"), "Approve")
        val decline = find(By.text("Decline"), "Decline")
        approve.click()
        assertTrue("Approve is disabled while deciding", !approve.isEnabled)
        assertTrue("Decline is disabled while deciding", !decline.isEnabled)
        runCatching { decline.click() }
        runCatching { approve.click() }
        assertEquals(1, InternetRequestsActivity.pictureDecideCount)
        find(By.text("Internet requests"), "the list after the decision")
        assertEquals(1, InternetRequestsActivity.pictureDecideCount)
    }

    @Test fun twoWaitingRequestsDoubleTapApprovesExactlyOne() {
        decideSucceedsSlowly()
        InternetRequestsActivity.pictureRequests = listOf(
            request("a".repeat(64), code),
            request("c".repeat(64), "11122333344445555566667777788888".take(30)))
        open(InternetRequestsActivity::class.java)
        find(By.descStartsWith("Someone wants to connect, "), "a request row").click()
        val approve = find(By.text("Approve"), "Approve")
        val decline = find(By.text("Decline"), "Decline")
        approve.click()
        assertTrue("Approve is disabled while deciding", !approve.isEnabled)
        assertTrue("Decline is disabled while deciding", !decline.isEnabled)
        runCatching { approve.click() }
        assertEquals(1, InternetRequestsActivity.pictureDecideCount)
        find(By.text("Internet requests"), "the list after the decision")
        assertEquals(1, InternetRequestsActivity.pictureDecideCount)
    }

    /** Saved contacts on this phone, as the real settings hold them: contacts is a JSON array. */
    private fun savedContacts(vararg keys: String) {
        val json = JSONObject().put("name", "Android").put("listen", "127.0.0.1:0").put("relay", true)
            .put("contacts", JSONArray().apply { keys.forEach { put(it) } }).put("routes", JSONArray())
        assertTrue(settingsPrefs.edit().putString("settings", json.toString()).commit())
    }

    @Test fun anInviteNameTooCloseToAnotherContactIsLeftOutWarnedAndRefused() {
        statusOn()
        val other = "c".repeat(64)
        savedContacts(other)
        ContactNames.save(context, other, "Ravi", now = true)
        InviteNames.save(context, "d".repeat(64), "Ravi")
        val row = request("a".repeat(64), code).put("invite", "d".repeat(64))
        InternetRequestsActivity.pictureRequests = listOf(row)
        open(InternetRequestsActivity::class.java)
        // An empty EditText reports its hint as its text.
        val fieldText = find(res("internet_request_name"), "the name field").text
        assertTrue("field left empty (hint shown): $fieldText",
            fieldText.isEmpty() || fieldText == context.getString(R.string.internet_name))
        find(By.textContains("already have a contact called"), "the different-key warning")
        Thread.sleep(600)
        find(res("internet_request_name"), "the name field").text = "Ravi"
        find(By.text("Approve"), "Approve").click()
        assertEquals("nothing was approved for the refused name", 0, InternetRequestsActivity.pictureDecideCount)
    }

    @Test fun anInviteNameLikeThisPhonesOwnNameIsLeftOutWarnedAndRefused() {
        statusOn()
        ContactNames.saveOwn(context, "Ravi")
        InviteNames.save(context, "d".repeat(64), "Ravi")
        val row = request("a".repeat(64), code).put("invite", "d".repeat(64))
        InternetRequestsActivity.pictureRequests = listOf(row)
        open(InternetRequestsActivity::class.java)
        val fieldText = find(res("internet_request_name"), "the name field").text
        assertTrue("field left empty (hint shown): $fieldText",
            fieldText.isEmpty() || fieldText == context.getString(R.string.internet_name))
        find(By.text("This is your own name. Give this person another name."), "the own name warning")
        Thread.sleep(600)
        find(res("internet_request_name"), "the name field").text = "Ravi"
        find(By.text("Approve"), "Approve").click()
        assertEquals("nothing was approved for the refused name", 0, InternetRequestsActivity.pictureDecideCount)
        ContactNames.saveOwn(context, "")
    }

    @Test fun theEditedInviteNameWinsOverTheOriginalAfterRecreation() {
        invite()
        InviteNames.save(context, "1".repeat(64), "Edited")
        @Suppress("UNCHECKED_CAST")
        val activity = instrumentation.startActivitySync(Intent(context, InternetInviteActivity::class.java)
            .putExtra("create", true)
            .putExtra(InternetInviteActivity.EXTRA_FOR_NAME, "Original")
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK)) as Activity
        assertEquals("Edited", find(res("invite_for_name"), "the for-name field").text)
        instrumentation.runOnMainSync { activity.recreate() }
        device.waitForIdle()
        assertEquals("Edited", find(res("invite_for_name"), "the for-name field after recreation").text)
        InviteNames.remove(context, "1".repeat(64))
    }

    @Test fun aClearedSavedNameIsRefilledWhenApproving() {
        statusOn()
        savedContacts("b".repeat(64))
        ContactNames.save(context, "b".repeat(64), "Ravi", now = true)
        InternetRequestsActivity.pictureRequests = listOf(request("a".repeat(64), code))
        open(InternetRequestsActivity::class.java)
        val field = find(res("internet_request_name"), "the name field")
        assertEquals("Ravi", field.text)
        field.text = ""
        Thread.sleep(600)
        find(By.text("Approve"), "Approve").click()
        assertEquals("the saved name is refilled, not dropped",
            "Ravi", find(res("internet_request_name"), "the name field").text)
        assertEquals(0, InternetRequestsActivity.pictureDecideCount)
    }

    @Test fun aRequestFromANamedContactPrefillsTheSavedName() {
        statusOn()
        savedContacts("b".repeat(64))
        ContactNames.save(context, "b".repeat(64), "Ravi", now = true)
        InviteNames.save(context, "d".repeat(64), "Someone Else")
        val row = request("a".repeat(64), code).put("invite", "d".repeat(64))
        InternetRequestsActivity.pictureRequests = listOf(row)
        open(InternetRequestsActivity::class.java)
        assertEquals("Ravi", find(res("internet_request_name"), "the name field").text)
    }

    @Test fun relayChangeRowIsOneClickableSpokenNode() {
        // Two changes: with one, showChanges opens the consent dialog at once and the row is behind it.
        InternetRequestsActivity.pictureChanges = listOf(
            JSONObject()
                .put("contact", "d".repeat(64))
                .put("public_key", "b".repeat(64))
                .put("relays", JSONArray(listOf("wss://nos.lol/")))
                .put("new_relays", JSONArray()),
            JSONObject()
                .put("contact", "e".repeat(64))
                .put("public_key", "c".repeat(64))
                .put("relays", JSONArray(listOf("wss://nostr.mom/")))
                .put("new_relays", JSONArray()))
        instrumentation.startActivitySync(Intent(context, InternetRequestsActivity::class.java)
            .putExtra("changes", true)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        val row = find(By.descContains("now receives messages at"), "the relay-change row")
        assertTrue("the described row is clickable", row.isClickable)
    }
}
