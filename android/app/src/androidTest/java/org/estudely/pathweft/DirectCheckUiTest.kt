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
        assertTrue(device.wait(Until.hasObject(By.text("Help test delivery")), 10_000))
    }

    @Test fun offUntilTheQuestionIsAnsweredThenOnAndOffAgain() {
        openSettings()
        val row = find(res("settings_direct_check"), "Test direct connections switch")
        assertTrue(row.isCheckable)
        assertFalse("off by default", row.isChecked)
        assertNotNull(find(By.textStartsWith("For testers."), "off text"))

        row.click()
        assertNotNull(device.wait(Until.findObject(By.text("Test direct connections?")), 5000))
        assertNotNull(find(By.textContains("The other phone sees all your phone’s IP addresses, including those of your home network, mobile data, hotspot or VPN."), "IP address sentence"))
        find(res("direct_check_not_now"), "Not now").click()
        assertTrue(device.wait(Until.gone(res("direct_check_turn_on")), 5000))
        assertTrue(fixture.sets.isEmpty())

        find(res("settings_direct_check"), "switch").click()
        find(res("direct_check_turn_on"), "Turn on").click()
        assertTrue(device.wait(Until.hasObject(res("settings_direct_check").checked(true)), 5000))
        assertNotNull(find(By.text("On. No test yet."), "on text"))

        // Turning off needs no question.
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
            "internet_chat" to "On. Waiting: needs Internet chat.",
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
        find(res("settings_delivery_check"), "Help test delivery switch")
        assertFalse(device.hasObject(res("settings_direct_check")))

        fixture.deliveryOn = true
        fixture.direct = DirectFixture.status()
        DirectTrial.shownForTest = false
        openSettings()
        find(res("settings_delivery_check_sent"), "Tests and results")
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
        show("asking", "Asking Bea’s phone, 7 s…")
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
        end("no_answer", "Bea: did not work", "Bea’s phone did not answer.")
    }

    @Test fun nobodyTakingPartAndTheLimit() {
        fixture.direct = DirectFixture.status(takingPart = emptyList())
        openTests()
        assertNotNull(find(By.text("No contact has turned this on yet."), "nobody"))
        assertFalse(find(res("direct_check_test_now"), "button").isEnabled)

        fixture.direct = DirectFixture.status()
        fixture.testNowOutcome = "limit"
        find(res("direct_check_test_now").enabled(true), "Test now").click()
        assertNotNull(find(By.text("Enough tests for now. Try again in a few minutes."), "limit"))
    }
}
