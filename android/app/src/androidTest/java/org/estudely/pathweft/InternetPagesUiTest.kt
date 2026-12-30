package org.estudely.pathweft

import android.app.Activity
import android.content.Intent
import android.view.WindowManager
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
import org.junit.Test

/** Connection request and Finish connecting pages with made-up native answers; compile-only here. */
class InternetPagesUiTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val context = instrumentation.targetContext
    private val device = UiDevice.getInstance(instrumentation)
    private val packageName = context.packageName
    private val key = "b".repeat(128)
    private val inviteId = "d".repeat(64)
    private val code = "48213 90577 16342 70951 38826 05417"
    private val spokenCode = "Safety code: 48213, 90577, 16342, 70951, 38826, 05417"

    @After fun putBack() {
        InternetRequestsActivity.pictureRequests = null
        InternetRequestsActivity.pictureStatus = null
        InternetRequestsActivity.pictureChanges = null
        InternetRequestsActivity.pictureDecideError = null
        InternetRequestsActivity.pictureDecideResult = null
        InternetRequestsActivity.pictureDecideCount = 0
        InternetRequestsActivity.pictureDecideDelayMs = 0
        InternetRequestsActivity.picturePendingOutgoing = null
        InternetRequestsActivity.pictureSavedAndUnblocked = null
        FinishConnectingActivity.picturePending = null
        FinishConnectingActivity.pictureFinishError = null
        FinishConnectingActivity.pictureFinishResult = null
        FinishConnectingActivity.pictureCancelError = null
        FinishConnectingActivity.pictureCancelOk = null
        FinishConnectingActivity.pictureOffline = null
        FinishConnectingActivity.pictureFinishCount = 0
        FinishConnectingActivity.pictureCancelCount = 0
        FinishConnectingActivity.pictureFinishDelayMs = 0
        FinishConnectingActivity.pictureCancelDelayMs = 0
        InviteNames.remove(context, inviteId)
    }

    private fun find(what: String, selector: BySelector): UiObject2 {
        device.wait(Until.hasObject(selector), 5000)
        device.findObject(selector)?.let { return it }
        error("Missing $what: $selector")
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

    private fun request(id: String = "a".repeat(64), publicKey: String = key) = JSONObject()
        .put("id", id).put("invite", inviteId)
        .put("public_key", publicKey).put("contact", "e".repeat(64))
        .put("code", code)
        .put("expires", System.currentTimeMillis() / 1000 + 7200)
        .put("relays", JSONArray(listOf("wss://relay.damus.io/", "wss://nos.lol/")))
        .put("new_relays", JSONArray())

    private fun statusOn() {
        InternetRequestsActivity.pictureStatus = JSONObject()
            .put("state", "on").put("enabled", true).put("relays", JSONArray())
    }

    private fun pending(finishing: JSONArray = JSONArray()) = JSONObject()
        .put("pending", JSONArray()).put("ready", JSONArray()).put("finishing", finishing)

    private fun finishingRow() = JSONObject()
        .put("invite_id", inviteId).put("contact", "e".repeat(64)).put("public_key", key)
        .put("name", "Ravi").put("since", 1L).put("status", "waiting_for_other_phone")

    @Test fun requestPageShowsSpokenCodeNameButtonsExpiryAndSecureWindow() {
        statusOn()
        InviteNames.save(context, inviteId, "Ravi")
        InternetRequestsActivity.pictureRequests = listOf(request())
        InternetRequestsActivity.picturePendingOutgoing = pending()
        val activity = open(InternetRequestsActivity::class.java)
        assertSecure(activity)
        find("title", By.text("Connection request"))
        find("intro", By.textContains("used your link and wants to connect"))
        find("spoken code", By.desc(spokenCode))
        assertEquals("Ravi", find("name field", res("internet_request_name")).text)
        find("Decline", By.text("Decline"))
        val approve = find("Approve", By.text("Approve"))
        assertTrue(approve.isEnabled)
        find("expiry", By.textContains("Ends in"))
    }

    @Test fun approveSendsOnceThenShowsFinishingNeverSuccessUntilDone() {
        statusOn()
        InternetRequestsActivity.pictureRequests = listOf(request())
        InternetRequestsActivity.pictureDecideResult = JSONObject().put("approved", true).put("public_key", key)
        InternetRequestsActivity.pictureDecideDelayMs = 1500
        InternetRequestsActivity.picturePendingOutgoing = pending(JSONArray().put(finishingRow()))
        open(InternetRequestsActivity::class.java)
        Thread.sleep(600)
        val approve = find("Approve", By.text("Approve"))
        approve.click()
        runCatching { approve.click() }
        Thread.sleep(2000)
        assertEquals("double tap sends once", 1, InternetRequestsActivity.pictureDecideCount)
        find("finishing card", res("pair_request_finish_card"))
        find("waiting badge", By.textContains("Finishing · Waiting for"))
        assertFalse("never success while finishing", device.hasObject(By.textStartsWith("Connected with")))
    }

    @Test fun finishingTurnsIntoConnectedOnlyAfterNativeClearsTheRow() {
        statusOn()
        InternetRequestsActivity.pictureRequests = listOf(request())
        InternetRequestsActivity.pictureDecideResult = JSONObject().put("approved", true).put("public_key", key)
        InternetRequestsActivity.picturePendingOutgoing = pending(JSONArray().put(finishingRow()))
        open(InternetRequestsActivity::class.java)
        Thread.sleep(600)
        find("Approve", By.text("Approve")).click()
        find("finishing card", res("pair_request_finish_card"))
        InternetRequestsActivity.picturePendingOutgoing = pending()
        InternetRequestsActivity.pictureSavedAndUnblocked = true
        find("connected", By.textStartsWith("Connected with"))
        find("Done", res("pair_request_done"))
    }

    @Test fun failedApprovalKeepsTypedNameAndAllowsRetry() {
        statusOn()
        InternetRequestsActivity.pictureRequests = listOf(request())
        InternetRequestsActivity.pictureDecideError = "internet:busy"
        open(InternetRequestsActivity::class.java)
        val field = find("name", res("internet_request_name"))
        field.text = "Ravi"
        Thread.sleep(600)
        find("Approve", By.text("Approve")).click()
        find("busy", By.text("Pathweft is busy. Wait a moment and try again."))
        assertEquals("Ravi", find("name", res("internet_request_name")).text)
        assertTrue(find("Approve", By.text("Approve")).isEnabled)
        assertEquals(1, InternetRequestsActivity.pictureDecideCount)
    }

    @Test fun declineShowsEmptyListAfterAnswer() {
        statusOn()
        InternetRequestsActivity.pictureRequests = listOf(request())
        InternetRequestsActivity.pictureDecideResult = JSONObject().put("approved", false)
        open(InternetRequestsActivity::class.java)
        Thread.sleep(600)
        InternetRequestsActivity.pictureRequests = emptyList()
        find("Decline", By.text("Decline")).click()
        find("declined", By.text("Declined. They are not told."))
        find("empty list", By.text("No connection requests are waiting."))
    }

    @Test fun severalRequestsOpenTheListFirst() {
        statusOn()
        InternetRequestsActivity.pictureRequests = listOf(request("a".repeat(64)), request("b".repeat(64), "c".repeat(128)))
        InternetRequestsActivity.picturePendingOutgoing = pending()
        open(InternetRequestsActivity::class.java)
        find("list title", By.text("Connection requests"))
        find("row", By.text("Someone wants to connect"))
    }

    @Test fun nameConflictAndOwnNameAreRefusedBeforeSending() {
        statusOn()
        InviteNames.save(context, inviteId, "Maya")
        InternetRequestsActivity.pictureRequests = listOf(request())
        val duplicates = context.getSharedPreferences("contacts", 0)
        val savedNames = duplicates.getString("names", null)
        val savedSettings = context.getSharedPreferences("node", 0).getString("settings", null)
        val otherKey = "c".repeat(128)
        duplicates.edit().putString("names", JSONObject().put(otherKey, "Ravi").toString()).commit()
        context.getSharedPreferences("node", 0).edit().putString("settings",
            JSONObject().put("contacts", JSONArray().put(otherKey)).toString()).commit()
        try {
            open(InternetRequestsActivity::class.java)
            Thread.sleep(600)
            find("name field", res("internet_request_name")).text = "ravi"
            find("Approve", By.text("Approve")).click()
            find("conflict", By.textContains("too close to the name of another contact"))
            assertEquals(0, InternetRequestsActivity.pictureDecideCount)
        } finally {
            duplicates.edit().apply { if (savedNames == null) remove("names") else putString("names", savedNames) }.commit()
            context.getSharedPreferences("node", 0).edit().apply {
                if (savedSettings == null) remove("settings") else putString("settings", savedSettings)
            }.commit()
        }
    }

    private fun ready(alreadyContact: Boolean = false, expires: Long = System.currentTimeMillis() / 1000 + 7 * 86400) =
        JSONObject().put("invite_id", "7".repeat(64)).put("contact", "e".repeat(64))
            .put("public_key", key).put("name", "Maya").put("code", code)
            .put("expires", expires).put("already_contact", alreadyContact).put("status", "ready_to_finish")

    private fun finishPending(row: JSONObject = ready()) =
        JSONObject().put("pending", JSONArray()).put("ready", JSONArray().put(row)).put("finishing", JSONArray())

    @Test fun finishConnectingNeedsTheTickAndAddsOnlyAfterNativeAgrees() {
        FinishConnectingActivity.picturePending = finishPending()
        FinishConnectingActivity.pictureFinishResult = JSONObject().put("connected", true).put("public_key", key)
        val activity = open(FinishConnectingActivity::class.java)
        assertSecure(activity)
        find("finish title", By.text("Finish connecting"))
        find("ready badge", By.text("Ready to finish"))
        find("heading", By.textContains("approved your request"))
        find("code", res("pair_finish_code"))
        find("plain 7 days", By.text("Confirm within 7 days."))
        val tick = find("compare box", res("pair_finish_compare"))
        val add = find("Add Maya", res("pair_finish_add"))
        assertFalse("Add is off until ticked", add.isEnabled)
        tick.click()
        assertTrue("Add enabled after tick", find("Add Maya", res("pair_finish_add")).isEnabled)
        find("Add Maya", res("pair_finish_add")).click()
        find("success", By.textStartsWith("Connected with"))
        assertEquals(1, FinishConnectingActivity.pictureFinishCount)
        find("Done", res("pair_finish_done"))
    }

    @Test fun finishConnectingAlreadyContactNeedsNoTickAndShowsNotReadyError() {
        FinishConnectingActivity.picturePending = finishPending(ready(alreadyContact = true))
        FinishConnectingActivity.pictureFinishError = "internet:not_ready"
        open(FinishConnectingActivity::class.java)
        assertFalse("no code check for an existing contact", device.hasObject(res("pair_finish_compare")))
        val add = find("Add Maya", res("pair_finish_add"))
        assertTrue(add.isEnabled)
        add.click()
        find("not ready text", By.text(
            "This request is not ready to finish yet. Wait for their phone to approve, then try again."))
    }

    @Test fun expiredFinishCannotAddAndCancelErrorsArePlain() {
        FinishConnectingActivity.picturePending = finishPending(ready(expires = System.currentTimeMillis() / 1000 - 5))
        FinishConnectingActivity.pictureCancelError = "internet:not_cancellable"
        open(FinishConnectingActivity::class.java)
        find("expired text", By.text("This finish request has expired. Ask them for a new link."))
        assertFalse(find("Add Maya", res("pair_finish_add")).isEnabled)
        find("Cancel request", res("pair_finish_cancel")).click()
        find("cancel error", By.text("This request cannot be cancelled now. It is already finishing."))
        assertEquals(1, FinishConnectingActivity.pictureCancelCount)
    }

    @Test fun connectedIsNotShownWhenTheContactWasDeletedOrBlocked() {
        statusOn()
        InternetRequestsActivity.pictureRequests = listOf(request())
        InternetRequestsActivity.pictureDecideResult = JSONObject().put("approved", true).put("public_key", key)
        InternetRequestsActivity.picturePendingOutgoing = pending(JSONArray().put(finishingRow()))
        open(InternetRequestsActivity::class.java)
        Thread.sleep(600)
        find("Approve", By.text("Approve")).click()
        find("finishing card", res("pair_request_finish_card"))
        InternetRequestsActivity.picturePendingOutgoing = pending()
        InternetRequestsActivity.pictureSavedAndUnblocked = false
        find("gone text", By.text("This contact is no longer saved or is blocked."))
        assertFalse("no Connected for a deleted or blocked contact", device.hasObject(By.textStartsWith("Connected with")))
    }

    @Test fun finishConnectingWithNetworkOffOffersToTurnItOn() {
        FinishConnectingActivity.pictureOffline = true
        open(FinishConnectingActivity::class.java)
        find("off title", By.text("Pathweft is off"))
        find("turn on", res("pair_turn_on"))
        find("turn on text", By.text("Turn Pathweft on"))
    }

    @Test fun finishConnectingEmptySaysNothingIsWaiting() {
        FinishConnectingActivity.picturePending = pending()
        open(FinishConnectingActivity::class.java)
        find("empty", By.text("Nothing is waiting to finish."))
        find("back", By.text(context.getString(R.string.pair_finish_back)))
    }

    @Test fun connectedShowsMessageAndDoneMovesToTheNextReadyCard() {
        val second = ready().put("public_key", "c".repeat(128)).put("contact", "f".repeat(64))
            .put("name", "Sam").put("invite_id", "8".repeat(64))
        FinishConnectingActivity.picturePending = JSONObject().put("pending", JSONArray())
            .put("ready", JSONArray().put(ready()).put(second)).put("finishing", JSONArray())
        FinishConnectingActivity.pictureFinishResult = JSONObject().put("connected", true).put("public_key", key)
        open(FinishConnectingActivity::class.java)
        find("compare box", res("pair_finish_compare")).click()
        find("Add Maya", res("pair_finish_add")).click()
        find("message", res("pair_finish_message"))
        find("Done", res("pair_finish_done")).click()
        find("next card still shown", By.textContains("Sam"))
        assertFalse("never the empty page after a connection",
            device.hasObject(By.text("Nothing is waiting to finish.")))
    }
}
