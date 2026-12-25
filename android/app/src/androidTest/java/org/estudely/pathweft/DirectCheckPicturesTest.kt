package org.estudely.pathweft

import android.app.Activity
import android.content.Intent
import android.graphics.Rect
import android.os.ParcelFileDescriptor
import android.os.SystemClock
import android.view.View
import androidx.test.platform.app.InstrumentationRegistry
import androidx.test.uiautomator.By
import androidx.test.uiautomator.UiDevice
import androidx.test.uiautomator.Until
import org.junit.After
import org.junit.Assume.assumeTrue
import org.junit.Before
import org.junit.Test
import java.io.File
import java.time.ZonedDateTime

/**
 * Screenshots of "Test direct connections" with made-up data. Runs only with `-e pictures true`;
 * PNGs go to `Android/data/<package>/files/pictures/`.
 */
class DirectCheckPicturesTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val context = instrumentation.targetContext
    private val device = UiDevice.getInstance(instrumentation)
    private val folder = File(context.getExternalFilesDir(null), "pictures")
    private val fixture = DirectFixture()
    private val now = ZonedDateTime.now().withHour(18).withMinute(21).toInstant().toEpochMilli()
    private var asked = false

    @Before fun onlyWhenAsked() {
        assumeTrue(InstrumentationRegistry.getArguments().getString("pictures") == "true")
        asked = true
        folder.mkdirs()
        fixture.install(context)
        DirectCheck.debugNowMs = now
        shell("cmd uimode night no")
    }

    @After fun putBack() {
        if (!asked) return
        fixture.remove()
        shell("settings put system font_scale 1.0")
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
        SystemClock.sleep(900)
        check(device.takeScreenshot(File(folder, "direct-$name.png"))) { "no picture $name" }
    }

    private fun open(screen: Class<out Activity>): Activity = instrumentation.startActivitySync(
        Intent(context, screen).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK),
    )

    /** Scrolls until the view is at the top of the screen, or as near as the page allows. */
    private fun bringUp(activity: Activity, id: Int) {
        SystemClock.sleep(1500)
        instrumentation.runOnMainSync {
            val view = activity.findViewById<View>(id) ?: return@runOnMainSync
            view.requestRectangleOnScreen(Rect(0, 0, view.width, activity.window.decorView.height * 3 / 4), true)
        }
    }

    private fun settings(name: String) {
        bringUp(open(SettingsPlaceActivity::class.java), R.id.settings_direct_check)
        shot(name)
    }

    private fun page(name: String, status: org.json.JSONObject) {
        fixture.direct = status
        bringUp(open(DeliveryCheckSentActivity::class.java), R.id.direct_check_section)
        shot(name)
    }

    private fun question(name: String) {
        fixture.direct = DirectFixture.status(on = false)
        val activity = open(SettingsPlaceActivity::class.java)
        bringUp(activity, R.id.settings_direct_check)
        device.wait(Until.findObject(By.res(context.packageName, "settings_direct_check")), 5000).click()
        check(device.wait(Until.hasObject(By.text("Test direct connections?")), 5000)) { "no question" }
        shot(name)
    }

    private fun all(prefix: String) {
        fixture.direct = DirectFixture.status(on = false)
        settings("$prefix-row-off")
        fixture.direct = DirectFixture.status(last = DirectFixture.last("direct", now))
        settings("$prefix-row-on")
        question("$prefix-question")
        page("$prefix-before", DirectFixture.status(summary = DirectFixture.summary(now)))
        for (stage in listOf("asking", "connecting", "trying", "direct_now")) {
            page("$prefix-step-$stage", DirectFixture.status(run = DirectFixture.run(stage, now), next = listOf("id_dev")))
        }
        for (result in listOf("direct", "relay", "slept", "no_answer")) {
            page(
                "$prefix-result-$result",
                DirectFixture.status(last = DirectFixture.last(result, now), summary = DirectFixture.summary(now)),
            )
        }
        page("$prefix-nobody", DirectFixture.status(takingPart = emptyList()))
    }

    @Test fun pictures() {
        all("light")

        shell("cmd uimode night yes")
        SystemClock.sleep(1200)
        all("dark")
        shell("cmd uimode night no")
        SystemClock.sleep(1000)

        shell("settings put system font_scale 2.0")
        SystemClock.sleep(1500)
        all("font200")
        shell("settings put system font_scale 1.0")
        SystemClock.sleep(1000)

        shell("wm density ${context.resources.displayMetrics.widthPixels * 160 / 320}")
        SystemClock.sleep(1800)
        all("320dp")
    }
}
