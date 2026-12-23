package org.estudely.pathweft

import android.content.Intent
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
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test

/**
 * delivery check (D-94): instrumented test for the "Help test delivery" switch, both bottom-sheet
 * questions and the "What is sent" page, driven by a made-up bridge answer.
 */
class DeliveryCheckUiTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val context = instrumentation.targetContext
    private val device = UiDevice.getInstance(instrumentation)
    private val packageName = context.packageName

    private var checkOn = false
    private var lastDeleteResults: Boolean? = null

    private val fakeBridge = object : DeliveryCheckBridge {
        override fun isRunning(): Boolean = true

        override fun checkStatus(): JSONObject {
            val report = JSONObject()
                .put("v", 1)
                .put("tester", "7F3K92QD")
                .put("app", "0.3.15 (18)")
                .put("phone", "motorola moto g52")
                .put("android", "17")
                .put("day", "2026-12-30")
                .put("sent", JSONArray().put(
                    JSONObject()
                        .put("day", "2026-12-29")
                        .put("over", "bluetooth")
                        .put("left", 100)
                        .put("receipt", 104)
                        .put("result", "delivered")
                ))
                .put("got", JSONArray().put(JSONObject().put("from", "Q8MZ41TA").put("seq", 1).put("at", 200)))
            return JSONObject().put("ok", true).put(
                "result",
                JSONObject()
                    .put("available", true)
                    .put("on", checkOn)
                    .put("tester", if (checkOn) "7F3K92QD" else JSONObject.NULL)
                    .put("tester_display", if (checkOn) "7F3K-92QD" else JSONObject.NULL)
                    .put("taking_part", if (checkOn) JSONArray().put("contact_bea") else JSONArray())
                    .put("not_taking_part", if (checkOn) JSONArray().put("contact_eli") else JSONArray())
                    .put("last_report", if (checkOn) report else JSONObject.NULL)
                    .put("delete_pending", false),
            )
        }

        override fun checkSet(payload: JSONObject): JSONObject {
            checkOn = payload.optBoolean("on", false)
            if (!checkOn) lastDeleteResults = payload.optBoolean("delete_results", false)
            return checkStatus()
        }

        override fun checkNextUpload(): JSONObject =
            JSONObject().put("ok", true).put("result", JSONObject().put("action", "none"))

        override fun checkSendNow(): JSONObject =
            JSONObject().put("ok", true).put("result", JSONObject().put("outcome", "nothing_new"))

        override fun checkUploaded(id: String?, deletion: Boolean, ok: Boolean): JSONObject = checkStatus()

        override fun internetStatus(): JSONObject = JSONObject().put(
            "ok",
            true,
        ).put("result", JSONObject().put("network", JSONObject().put("known", true).put("eligible", true).put("reason", "ok")))
    }

    @Before fun setUp() {
        checkOn = false
        lastDeleteResults = null
        DeliveryCheckKey.appKeyForTest = "0123456789abcdef0123456789abcdef"
        DeliveryCheck.bridgeForTest = fakeBridge
        DeliveryCheck.contactNamesForTest = mapOf("contact_bea" to "Bea", "contact_eli" to "Eli")
        Terms.agree(context)
        Guide.markSeen(context)
    }

    @After fun tearDown() {
        DeliveryCheck.bridgeForTest = null
        DeliveryCheck.contactNamesForTest = null
        DeliveryCheckKey.appKeyForTest = null
    }

    private fun res(name: String): BySelector = By.res(packageName, name)

    private fun find(selector: BySelector, what: String): UiObject2 {
        device.wait(Until.findObject(selector), 3000)?.let { return it }
        if (device.hasObject(By.scrollable(true))) UiScrollable(UiSelector().scrollable(true)).flingToEnd(5)
        return device.wait(Until.findObject(selector), 5000) ?: error("Missing $what")
    }

    @Test fun switchTurnOnWhatIsSentAndTurnOff() {
        context.startActivity(
            Intent(context, SettingsPlaceActivity::class.java)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK),
        )
        assertTrue(device.wait(Until.hasObject(res("settings_list")), 10_000))

        // Switch starts off and "What is sent" is absent.
        val toggle = find(res("settings_delivery_check"), "Help test delivery switch")
        assertTrue(toggle.isCheckable)
        assertFalse(toggle.isChecked)
        assertFalse(device.hasObject(res("settings_delivery_check_sent")))

        // Tap switch -> turn-on bottom sheet with the design wording.
        toggle.click()
        assertNotNull(device.wait(Until.findObject(By.text("Help test delivery?")), 5000))
        find(res("delivery_check_turn_on"), "Turn on").click()

        // Switch is now on and "What is sent" appears underneath.
        assertTrue(device.wait(Until.hasObject(res("settings_delivery_check").checked(true)), 5000))
        val whatIsSent = find(res("settings_delivery_check_sent"), "What is sent")
        whatIsSent.click()

        // "What is sent" page shows header, summary, and local contact names.
        val header = find(res("delivery_check_sent_header"), "report header")
        assertTrue(header.text.contains("7F3K-92QD"))
        val participants = find(res("delivery_check_sent_participants"), "participants")
        assertTrue(participants.text.contains("Bea"))
        assertTrue(participants.text.contains("Eli"))

        // "Send now" button is on the page while the switch is on; pressing it shows its line.
        val sendNow = find(res("delivery_check_send_now"), "Send now button")
        assertTrue(sendNow.text.contains("Send now"))
        assertTrue(sendNow.isEnabled)
        sendNow.click()
        val sendStatus = device.wait(Until.findObject(By.text("Nothing new to send.")), 5000)
        assertNotNull("status line after Send now", sendStatus)
        device.pressBack()

        // Tap switch again -> turn-off bottom sheet with ticked delete checkbox.
        find(res("settings_delivery_check"), "Help test delivery switch").click()
        assertNotNull(device.wait(Until.findObject(By.text("Stop helping test delivery?")), 5000))
        val deleteBox = find(res("delivery_check_delete_box"), "Also delete checkbox")
        assertTrue("delete checkbox defaults to checked", deleteBox.isChecked)
        find(res("delivery_check_turn_off"), "Turn off").click()

        assertTrue(device.wait(Until.hasObject(res("settings_delivery_check").checked(false)), 5000))
        assertTrue(device.wait(Until.gone(res("settings_delivery_check_sent")), 5000))
        assertTrue(lastDeleteResults == true)
    }
}
