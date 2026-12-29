package org.estudely.pathweft

import android.content.Intent
import android.os.SystemClock
import androidx.test.platform.app.InstrumentationRegistry
import androidx.test.runner.lifecycle.ActivityLifecycleMonitorRegistry
import androidx.test.runner.lifecycle.Stage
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
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicReference

/**
 * delivery check (D-94 / D-101): instrumented test for the "Help test delivery" switch, both
 * bottom-sheet questions and the "Help test delivery" page, driven by a made-up bridge answer.
 */
class DeliveryCheckUiTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val context = instrumentation.targetContext
    private val device = UiDevice.getInstance(instrumentation)
    private val packageName = context.packageName

    @Volatile private var checkOn = false
    @Volatile private var bridgeRunning = true
    @Volatile private var failStatusBusy = false
    private val statusCalls = AtomicInteger(0)
    private var lastDeleteResults: Boolean? = null
    @Volatile private var fakePeople: JSONArray? = null
    @Volatile private var fakeTestNowReply: (() -> JSONObject)? = null

    private val fakeBridge = object : DeliveryCheckBridge {
        override fun isRunning(): Boolean = bridgeRunning

        override fun checkStatus(): JSONObject {
            statusCalls.incrementAndGet()
            if (failStatusBusy) {
                return JSONObject().put("ok", false).put("error", "check:busy")
            }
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
            val result = JSONObject()
                .put("available", true)
                .put("on", checkOn)
                .put("tester", if (checkOn) "7F3K92QD" else JSONObject.NULL)
                .put("tester_display", if (checkOn) "7F3K-92QD" else JSONObject.NULL)
                .put("taking_part", if (checkOn) JSONArray().put("contact_bea") else JSONArray())
                .put("not_taking_part", if (checkOn) JSONArray().put("contact_eli") else JSONArray())
                .put("last_report", if (checkOn) report else JSONObject.NULL)
                .put("delete_pending", false)
            if (checkOn) fakePeople?.let { result.put("people", it) }
            return JSONObject().put("ok", true).put("result", result)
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

        override fun checkTestNow(): JSONObject =
            fakeTestNowReply?.invoke() ?: JSONObject().put("ok", false).put("error", "unknown native operation")

        override fun checkUploaded(id: String?, deletion: Boolean, ok: Boolean): JSONObject = checkStatus()

        override fun internetStatus(): JSONObject = JSONObject().put(
            "ok",
            true,
        ).put("result", JSONObject().put("network", JSONObject().put("known", true).put("eligible", true).put("reason", "ok")))
    }

    @Before fun setUp() {
        checkOn = false
        bridgeRunning = true
        failStatusBusy = false
        statusCalls.set(0)
        lastDeleteResults = null
        fakePeople = null
        fakeTestNowReply = null
        TestingTelemetry.requiredForTest = false
        CheckPrefs.storeForTest = MemoryCheckPrefsStore()
        DeliveryCheckKey.appKeyForTest = "0123456789abcdef0123456789abcdef"
        DeliveryCheck.bridgeForTest = fakeBridge
        DeliveryCheck.contactNamesForTest = mapOf(
            "contact_bea" to "Bea",
            "contact_dev" to "Dev",
            "contact_mira" to "Mira",
            "contact_eli" to "Eli",
            "contact_sam" to "Sam",
            "contact_leo" to "Leo",
            "contact_chen" to "Chen",
        )
        Terms.agree(context)
        Guide.markSeen(context)
    }

    @After fun tearDown() {
        DeliveryCheck.bridgeForTest = null
        DeliveryCheck.contactNamesForTest = null
        DeliveryCheckKey.appKeyForTest = null
        CheckPrefs.storeForTest = null
        TestingTelemetry.requiredForTest = null
        device.setOrientationNatural()
        device.unfreezeRotation()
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

        // Switch is now on and "Tests and results" appears underneath.
        assertTrue(device.wait(Until.hasObject(res("settings_delivery_check").checked(true)), 5000))
        val testsAndResults = find(res("settings_delivery_check_sent"), "Tests and results")
        assertTrue(testsAndResults.text?.contains("Tests and results") == true ||
            device.hasObject(By.text("Tests and results")))
        testsAndResults.click()

        // "Help test delivery" page shows title, header, summary, and local contact names.
        assertNotNull(device.wait(Until.findObject(By.text("Help test delivery")), 5000))
        val header = find(res("delivery_check_sent_header"), "report header")
        assertTrue(header.text.contains("7F3K-92QD"))
        // E-101: the header names the version running now, not the older one in the last report.
        assertTrue(header.text, header.text.contains("Pathweft ${BuildConfig.VERSION_NAME} "))
        assertFalse(header.text, header.text.contains("0.3.15"))
        val participants = find(res("delivery_check_sent_participants"), "participants")
        assertTrue(participants.text.contains("Bea"))
        assertTrue(participants.text.contains("Eli"))

        // "Send the results now" button is on the page while the switch is on; pressing it shows its line.
        val sendNow = find(res("delivery_check_send_now"), "Send the results now button")
        assertTrue(sendNow.text.contains("Send the results now"))
        assertTrue(sendNow.isEnabled)
        sendNow.click()
        val sendStatus = device.wait(Until.findObject(By.text("Nothing new to send.")), 5000)
        assertNotNull("status line after Send the results now", sendStatus)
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

    private fun findAnywhere(selector: BySelector, what: String): UiObject2 {
        device.wait(Until.findObject(selector), 2000)?.let { return it }
        if (device.hasObject(By.scrollable(true))) {
            UiScrollable(UiSelector().scrollable(true)).scrollToBeginning(5)
            device.wait(Until.findObject(selector), 1500)?.let { return it }
            for (i in 0 until 8) {
                UiScrollable(UiSelector().scrollable(true)).scrollForward()
                device.wait(Until.findObject(selector), 1000)?.let { return it }
            }
        }
        error("Missing $what")
    }

    private fun person(id: String, state: String, internetSetUp: Boolean = false, last: JSONObject? = null, test: JSONObject? = null): JSONObject =
        JSONObject()
            .put("id", id)
            .put("state", state)
            .put("internet_set_up", internetSetUp)
            .apply {
                if (last != null) put("last", last)
                if (test != null) put("test", test)
            }

    @Test fun testMessagesStatesSendNowAndRotation() {
        val now = System.currentTimeMillis()
        checkOn = true
        fakePeople = JSONArray()
            .put(person("contact_bea", "taking_part", last = JSONObject().put("at_ms", now - 60_000L).put("over", "bluetooth").put("took_ms", 1100L).put("result", "delivered")))
            .put(person("contact_dev", "waiting_answer"))
            .put(person("contact_mira", "waiting_delivery"))
            .put(person("contact_eli", "waiting_retry"))
            .put(person("contact_sam", "no_way", internetSetUp = false))
            .put(person("contact_leo", "no_way", internetSetUp = true))
            .put(person("contact_chen", "off"))

        var pressedAt = 0L
        fakeTestNowReply = {
            val pressed = System.currentTimeMillis()
            pressedAt = pressed
            fakePeople = JSONArray()
                .put(person("contact_bea", "taking_part", test = JSONObject().put("started_ms", pressed).put("stage", "arrived").put("left_ms", pressed + 100L).put("over", "bluetooth").put("took_ms", 1100L)))
                .put(person("contact_dev", "taking_part", test = JSONObject().put("started_ms", pressed).put("stage", "left").put("left_ms", pressed - 2000L).put("over", "lan")))
                .put(person("contact_mira", "taking_part", test = JSONObject().put("started_ms", pressed).put("stage", "at_relay").put("left_ms", pressed - 2000L).put("over", "internet")))
                .put(person("contact_eli", "taking_part", test = JSONObject().put("started_ms", pressed).put("stage", "not_sent")))
                .put(person("contact_sam", "waiting_answer"))
            JSONObject().put("ok", true).put(
                "result",
                JSONObject()
                    .put("sent", JSONArray().put("contact_bea").put("contact_dev").put("contact_mira").put("contact_eli"))
                    .put("later", JSONArray())
                    .put("still_waiting", JSONArray())
                    .put("not_sent", JSONArray())
                    .put("next_press_ms", pressed + 1500L),
            )
        }

        context.startActivity(
            Intent(context, DeliveryCheckSentActivity::class.java)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK),
        )

        // All sections and every person state wording (no "Not sent" badge before any run).
        assertNotNull(device.wait(Until.findObject(res("delivery_check_test_heading")), 10_000))
        assertNotNull(findAnywhere(By.text("Test messages"), "Test messages heading"))
        assertNotNull(findAnywhere(By.text("Taking part"), "Taking part title"))
        assertTrue(findAnywhere(By.textContains("Last test today at"), "last test wording").text.contains("Bluetooth"))
        assertNotNull(findAnywhere(By.text("Not started yet"), "Not started title"))
        assertNotNull(findAnywhere(By.textEndsWith("may have an older version, or turned test messages off."), "waiting answer text"))
        assertNotNull(findAnywhere(By.text("Getting ready"), "Getting ready title"))
        assertNotNull(findAnywhere(By.text("Starts by itself when Mira’s phone is reached."), "waiting delivery text"))
        assertNotNull(findAnywhere(By.text("Eli’s phone was not reached yet. Pathweft tries again by itself."), "waiting retry text"))
        assertNotNull(findAnywhere(By.text("No way there now"), "No way title"))
        assertNotNull(findAnywhere(By.text("Not nearby, and no internet chat with Sam."), "no way text"))
        assertNotNull(findAnywhere(By.text("Not nearby, and internet chat is not working right now."), "no way internet text"))
        assertNotNull(findAnywhere(By.text("Turned off there"), "Turned off title"))
        assertNotNull(findAnywhere(By.text("Chen turned test messages off."), "off text"))
        assertFalse("Not sent badge must not appear before any run", device.hasObject(By.text("Not sent")))
        assertNotNull(findAnywhere(By.text("Results"), "Results heading"))
        assertNotNull(findAnywhere(By.textContains("In the last report: sent"), "what the results cover"))
        assertNotNull(findAnywhere(By.text("Send the results now"), "Send the results now button"))

        // Tap "Send a test message now" -> button shows "Testing…", summary appears, no feedback line, "Not sent" appears.
        val testNowBtn = findAnywhere(res("delivery_check_test_now"), "Send a test message now button")
        assertTrue(testNowBtn.isEnabled)
        testNowBtn.click()
        assertTrue(device.wait(Until.hasObject(res("delivery_check_test_now").text("Testing…")), 5000))
        val summaryObj = findAnywhere(res("delivery_check_test_summary"), "summary line")
        assertTrue(summaryObj.text, summaryObj.text.contains("Arrived 1"))
        assertTrue(summaryObj.text, summaryObj.text.contains("On the way 2"))
        assertTrue(summaryObj.text, summaryObj.text.contains("Waiting 1"))
        assertFalse("no feedback line on normal send", device.hasObject(res("delivery_check_test_feedback")))
        assertNotNull("Not sent badge appears once a run exists", findAnywhere(By.text("Not sent"), "Not sent badge"))

        // Rows carry TalkBack content descriptions.
        val peopleList = findAnywhere(res("delivery_check_people_list"), "people list")
        val describedRows = peopleList.children.filter { !it.contentDescription.isNullOrBlank() }
        assertTrue("rows should have TalkBack descriptions", describedRows.isNotEmpty())
        assertTrue(describedRows.any { it.contentDescription.contains("Bea") && it.contentDescription.contains("Arrived") })

        // Rotate and verify state remains intact.
        device.setOrientationLeft()
        assertNotNull(device.wait(Until.findObject(By.text("Test messages")), 5000))
        assertTrue(findAnywhere(res("delivery_check_test_summary"), "summary after rotation").text.contains("Arrived 1"))
        device.setOrientationNatural()
        assertNotNull(device.wait(Until.findObject(By.text("Test messages")), 5000))

        // Advance fake bridge so everyone taking part has arrived -> poll re-enables button.
        fakePeople = JSONArray()
            .put(person("contact_bea", "taking_part", test = JSONObject().put("started_ms", pressedAt).put("stage", "arrived").put("left_ms", pressedAt + 200L).put("over", "bluetooth").put("took_ms", 1100L)))
            .put(person("contact_dev", "taking_part", test = JSONObject().put("started_ms", pressedAt).put("stage", "arrived").put("left_ms", pressedAt + 200L).put("over", "lan").put("took_ms", 2400L)))
            .put(person("contact_mira", "taking_part", test = JSONObject().put("started_ms", pressedAt).put("stage", "arrived").put("left_ms", pressedAt + 200L).put("over", "internet").put("took_ms", 6000L)))
            .put(person("contact_eli", "taking_part", test = JSONObject().put("started_ms", pressedAt).put("stage", "arrived").put("left_ms", pressedAt + 200L).put("over", "bluetooth").put("took_ms", 1500L)))
            .put(person("contact_sam", "waiting_answer"))
        assertTrue(device.wait(Until.hasObject(res("delivery_check_test_summary").textContains("Arrived 4")), 6000))
        assertTrue(device.wait(Until.hasObject(res("delivery_check_test_now").text("Send a test message now").enabled(true)), 6000))

        // Error reply from check_test_now shows a plain sentence, never the raw code.
        // The old page is closed first, or its button could be the one pressed.
        device.pressBack()
        assertTrue(device.wait(Until.gone(res("delivery_check_test_heading")), 5000))
        fakePeople = JSONArray()
            .put(person("contact_bea", "taking_part"))
        fakeTestNowReply = { JSONObject().put("ok", false).put("error", "internal_xyz_99") }
        context.startActivity(
            Intent(context, DeliveryCheckSentActivity::class.java)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK),
        )
        val retryBtn = findAnywhere(res("delivery_check_test_now").enabled(true), "test now button for error")
        retryBtn.click()
        val feedback = device.wait(Until.findObject(res("delivery_check_test_feedback")), 5000)
        assertNotNull("error feedback text", feedback)
        assertTrue(feedback.text, feedback.text.contains("Could not send a test message. Try again."))
        assertFalse("raw error must never be shown", device.hasObject(By.textContains("internal_xyz_99")))
    }

    @Test fun busyPollKeepsScreenIntact() {
        val now = System.currentTimeMillis()
        checkOn = true
        fakePeople = JSONArray()
            .put(
                person(
                    "contact_bea",
                    "taking_part",
                    test = JSONObject()
                        .put("started_ms", now)
                        .put("stage", "left")
                        .put("left_ms", now - 1_000L)
                        .put("over", "lan"),
                ),
            )
        context.startActivity(
            Intent(context, DeliveryCheckSentActivity::class.java)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK),
        )
        assertTrue(device.wait(Until.hasObject(res("delivery_check_test_now").text("Testing…")), 5000))
        assertTrue(findAnywhere(res("delivery_check_test_summary"), "initial summary").text.contains("On the way 1"))

        val before = statusCalls.get()
        failStatusBusy = true
        // Let several 1 s busy polls happen.
        SystemClock.sleep(3_600)
        assertTrue("busy polls should have retried", statusCalls.get() >= before + 2)
        assertFalse(
            "busy poll must never show unavailable text",
            device.hasObject(By.text("Help test delivery is off or unavailable right now.")),
        )
        assertTrue(device.hasObject(res("delivery_check_test_now").text("Testing…")))
        assertTrue(findAnywhere(res("delivery_check_test_summary"), "summary kept").text.contains("On the way 1"))
    }

    @Test fun notOnStaysVisibleAndThePageGoesOnOnceTheNodeIsBack() {
        checkOn = true
        fakePeople = JSONArray().put(person("contact_bea", "taking_part"))
        context.startActivity(
            Intent(context, DeliveryCheckSentActivity::class.java)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK),
        )
        val testBtn = findAnywhere(res("delivery_check_test_now").enabled(true), "test now button")
        bridgeRunning = false
        testBtn.click()
        assertNotNull(device.wait(Until.findObject(By.text("Turn Pathweft on first.")), 5000))
        SystemClock.sleep(6_000)
        assertNotNull("NOT_ON feedback must stay readable", device.findObject(By.text("Turn Pathweft on first.")))

        // Without opening the page again, it polls on as soon as the node is back.
        val callsWhileOff = statusCalls.get()
        bridgeRunning = true
        assertTrue(device.wait(Until.gone(By.text("Turn Pathweft on first.")), 15_000))
        assertTrue("polling goes on", statusCalls.get() > callsWhileOff)

        // Also check "Send the results now" when the node stops.
        val sendBtn = findAnywhere(res("delivery_check_send_now").enabled(true), "send results button")
        bridgeRunning = false
        sendBtn.click()
        assertTrue(findAnywhere(res("delivery_check_send_status").text("Turn Pathweft on first."), "send NOT_ON").text.contains("Turn Pathweft on first."))
        SystemClock.sleep(6_000)
        assertTrue(findAnywhere(res("delivery_check_send_status"), "send NOT_ON stays visible").text.contains("Turn Pathweft on first."))
        val callsBeforeBack = statusCalls.get()
        bridgeRunning = true
        assertTrue(device.wait(Until.gone(By.text("Turn Pathweft on first.")), 15_000))
        assertTrue("polling goes on after send", statusCalls.get() > callsBeforeBack)
    }

    @Test fun stateChangeWithTestKeepsProgressRow() {
        val now = System.currentTimeMillis()
        checkOn = true
        fakePeople = JSONArray().put(
            person(
                "contact_bea",
                "taking_part",
                test = JSONObject()
                    .put("started_ms", now)
                    .put("stage", "left")
                    .put("left_ms", now - 1_000L)
                    .put("over", "bluetooth"),
            ),
        )
        context.startActivity(
            Intent(context, DeliveryCheckSentActivity::class.java)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK),
        )
        assertTrue(device.wait(Until.hasObject(res("delivery_check_test_summary").textContains("On the way 1")), 5000))

        // Bea turns the check off while her test is still in progress: progress row must stay.
        fakePeople = JSONArray().put(
            person(
                "contact_bea",
                "off",
                test = JSONObject()
                    .put("started_ms", now)
                    .put("stage", "left")
                    .put("left_ms", now - 1_000L)
                    .put("over", "bluetooth"),
            ),
        )
        SystemClock.sleep(2_500)
        assertFalse("off contact with active test must not read Turned off there", device.hasObject(By.text("Turned off there")))
        assertTrue(findAnywhere(res("delivery_check_test_summary"), "summary still counts Bea").text.contains("On the way 1"))
    }

    @Test fun recreatePreservesRunAndCooldown() {
        checkOn = true
        val pressedAt = java.util.concurrent.atomic.AtomicLong(0L)
        fakePeople = JSONArray().put(person("contact_bea", "taking_part"))
        fakeTestNowReply = {
            val pressed = System.currentTimeMillis()
            pressedAt.set(pressed)
            // Return no test rows yet so only saved activeRunStartedMs keeps Testing… after recreate.
            JSONObject().put("ok", true).put(
                "result",
                JSONObject()
                    .put("sent", JSONArray().put("contact_bea"))
                    .put("later", JSONArray())
                    .put("still_waiting", JSONArray())
                    .put("not_sent", JSONArray())
                    .put("next_press_ms", pressed + 20_000L),
            )
        }
        context.startActivity(
            Intent(context, DeliveryCheckSentActivity::class.java)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK),
        )
        findAnywhere(res("delivery_check_test_now").enabled(true), "test now button").click()
        assertTrue(device.wait(Until.hasObject(res("delivery_check_test_now").text("Testing…")), 5000))

        // Force a real Activity destroy/recreate cycle (exercises onSaveInstanceState -> onCreate).
        recreatePage()
        assertTrue(device.wait(Until.hasObject(res("delivery_check_test_now").text("Testing…").enabled(false)), 5000))
        // Now settle Bea as arrived: saved next_press_ms cooldown keeps the button disabled.
        val started = pressedAt.get()
        fakePeople = JSONArray().put(
            person(
                "contact_bea",
                "taking_part",
                test = JSONObject()
                    .put("started_ms", started)
                    .put("stage", "arrived")
                    .put("left_ms", started + 100L)
                    .put("over", "bluetooth")
                    .put("took_ms", 800L),
            ),
        )
        assertTrue(device.wait(Until.hasObject(res("delivery_check_test_summary").textContains("Arrived 1")), 6000))
        assertTrue(device.wait(Until.hasObject(res("delivery_check_test_now").text("Send a test message now").enabled(false)), 6000))
    }

    private fun recreatePage() {
        val page = AtomicReference<android.app.Activity?>()
        instrumentation.runOnMainSync {
            val resumed = ActivityLifecycleMonitorRegistry.getInstance().getActivitiesInStage(Stage.RESUMED)
            page.set(resumed.firstOrNull { it is DeliveryCheckSentActivity })
            page.get()?.recreate()
        }
        assertNotNull("DeliveryCheckSentActivity was not resumed", page.get())
    }

    @Test fun nodeAwayForAPollKeepsTheRun() {
        checkOn = true
        fakePeople = JSONArray().put(person("contact_bea", "taking_part"))
        fakeTestNowReply = {
            JSONObject().put("ok", true).put(
                "result",
                JSONObject().put("sent", JSONArray().put("contact_bea")).put("next_press_ms", System.currentTimeMillis() + 20_000L),
            )
        }
        context.startActivity(
            Intent(context, DeliveryCheckSentActivity::class.java)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK),
        )
        findAnywhere(res("delivery_check_test_now").enabled(true), "test now button").click()
        assertTrue(device.wait(Until.hasObject(res("delivery_check_test_now").text("Testing…")), 5000))
        bridgeRunning = false
        val away = By.text("Help test delivery is off or unavailable right now.")
        assertTrue(device.wait(Until.hasObject(away), 5000))
        bridgeRunning = true
        assertTrue("the page comes back by itself, with its run", device.wait(Until.hasObject(res("delivery_check_test_now").text("Testing…")), 10_000))
        assertFalse(device.hasObject(away))
    }

    @Test fun firstBusyAnswerLeavesThePageEmptyUntilTheRetry() {
        checkOn = true
        fakePeople = JSONArray().put(person("contact_bea", "taking_part"))
        failStatusBusy = true
        context.startActivity(
            Intent(context, DeliveryCheckSentActivity::class.java)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK),
        )
        val deadline = System.currentTimeMillis() + 5_000L
        while (statusCalls.get() == 0 && System.currentTimeMillis() < deadline) SystemClock.sleep(10)
        failStatusBusy = false
        assertFalse(device.wait(Until.hasObject(By.text("Help test delivery is off or unavailable right now.")), 500) == true)
        assertTrue(device.wait(Until.hasObject(res("delivery_check_test_now")), 5000))
    }

    @Test fun theLineAboutAWaitingTestGoesWhenItEnds() {
        checkOn = true
        val started = System.currentTimeMillis() - 3_600_000L
        fun daily(stage: String) = JSONArray().put(
            person("contact_bea", "taking_part", test = JSONObject().put("started_ms", started).put("stage", stage).put("over", "internet").put("left_ms", started)),
        )
        fakePeople = JSONArray().put(person("contact_bea", "taking_part"))
        fakeTestNowReply = {
            fakePeople = daily("at_relay")
            JSONObject().put("ok", true).put("result", JSONObject().put("still_waiting", JSONArray().put("contact_bea")))
        }
        context.startActivity(
            Intent(context, DeliveryCheckSentActivity::class.java)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK),
        )
        findAnywhere(res("delivery_check_test_now").enabled(true), "test now button").click()
        val line = res("delivery_check_test_feedback").text("The last test message is still on its way.")
        assertTrue(device.wait(Until.hasObject(line), 5000))
        assertTrue(device.wait(Until.hasObject(res("delivery_check_test_summary").textContains("On the way 1")), 5000))
        assertTrue("it stays while the test is on its way", device.hasObject(line))
        fakePeople = daily("arrived")
        assertTrue(device.wait(Until.gone(line), 7000))
        assertTrue(device.hasObject(res("delivery_check_test_summary").textContains("Arrived 1")))
    }

    @Test fun fortyPeopleLongAndEqualNames() {
        checkOn = true
        val people = JSONArray()
        val names = HashMap<String, String>()
        for (i in 0 until 40) {
            val id = "contact_%02d".format(i)
            val state = if (i % 3 == 0) "taking_part" else "waiting_answer"
            people.put(person(id, state))
            names[id] = when (i) {
                0 -> "Very Long Contact Name For Wrapping And Truncation Check"
                1, 2 -> "Sam"
                else -> "Tester $i"
            }
        }
        fakePeople = people
        DeliveryCheck.contactNamesForTest = names
        context.startActivity(
            Intent(context, DeliveryCheckSentActivity::class.java)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK),
        )
        assertNotNull(device.wait(Until.findObject(res("delivery_check_people_list")), 10_000))
        assertNotNull(findAnywhere(By.text("Sam"), "duplicate name Sam"))
        assertNotNull(findAnywhere(By.text("Results"), "Results heading below 40 people"))
    }

    @Test fun realCoreOpensWithNobodyTakingPart() {
        DeliveryCheck.bridgeForTest = null
        DeliveryCheck.contactNamesForTest = null
        // Use a valid dummy key if the debug APK was built without CHECK_APP_KEY.
        DeliveryCheckKey.appKeyForTest = "0123456789abcdef0123456789abcdef"
        // The real node and upload worker run here: nothing may leave the phone.
        device.executeShellCommand("cmd connectivity airplane-mode enable")
        context.startForegroundService(Intent(context, PathweftService::class.java))
        try {
            val deadline = System.currentTimeMillis() + 20_000L
            while (!(NodeController.running && PathweftService.active) && System.currentTimeMillis() < deadline) {
                SystemClock.sleep(150)
            }
            assertTrue("real node did not start", NodeController.running)

            fun checkAskSync(command: String, payload: JSONObject): JSONObject {
                val latch = CountDownLatch(1)
                val out = AtomicReference<JSONObject>()
                NodeController.checkAsk(command, payload) { reply ->
                    out.set(reply)
                    latch.countDown()
                }
                assertTrue("$command timed out", latch.await(15, TimeUnit.SECONDS))
                return out.get()
            }

            val onReply = checkAskSync(
                "check_set",
                JSONObject()
                    .put("on", true)
                    .put("utc_offset", 0)
                    .put("phone_model", "emulator")
                    .put("android_version", "test")
                    .put("app_version", "0.3.18")
                    .put("delete_results", false),
            )
            assertTrue("real check_set(on=true) failed: $onReply", onReply.optBoolean("ok", false))
            assertTrue(
                "real check_set(on=true) did not turn on: $onReply",
                onReply.optJSONObject("result")?.optBoolean("on", false) == true,
            )

            context.startActivity(
                Intent(context, DeliveryCheckSentActivity::class.java)
                    .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK),
            )
            assertNotNull(device.wait(Until.findObject(By.text("Test messages")), 10_000))
            assertNotNull(
                findAnywhere(
                    By.text("Nobody is taking part yet. It starts by itself when a contact’s phone is reached."),
                    "nobody taking part notice from real core",
                ),
            )
            val testNow = findAnywhere(res("delivery_check_test_now"), "test now button with real core")
            assertFalse("button must be off with nobody taking part", testNow.isEnabled)
            assertNotNull(findAnywhere(By.text("Results"), "Results heading with real core"))

            checkAskSync(
                "check_set",
                JSONObject().put("on", false).put("delete_results", false),
            )
        } finally {
            PathweftService.stopForGood(context)
            device.executeShellCommand("cmd connectivity airplane-mode disable")
            val stopDeadline = System.currentTimeMillis() + 10_000L
            while ((NodeController.running || PathweftService.active) && System.currentTimeMillis() < stopDeadline) {
                SystemClock.sleep(150)
            }
        }
    }

    // testing telemetry (D-118)
    @Test fun requiredModeShowsSettingsLinkFiveMarkButtonsAndDeleteClose() {
        TestingTelemetry.requiredForTest = true
        TestingTelemetry.resetForTest()
        checkOn = true
        try {
            context.startActivity(
                Intent(context, SettingsPlaceActivity::class.java)
                    .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK),
            )
            val row = findAnywhere(By.text("Testing data (required)"), "required testing data row")
            row.click()
            assertNotNull(findAnywhere(res("delivery_check_telemetry_heading"), "telemetry heading"))
            for (id in listOf(
                "delivery_check_mark_message_stuck",
                "delivery_check_mark_bluetooth_dropped",
                "delivery_check_mark_wifi_internet_issue",
                "delivery_check_mark_app_froze_slow",
                "delivery_check_mark_battery_killed",
            )) {
                assertNotNull(findAnywhere(res(id), "mark button $id"))
            }
            findAnywhere(res("delivery_check_mark_message_stuck"), "mark message stuck").click()
            assertNotNull(findAnywhere(res("delivery_check_mark_feedback"), "mark feedback"))
            val deleteBtn = findAnywhere(res("delivery_check_delete_close"), "delete and close button")
            deleteBtn.click()
            assertNotNull(device.wait(Until.findObject(By.text("Delete sent results and close?")), 5000))
            device.findObject(By.res("android", "button2"))?.click()
        } finally {
            TestingTelemetry.requiredForTest = null
            TestingTelemetry.resetForTest()
        }
    }
}
