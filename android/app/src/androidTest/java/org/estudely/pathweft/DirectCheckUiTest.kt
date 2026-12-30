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
import org.json.JSONObject
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test

/** iroh trial (D-97), step 4: the switch, its question and the part on the tests page. */
class DirectCheckUiTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val context = instrumentation.targetContext
    private val device = UiDevice.getInstance(instrumentation)
    private val packageName = context.packageName
    private val fixture = DirectFixture()

    @Before fun setUp() = fixture.install(context)

    @After fun tearDown() = fixture.remove()

    private fun res(name: String): BySelector = By.res(packageName, name)

    private fun find(selector: BySelector, what: String): UiObject2 {
        device.wait(Until.findObject(selector), 3000)?.let { return it }
        val scrollable = UiScrollable(UiSelector().scrollable(true))
        if (device.hasObject(By.scrollable(true))) {
            scrollable.flingToBeginning(10)
            repeat(12) {
                device.findObject(selector)?.let { return it }
                scrollable.scrollForward()
            }
        }
        return device.wait(Until.findObject(selector), 3000) ?: error("Missing $what")
    }

    private fun openSettings() {
        context.startActivity(
            Intent(context, SettingsPlaceActivity::class.java)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK),
        )
        assertTrue(device.wait(Until.hasObject(res("settings_list")), 10_000))
    }

    private fun openTests() {
        context.startActivity(
            Intent(context, DeliveryCheckSentActivity::class.java)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK),
        )
        assertTrue(device.wait(Until.hasObject(By.text("Testing data (required)")), 10_000))
    }

    @Test fun theSwitchTurnsOnAndOffWithoutAQuestion() {
        openSettings()
        val row = find(res("settings_direct_check"), "Test direct connections switch")
        assertTrue(row.isCheckable)
        assertFalse(row.isChecked)
        assertNotNull(find(By.textContains("see your phone’s IP addresses."), "off text"))

        row.click()
        assertTrue(device.wait(Until.hasObject(res("settings_direct_check").checked(true)), 5000))
        assertNotNull(find(By.text("On. No test yet."), "on text"))

        find(res("settings_direct_check"), "switch").click()
        assertTrue(device.wait(Until.hasObject(res("settings_direct_check").checked(false)), 5000))
        assertEquals(listOf(true, false), fixture.sets.toList())
    }

    @Test fun rowSaysTheLastResultAndWhyItWaits() {
        val now = System.currentTimeMillis()
        fixture.direct = DirectFixture.status(last = DirectFixture.last("relay", now))
        openSettings()
        assertNotNull(find(By.textContains(": through a relay."), "last result"))
        for ((reason, text) in listOf(
            "internet_chat" to "On. Waiting: needs Internet.",
            "not_validated" to "On. Waiting for a connection you allow.",
            "vpn" to "On. Paused while a VPN is on.",
        )) {
            fixture.direct = DirectFixture.status(state = "waiting", reason = reason)
            openSettings()
            assertNotNull(find(By.text(text), text))
        }
    }

    @Test fun nothingIsThereWhileTheFirstSwitchIsOffOrTheTrialIsHidden() {
        fixture.deliveryOn = false
        openSettings()
        find(res("settings_delivery_check_sent"), "Testing data (required) row")
        assertFalse(device.hasObject(res("settings_direct_check")))

        fixture.deliveryOn = true
        fixture.direct = DirectFixture.status()
        DirectTrial.shownForTest = false
        openSettings()
        find(res("settings_delivery_check_sent"), "Testing data (required) row")
        assertFalse(device.hasObject(res("settings_direct_check")))
        openTests()
        assertFalse(device.hasObject(res("direct_check_section")))
        assertFalse(device.hasObject(By.text("Direct connections")))
    }

    @Test fun thePageShowsEachStepAndResult() {
        val now = System.currentTimeMillis()
        DirectCheck.debugNowMs = now
        fixture.direct = DirectFixture.status(summary = DirectFixture.summary(now))
        openTests()
        assertNotNull(find(By.text("Taking part: Bea, Dev (names as on this phone, never sent)."), "taking part"))
        assertNotNull(find(By.textStartsWith("6 tests today."), "day summary"))
        assertFalse(device.hasObject(res("direct_check_card")))
        find(res("direct_check_test_now").enabled(true), "Test now").click()
        assertEquals(1, fixture.testNowCalls)

        fun show(stage: String, expected: String) {
            fixture.direct = DirectFixture.status(run = DirectFixture.run(stage, now), next = listOf("id_dev"))
            assertNotNull("$stage: $expected", find(By.desc(expected), expected))
        }
        show("asking", "Starting with Bea’s phone, 7 s…")
        show("connecting", "Finding each other through the relay, 7 s…")
        show("trying", "Trying directly, up to 30 s, 7 s…")
        show("direct_now", "Trying directly, up to 30 s, 7 s…")
        assertNotNull(find(By.text("Then: Dev"), "queue"))
        assertNotNull(find(By.desc("This phone, Bea, Relay of number 0"), "picture for TalkBack"))
        assertFalse(find(res("direct_check_test_now"), "button while running").isEnabled)

        fun end(result: String, title: String, row: String) {
            fixture.direct = DirectFixture.status(last = DirectFixture.last(result, now))
            assertNotNull(title, find(By.text(title), title))
            assertNotNull(row, find(By.desc(row), row))
        }
        end("direct", "Bea: direct", "Direct, and still direct after 30 s, 2.1 s")
        assertNotNull(find(By.text("There and back: 48 ms direct, 210 ms through the relay."), "times"))
        end("relay", "Bea: through a relay", "Result, Through a relay")
        end("slept", "Bea: did not work", "A phone went to sleep.")
        end("network_changed", "Bea: did not work", "The network changed.")
        end("relay_down", "Bea: did not work", "The relay did not answer.")
        end("no_answer", "Bea: did not work", "Not started. Bea isn’t reachable right now, has an older version, or turned direct tests off.")
    }

    @Test fun nobodyTakingPartAndTheLimit() {
        fixture.direct = DirectFixture.status(takingPart = emptyList())
        openTests()
        assertNotNull(find(By.text("Getting ready. It starts by itself with contacts whose phone has this on."), "nobody"))
        assertFalse(find(res("direct_check_test_now"), "button").isEnabled)

        fixture.direct = DirectFixture.status()
        fixture.testNowOutcome = "limit"
        find(res("direct_check_test_now").enabled(true), "Test now").click()
        fixture.direct = DirectFixture.status().put("limit", JSONObject().put("kind", "phone_day"))
        assertNotNull(find(By.text("That’s all the tests this phone can do today."), "limit"))
    }
}
