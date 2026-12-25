package org.estudely.pathweft

import android.app.Application
import android.os.ParcelFileDescriptor
import android.telephony.TelephonyManager
import androidx.test.platform.app.InstrumentationRegistry
import androidx.test.uiautomator.UiDevice
import org.json.JSONObject
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.Executors

/**
 * iroh trial (D-97) step 3: T19. The real [InternetNetwork] watcher on a
 * virtual phone: Wi-Fi off gives cellular with a higher network number,
 * airplane mode gives a report without `direct`, and back again gives a
 * higher number still. Restores the radios afterwards.
 */
class DirectNetworkUiTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val context = instrumentation.targetContext
    private val app = context.applicationContext as Application
    private val device = UiDevice.getInstance(instrumentation)
    private val reports = CopyOnWriteArrayList<JSONObject>()
    private val worker = Executors.newSingleThreadExecutor()
    private lateinit var network: InternetNetwork

    private fun shell(command: String): String =
        ParcelFileDescriptor.AutoCloseInputStream(instrumentation.uiAutomation.executeShellCommand(command))
            .use { String(it.readBytes(), Charsets.UTF_8) }

    private fun airplane(on: Boolean) {
        // `cmd connectivity airplane-mode` where the image has it, else the
        // settings + broadcast pair.
        val toggled = runCatching {
            shell("cmd connectivity airplane-mode ${if (on) "enable" else "disable"}")
        }.isSuccess
        if (!toggled) {
            shell("settings put global airplane_mode_on ${if (on) 1 else 0}")
            shell("am broadcast -a android.intent.action.AIRPLANE_MODE")
        }
    }

    private fun awaitReport(what: String, timeoutMs: Long = 45_000, pred: (JSONObject) -> Boolean): JSONObject {
        val deadline = System.currentTimeMillis() + timeoutMs
        while (System.currentTimeMillis() < deadline) {
            reports.firstOrNull(pred)?.let { return it }
            Thread.sleep(250)
        }
        error("no report for $what; got ${reports.size} reports")
    }

    private fun directOf(report: JSONObject) = report.getJSONObject("direct")

    @Before fun startWatcher() {
        runCatching { shell("svc wifi enable") }
        Terms.agree(context)
        network = InternetNetwork(app, worker) { report -> reports.add(report) }
        network.setEnabled(true)
    }

    @After fun restore() {
        runCatching { network.setEnabled(false) }
        runCatching { airplane(false) }
        runCatching { shell("svc wifi enable") }
        runCatching { worker.shutdownNow() }
    }

    /** While the trial is off, a mobile report carries no operator at all. */
    @Test fun whileOffNoOperatorIsRead() {
        awaitReport("the first direct report") { it.has("direct") }
        shell("svc wifi disable")
        val cellular = awaitReport("the cellular report") { it.has("direct") && it.optBoolean("cellular") }
        assertFalse(directOf(cellular).has("operator"))
    }

    @Test fun factsFollowThePhone() {
        network.setTrial(true)
        // On Wi-Fi: a direct report with wifi set arrives.
        val first = awaitReport("the first direct report") {
            it.has("direct") && it.getJSONObject("direct").optBoolean("wifi")
        }
        val firstNumber = directOf(first).getLong("network")
        assertTrue(directOf(first).getBoolean("wifi"))

        // Wi-Fi off: cellular, a higher number, operator word `other`, and
        // the raw emulator operator name nowhere in the JSON.
        shell("svc wifi disable")
        val cellular = awaitReport("the cellular report") {
            it.has("direct") && it.optBoolean("cellular") &&
                it.getJSONObject("direct").getLong("network") > firstNumber
        }
        assertEquals("other", directOf(cellular).getString("operator"))
        val rawName = runCatching {
            app.getSystemService(TelephonyManager::class.java).networkOperatorName
        }.getOrNull()
        if (!rawName.isNullOrEmpty()) {
            assertFalse("the raw operator name leaked", cellular.toString().contains(rawName))
        }

        // Airplane mode: a report without `direct`.
        airplane(true)
        awaitReport("the airplane report") { !it.optBoolean("available") && !it.has("direct") }

        // Back again: Wi-Fi on, direct back, number higher still.
        airplane(false)
        shell("svc wifi enable")
        awaitReport("the restored report") {
            it.has("direct") &&
                it.getJSONObject("direct").getLong("network") > directOf(cellular).getLong("network")
        }
    }
}
