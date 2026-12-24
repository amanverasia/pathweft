package org.estudely.pathweft

import android.content.Intent
import android.os.ParcelFileDescriptor
import android.os.SystemClock
import androidx.test.platform.app.InstrumentationRegistry
import androidx.test.uiautomator.By
import androidx.test.uiautomator.UiDevice
import androidx.test.uiautomator.Until
import org.json.JSONArray
import org.json.JSONObject
import org.junit.After
import org.junit.Assume.assumeTrue
import org.junit.Before
import org.junit.Test
import java.io.File
import java.time.ZonedDateTime

/**
 * Screenshots of the "Help test delivery" Test messages screen (D-101) to compare with
 * `docs/images/connections-tests.png`: running, all arrived, nobody taking part, 200% text,
 * light theme, and 320 dp width. Uses only the debug-only hooks on [DeliveryCheckSentActivity].
 * Runs only with `-e pictures true`; PNGs go to `Android/data/<package>/files/pictures/`.
 */
class DeliveryCheckPicturesTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val context = instrumentation.targetContext
    private val device = UiDevice.getInstance(instrumentation)
    private val packageName = context.packageName
    private val folder = File(context.getExternalFilesDir(null), "pictures")
    private var asked = false

    @Before fun onlyWhenAsked() {
        assumeTrue(InstrumentationRegistry.getArguments().getString("pictures") == "true")
        asked = true
        folder.mkdirs()
        Terms.agree(context)
        Guide.markSeen(context)
    }

    @After fun putBack() {
        if (!asked) return
        DeliveryCheck.bridgeForTest = null
        DeliveryCheck.contactNamesForTest = null
        DeliveryCheckKey.appKeyForTest = null
        DeliveryCheckSentActivity.debugNowMs = null
        device.setOrientationNatural()
        device.unfreezeRotation()
        shell("settings put system font_scale 1.0")
        shell("wm size reset")
        shell("wm density reset")
        shell("cmd uimode night no")
    }

    private fun shell(command: String) {
        ParcelFileDescriptor.AutoCloseInputStream(instrumentation.uiAutomation.executeShellCommand(command)).use {
            it.readBytes()
        }
    }

    private fun shot(name: String) {
        device.waitForIdle()
        SystemClock.sleep(700)
        check(device.takeScreenshot(File(folder, "$name.png"))) { "no picture $name" }
    }

    private fun today(hour: Int, minute: Int, second: Int = 0): Long =
        ZonedDateTime.now().withHour(hour).withMinute(minute).withSecond(second).withNano(0).toInstant().toEpochMilli()

    private fun person(
        id: String,
        state: String,
        internetSetUp: Boolean = false,
        last: JSONObject? = null,
        test: JSONObject? = null,
    ): JSONObject = JSONObject()
        .put("id", id)
        .put("state", state)
        .put("internet_set_up", internetSetUp)
        .apply {
            if (last != null) put("last", last)
            if (test != null) put("test", test)
        }

    private fun statusJson(people: JSONArray): String {
        val result = JSONObject()
            .put("available", true)
            .put("on", true)
            .put("tester", "7F3K92QD")
            .put("tester_display", "7F3K-92QD")
            .put("taking_part", JSONArray())
            .put("not_taking_part", JSONArray())
            .put("last_report", JSONObject.NULL)
            .put("delete_pending", false)
            .put("people", people)
        return JSONObject().put("ok", true).put("result", result).toString()
    }

    private fun open(json: String, nowMs: Long) {
        val parsed = JSONObject(json)
        DeliveryCheckKey.appKeyForTest = "0123456789abcdef0123456789abcdef"
        DeliveryCheck.bridgeForTest = object : DeliveryCheckBridge {
            override fun isRunning(): Boolean = true
            override fun checkStatus(): JSONObject = parsed
            override fun checkSet(payload: JSONObject): JSONObject = parsed
            override fun checkNextUpload(): JSONObject =
                JSONObject().put("ok", true).put("result", JSONObject().put("action", "none"))
            override fun checkUploaded(id: String?, deletion: Boolean, ok: Boolean): JSONObject = parsed
            override fun internetStatus(): JSONObject = JSONObject().put("ok", true).put(
                "result",
                JSONObject().put("network", JSONObject().put("known", true).put("eligible", true).put("reason", "ok")),
            )
        }
        DeliveryCheck.contactNamesForTest = mapOf(
            "id_bea" to "Bea",
            "id_dev" to "Dev",
            "id_mira" to "Mira",
            "id_eli" to "Eli",
            "id_sam" to "Sam",
            "id_leo" to "Leo",
            "id_chen" to "Chen",
        )
        DeliveryCheckSentActivity.debugNowMs = nowMs
        context.startActivity(
            Intent(context, DeliveryCheckSentActivity::class.java)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK),
        )
        check(device.wait(Until.hasObject(By.res(packageName, "delivery_check_people_list")), 10_000)) {
            "the delivery check page did not open"
        }
    }

    private fun runningJson(startedMs: Long, nowMs: Long): String {
        val twoSecondsAgo = nowMs - 2_000L
        return statusJson(
            JSONArray()
                .put(
                    person(
                        "id_bea",
                        "taking_part",
                        test = JSONObject()
                            .put("started_ms", startedMs)
                            .put("stage", "arrived")
                            .put("left_ms", startedMs + 100L)
                            .put("over", "bluetooth")
                            .put("took_ms", 1100L),
                    ),
                )
                .put(
                    person(
                        "id_dev",
                        "taking_part",
                        test = JSONObject()
                            .put("started_ms", startedMs)
                            .put("stage", "left")
                            .put("left_ms", twoSecondsAgo)
                            .put("over", "lan"),
                    ),
                )
                .put(
                    person(
                        "id_mira",
                        "taking_part",
                        test = JSONObject()
                            .put("started_ms", startedMs)
                            .put("stage", "at_relay")
                            .put("left_ms", twoSecondsAgo)
                            .put("over", "internet"),
                    ),
                )
                .put(
                    person(
                        "id_eli",
                        "taking_part",
                        test = JSONObject()
                            .put("started_ms", startedMs)
                            .put("stage", "not_sent"),
                    ),
                )
                .put(person("id_sam", "waiting_answer")),
        )
    }

    private fun allArrivedJson(startedMs: Long): String = statusJson(
        JSONArray()
            .put(
                person(
                    "id_bea",
                    "taking_part",
                    test = JSONObject()
                        .put("started_ms", startedMs)
                        .put("stage", "arrived")
                        .put("left_ms", startedMs + 100L)
                        .put("over", "bluetooth")
                        .put("took_ms", 1100L),
                ),
            )
            .put(
                person(
                    "id_dev",
                    "taking_part",
                    test = JSONObject()
                        .put("started_ms", startedMs)
                        .put("stage", "arrived")
                        .put("left_ms", startedMs + 200L)
                        .put("over", "lan")
                        .put("took_ms", 2400L),
                ),
            )
            .put(
                person(
                    "id_mira",
                    "taking_part",
                    test = JSONObject()
                        .put("started_ms", startedMs)
                        .put("stage", "arrived")
                        .put("left_ms", startedMs + 300L)
                        .put("over", "internet")
                        .put("took_ms", 6000L),
                ),
            )
            .put(
                person(
                    "id_eli",
                    "taking_part",
                    test = JSONObject()
                        .put("started_ms", startedMs)
                        .put("stage", "arrived")
                        .put("left_ms", startedMs + 400L)
                        .put("over", "bluetooth")
                        .put("took_ms", 1500L),
                ),
            )
            .put(person("id_sam", "waiting_answer")),
    )

    private fun takingPartLastJson(nowMs: Long): String = statusJson(
        JSONArray()
            .put(
                person(
                    "id_bea",
                    "taking_part",
                    last = JSONObject()
                        .put("at_ms", nowMs - 2 * 60 * 60_000L)
                        .put("over", "bluetooth")
                        .put("took_ms", 1100L)
                        .put("result", "delivered"),
                ),
            )
            .put(
                person(
                    "id_mira",
                    "taking_part",
                    last = JSONObject()
                        .put("at_ms", nowMs - 26 * 60 * 60_000L)
                        .put("over", "internet")
                        .put("took_ms", 8400L)
                        .put("result", "delivered"),
                ),
            )
            .put(person("id_dev", "waiting_answer"))
            .put(person("id_sam", "no_way", internetSetUp = true)),
    )

    private fun notArrivedJson(startedMs: Long): String = statusJson(
        JSONArray()
            .put(
                person(
                    "id_bea",
                    "taking_part",
                    test = JSONObject().put("started_ms", startedMs).put("stage", "not_arrived")
                        .put("left_ms", startedMs + 100L).put("over", "internet").put("error", "receipt_timeout"),
                ),
            )
            .put(
                person(
                    "id_eli",
                    "taking_part",
                    test = JSONObject().put("started_ms", startedMs).put("stage", "not_arrived").put("error", "no_route"),
                ),
            )
            .put(person("id_sam", "taking_part", last = JSONObject().put("at_ms", startedMs).put("result", "expired"))),
    )

    /** Bea's test arrived, Chen turned it off after his, and Dev's and Eli's have no place yet or never got one. */
    private fun mixedJson(startedMs: Long): String {
        fun arrived() = JSONObject().put("started_ms", startedMs).put("stage", "arrived")
            .put("left_ms", startedMs + 100L).put("over", "bluetooth").put("took_ms", 1_100L)
        return statusJson(
            JSONArray()
                .put(person("id_bea", "taking_part", test = arrived()))
                .put(person("id_chen", "off", test = arrived()))
                .put(person("id_dev", "taking_part", test = JSONObject().put("started_ms", startedMs).put("stage", "not_sent").put("error", "probe_places_full")))
                .put(person("id_eli", "taking_part", test = JSONObject().put("started_ms", startedMs).put("stage", "not_arrived").put("error", "probe_places_full"))),
        )
    }

    private fun nobodyTakingPartJson(): String = statusJson(
        JSONArray()
            .put(person("id_dev", "waiting_answer"))
            .put(person("id_mira", "waiting_delivery"))
            .put(person("id_eli", "waiting_retry"))
            .put(person("id_sam", "no_way", internetSetUp = false))
            .put(person("id_leo", "no_way", internetSetUp = true))
            .put(person("id_chen", "off")),
    )

    @Test fun pictures() {
        val startedMs = today(18, 20)
        // 18:20:12 keeps the active run under 60 s so the button reads "Testing…".
        val runningNowMs = today(18, 20, 12)
        // 18:21:00 is 60 s after 18:20:00 so the button reads "Send a test message now".
        val finishedNowMs = today(18, 21)
        val widthPixels = context.resources.displayMetrics.widthPixels

        shell("cmd uimode night yes")
        SystemClock.sleep(1000)

        open(runningJson(startedMs, runningNowMs), runningNowMs)
        shot("test-running")

        open(allArrivedJson(startedMs), finishedNowMs)
        shot("all-arrived")

        open(nobodyTakingPartJson(), finishedNowMs)
        shot("nobody-taking-part")

        open(takingPartLastJson(finishedNowMs), finishedNowMs)
        shot("taking-part-last")

        open(notArrivedJson(startedMs), startedMs + 25 * 60 * 60_000L)
        shot("not-arrived")

        open(mixedJson(startedMs), finishedNowMs)
        shot("turned-off-and-no-place")

        device.setOrientationLeft()
        SystemClock.sleep(800)
        open(runningJson(startedMs, runningNowMs), runningNowMs)
        shot("landscape")
        device.setOrientationNatural()
        SystemClock.sleep(800)

        shell("settings put system font_scale 2.0")
        SystemClock.sleep(1200)
        open(allArrivedJson(startedMs), finishedNowMs)
        shot("font-200")
        shell("settings put system font_scale 1.0")
        SystemClock.sleep(1000)

        shell("cmd uimode night no")
        SystemClock.sleep(1200)
        open(runningJson(startedMs, runningNowMs), runningNowMs)
        shot("light")

        shell("cmd uimode night yes")
        shell("wm density ${widthPixels * 160 / 320}")
        SystemClock.sleep(1500)
        open(runningJson(startedMs, runningNowMs), runningNowMs)
        shot("320dp")
    }
}
