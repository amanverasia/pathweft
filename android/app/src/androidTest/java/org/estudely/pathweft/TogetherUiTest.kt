package org.estudely.pathweft

import android.app.Activity
import android.content.Intent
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
import org.junit.Test

/** The together flow on Add a person (picture 2) with made-up native answers; compile-only here. */
class TogetherUiTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val context = instrumentation.targetContext
    private val device = UiDevice.getInstance(instrumentation)
    private val packageName = context.packageName
    private var opened: Activity? = null
    private var savedOwn: String? = null

    @Before fun prepare() {
        savedOwn = ContactNames.own(context)
        ContactNames.saveOwn(context, "Maya")
        AddPersonActivity.pictureInternet = JSONObject().put("enabled", true).put("state", "on")
            .put("relays", JSONArray().put(JSONObject().put("in_use", true))).put("invites", JSONArray())
        AddPersonActivity.pictureQr = JSONObject()
            .put("invite_id", "1".repeat(64)).put("text", "https://pathweft.com/i#n=Maya&i=AQJk")
            .put("name", "Maya").put("kind", "on_screen").put("expires", System.currentTimeMillis() / 1000 + 900)
            .put("qr", JSONArray(List(21) { "101010101010101010101" }))
        AddPersonActivity.picturePendingOutgoing = JSONObject()
            .put("pending", JSONArray()).put("ready", JSONArray()).put("finishing", JSONArray())
        AddPersonActivity.pictureRequests = JSONObject().put("requests", JSONArray())
        AddPersonActivity.pictureScanResult = null
        AddPersonActivity.pictureScanError = null
        AddPersonActivity.pictureDecideResult = null
        AddPersonActivity.pictureDecideError = null
        AddPersonActivity.pictureDecideDelayMs = 0L
        AddPersonActivity.pictureCancelError = null
        AddPersonActivity.pictureDecideCount = 0
        AddPersonActivity.pictureCancelCount = 0
    }

    @After fun clean() {
        opened?.let { activity -> instrumentation.runOnMainSync { activity.finish() } }
        opened = null
        AddPersonActivity.pictureInternet = null
        AddPersonActivity.pictureQr = null
        AddPersonActivity.pictureStatus = null
        AddPersonActivity.picturePendingOutgoing = null
        AddPersonActivity.pictureRequests = null
        AddPersonActivity.pictureDecideResult = null
        AddPersonActivity.pictureDecideError = null
        AddPersonActivity.pictureDecideDelayMs = 0L
        AddPersonActivity.pictureDecideCount = 0
        AddPersonActivity.pictureCancelCount = 0
        if (savedOwn == null) ContactNames.saveOwn(context, "") else ContactNames.saveOwn(context, savedOwn!!)
    }

    private fun find(selector: BySelector, what: String): UiObject2 =
        device.wait(Until.findObject(selector), 10_000) ?: error("Missing $what: $selector")

    private fun res(name: String) = By.res(packageName, name)

    private fun outgoing(state: String, extra: JSONObject.() -> Unit = {}) = JSONObject()
        .put("state", state).put("invite_id", "2".repeat(64)).put("public_key", "a".repeat(128))
        .put("contact", "b".repeat(64)).put("name", "Ravi")
        .put("code", "48213 90577 16342 70951 38826 05417")
        .put("session_id", JSONObject.NULL).put("match_code", JSONObject.NULL)
        .put("digits_visible", false).put("digits_remaining_ms", 0)
        .put("also_internet", true).put("checking_can_fallback", false).put("checking_expired", false)
        .put("contact_saved", false).put("req_hash_count", 1).put("expires_in_ms", 86400000L)
        .apply(extra)

    private fun status(extra: JSONObject.() -> Unit = {}) = JSONObject()
        .put("refresh", false).put("incoming", JSONObject.NULL).put("outgoing", JSONObject.NULL)
        .put("completed", JSONArray()).put("finishing", JSONArray())
        .put("one_sided", JSONArray()).put("finishing_internet", JSONArray()).apply(extra)

    private fun open(fakeStatus: JSONObject) {
        AddPersonActivity.pictureStatus = fakeStatus
        @Suppress("UNCHECKED_CAST")
        val activity = instrumentation.startActivitySync(Intent(context, AddPersonActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK)) as Activity
        opened = activity
    }

    private fun incoming() = JSONObject()
        .put("session_id", "5".repeat(128)).put("invite_id", "1".repeat(64)).put("req_hash", "6".repeat(64))
        .put("public_key", "a".repeat(128)).put("contact", "b".repeat(64)).put("name", "Maya")
        .put("code", "48213 90577 16342 70951 38826 05417")
        .put("wrong_attempts", 0).put("expires_in_ms", 117000)

    @Test fun scannedPhoneAsksBeforeDigitsAndShowsFallbackAfterChecking() {
        open(status { put("outgoing", outgoing("checking").put("checking_can_fallback", false)) })
        find(By.textContains("Checking with"), "checking card")
        assertFalse("no digits while checking", device.hasObject(res("pair_match_code")))
        assertFalse(device.hasObject(By.text("Reach over the internet instead")))
        instrumentation.runOnMainSync { opened?.finish() }
        open(status { put("outgoing", outgoing("checking").put("checking_can_fallback", true)) })
        find(By.text("Reach over the internet instead"), "fallback after about five seconds")
        find(res("pair_cancel_outgoing"), "Cancel")
    }

    @Test fun incomingSheetTypesSixDigitsAndShowsTriesLeftOnWrongDigits() {
        open(status { put("incoming", incoming()) })
        find(res("pair_sheet"), "connect sheet")
        find(By.textContains("Connect with"), "sheet title")
        val name = find(res("pair_sheet_name"), "name field")
        assertEquals("Maya", name.text)
        val confirm = find(res("pair_sheet_confirm"), "Confirm & add")
        assertFalse("Confirm is off until 6 digits", confirm.isEnabled)
        find(res("pair_sheet_also"), "Also reach over the internet")
        find(By.text("Show full 30-digit safety code"), "expandable code")
        AddPersonActivity.pictureDecideError = "wrong_digits"
        val digits = find(res("pair_sheet_digits"), "digit field")
        digits.text = "111111"
        assertTrue(find(res("pair_sheet_confirm"), "Confirm & add").isEnabled)
        find(res("pair_sheet_confirm"), "Confirm & add").click()
        find(By.text("Wrong digits. 4 tries left."), "tries left")
        assertEquals(1, AddPersonActivity.pictureDecideCount)
        assertFalse("digits cleared until typed again", find(res("pair_sheet_confirm"), "Confirm").isEnabled)
        assertFalse("Digits match never shown from an app comparison", device.hasObject(res("pair_sheet_digits_match")))
        AddPersonActivity.pictureDecideError = null
        AddPersonActivity.pictureDecideResult = JSONObject().put("approved", true).put("finishing", true)
            .put("contact", "b".repeat(64)).put("public_key", "a".repeat(128)).put("also_internet", true)
        find(res("pair_sheet_digits"), "digit field").text = "482917"
        find(res("pair_sheet_confirm"), "Confirm & add").click()
        assertTrue("sheet closes after native approval", device.wait(Until.gone(res("pair_sheet")), 5000))
        assertEquals(2, AddPersonActivity.pictureDecideCount)
    }

    @Test fun backHidesTheSheetAndTheCardOpenBringsItBack() {
        open(status { put("incoming", incoming()) })
        find(res("pair_sheet"), "connect sheet")
        device.pressBack()
        assertTrue("sheet hidden by Back", device.wait(Until.gone(res("pair_sheet")), 5000))
        find(By.textContains("wants to connect"), "the pending card")
        find(res("pair_incoming_open"), "Open").click()
        find(res("pair_sheet"), "sheet back while session lives")
        find(res("pair_sheet_decline"), "Decline stays separate")
    }

    @Test fun decliningCancelsIncomingSessionWithoutUsingDigits() {
        open(status { put("incoming", incoming()) })
        find(res("pair_sheet_decline"), "Decline").click()
        assertTrue(device.wait(Until.gone(res("pair_sheet")), 5000))
        assertEquals(1, AddPersonActivity.pictureCancelCount)
        assertEquals(0, AddPersonActivity.pictureDecideCount)
    }

    @Test fun scanningPhoneShowsDigitsOnlyWhenNativeAllowsThem() {
        open(status { put("outgoing", outgoing("challenged").put("match_code", "482 917").put("digits_visible", false)) })
        find(By.textContains("Waiting for"), "hidden title")
        assertFalse(device.hasObject(res("pair_match_code")))
        instrumentation.runOnMainSync { opened?.finish() }
        open(status { put("outgoing", outgoing("challenged").put("match_code", "482 917").put("digits_visible", true)) })
        val code = find(res("pair_match_code"), "6 digits")
        assertEquals("482 917", code.text)
        find(By.textContains("Tell"), "challenged title")
    }

    @Test fun finishingLocalIsNeverShownAsConnectedSuccess() {
        val finishing = JSONObject().put("invite_id", "3".repeat(64)).put("contact", "c".repeat(64))
            .put("public_key", "d".repeat(128)).put("name", "Maya").put("since", 1L).put("contact_saved", false)
        open(status { put("finishing", JSONArray().put(finishing)) })
        find(By.textContains("Waiting for"), "finishing card")
        assertFalse("never success while finishing", device.hasObject(By.textStartsWith("Connected with")))
    }
}
