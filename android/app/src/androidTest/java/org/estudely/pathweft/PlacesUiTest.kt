package org.estudely.pathweft

import android.content.Intent
import android.os.SystemClock
import androidx.test.platform.app.InstrumentationRegistry
import androidx.test.uiautomator.By
import androidx.test.uiautomator.BySelector
import androidx.test.uiautomator.StaleObjectException
import androidx.test.uiautomator.UiDevice
import androidx.test.uiautomator.Until
import org.junit.After
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.FixMethodOrder
import org.junit.Test
import org.junit.runners.MethodSorters

/**
 * E-78: the four places with the bar at the bottom and Back when starting from Network (D-56). The virtual phones run
 * without animations, so this checks destinations, selected tabs and Back; [PlacesTest] checks that [Places.open]
 * clears transitions for bar taps only.
 */
@FixMethodOrder(MethodSorters.NAME_ASCENDING)
class PlacesUiTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val context = instrumentation.targetContext
    init {
        Terms.agree(context)
        Guide.markSeen(context)
    }
    private val device = UiDevice.getInstance(instrumentation)
    private val packageName = context.packageName

    /** A view that only the screen of the place has, by the place's button in the bar. */
    private val screens = mapOf("nav_network" to "network_screen", "nav_chats" to "inbox_root",
        "nav_apps" to "app_access_list", "nav_settings" to "settings_list")

    @Before fun prepare() {
        NodeController.initialize(context)
        PathweftService.stopForGood(context)
        await("stopped") { !PathweftService.active && !NodeController.running }
    }

    @After fun leave() {
        device.pressHome()
    }

    private fun await(what: String, condition: () -> Boolean) {
        val deadline = SystemClock.elapsedRealtime() + 15_000
        while (!condition()) {
            check(SystemClock.elapsedRealtime() < deadline) { "Timed out: $what" }
            SystemClock.sleep(100)
        }
    }

    private fun res(name: String): BySelector = By.res(packageName, name)

    private fun launch() {
        context.startActivity(Intent(context, MainActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        assertTrue("Network did not open", device.wait(Until.hasObject(res("network_switch")), 10_000))
    }

    /** The screen behind the bar may redraw between finding a button and tapping it: then find it again. */
    private fun tap(name: String) {
        repeat(5) {
            val button = requireNotNull(device.wait(Until.findObject(res(name)), 10_000)) { "No $name in the bar" }
            try {
                button.click()
                return
            } catch (_: StaleObjectException) {
                SystemClock.sleep(100)
            }
        }
        error("$name kept being redrawn")
    }

    /** A tap on [to] in the bar of the place [from]: its screen is shown, the one before is gone, the bar marks it. */
    private fun switch(from: String, to: String) {
        tap(to)
        assertTrue("$to did not show its place", device.wait(Until.hasObject(res(screens.getValue(to))), 10_000))
        assertTrue("$from stayed after the switch to $to", device.wait(Until.gone(res(screens.getValue(from))), 10_000))
        assertTrue("The bar does not mark $to", requireNotNull(device.wait(Until.findObject(res(to)), 5_000)).isSelected)
    }

    private fun backToNetwork(from: String) {
        device.pressBack()
        assertTrue("Back from $from did not lead to Network", device.wait(Until.hasObject(res("network_switch")), 10_000))
        assertTrue("$from stayed after Back", device.wait(Until.gone(res(screens.getValue(from))), 10_000))
    }

    /** Network is the start: Back there leaves the app, so no place and no second Network were left below it. */
    private fun backOutOfTheApp() {
        device.pressBack()
        assertTrue("Back from Network did not leave the app", device.wait(Until.gone(By.pkg(packageName)), 10_000))
    }

    /** Network → Chats → Apps → Settings → Network → Apps → Network: from the start, between places and back to it. */
    @Test fun a_theBarSwitchesBetweenPlaces() {
        launch()
        var here = "nav_network"
        for (next in listOf("nav_chats", "nav_apps", "nav_settings", "nav_network", "nav_apps", "nav_network")) {
            switch(here, next)
            here = next
        }
        backOutOfTheApp()
    }

    /** Back from each place leads to Network, also after switches between places, which replace each other. */
    @Test fun b_backFromAPlaceLeadsToNetwork() {
        for (place in listOf("nav_chats", "nav_apps", "nav_settings")) {
            launch()
            switch("nav_network", place)
            backToNetwork(place)
        }
        launch()
        var here = "nav_network"
        for (next in listOf("nav_chats", "nav_apps", "nav_settings")) {
            switch(here, next)
            here = next
        }
        backToNetwork(here)
        backOutOfTheApp()
    }
}
