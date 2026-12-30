package org.estudely.pathweft

import android.Manifest
import android.content.Intent
import android.os.Build
import android.os.SystemClock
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
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.FixMethodOrder
import org.junit.Test
import org.junit.runners.MethodSorters

/** The Network screen on a disposable emulator: the switch, the empty state, a contact without a path, the four places. */
@FixMethodOrder(MethodSorters.NAME_ASCENDING)
class NetworkUiTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val context = instrumentation.targetContext
    private val device = UiDevice.getInstance(instrumentation)
    private val packageName = context.packageName
    private val settings = context.getSharedPreferences("node", 0)
    private val names = context.getSharedPreferences("contacts", 0)
    private var savedSettings: String? = null
    private var savedNames: String? = null

    @Before fun prepare() {
        savedSettings = settings.getString("settings", null)
        savedNames = names.getString("names", null)
        val grant = { permission: String -> instrumentation.uiAutomation.grantRuntimePermission(packageName, permission) }
        if (Build.VERSION.SDK_INT >= 33) grant(Manifest.permission.POST_NOTIFICATIONS)
        if (Build.VERSION.SDK_INT >= 37) grant(StartFlow.LOCAL_NETWORK)
        if (Build.VERSION.SDK_INT >= 31) listOf(BlePermissions.CONNECT, BlePermissions.ADVERTISE, BlePermissions.SCAN).forEach(grant)
        stopEverything()
        saveSettings(emptyList())
        Terms.agree(context)
        Guide.markSeen(context)
    }

    @After fun restore() {
        stopEverything()
        settings.edit().apply { savedSettings?.let { putString("settings", it) } ?: remove("settings") }.commit()
        names.edit().apply { savedNames?.let { putString("names", it) } ?: remove("names") }.commit()
    }

    private fun stopEverything() {
        PathweftService.stopForGood(context)
        await("stopped") { !PathweftService.active && !NodeController.running }
    }

    private fun saveSettings(contacts: List<String>) {
        val json = JSONObject().put("name", "Android").put("listen", "127.0.0.1:0").put("relay", true)
            .put("contacts", JSONArray(contacts)).put("routes", JSONArray())
        assertTrue(settings.edit().putString("settings", json.toString()).commit())
    }

    private fun await(what: String, seconds: Int = 15, condition: () -> Boolean) {
        val deadline = SystemClock.elapsedRealtime() + seconds * 1000
        while (!condition()) {
            check(SystemClock.elapsedRealtime() < deadline) { "Timed out: $what; ${NodeController.lastMessage}" }
            SystemClock.sleep(100)
        }
    }

    private fun launch() {
        context.startActivity(Intent(context, MainActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        assertTrue(device.wait(Until.hasObject(By.res(packageName, "network_switch")), 10_000))
    }

    private fun res(name: String): BySelector = By.res(packageName, name)

    private fun find(selector: BySelector, what: String): UiObject2 =
        device.wait(Until.findObject(selector), 10_000) ?: error("Missing $what")

    private fun scrollTo(name: String, what: String): UiObject2 {
        val selector = res(name)
        if (!device.wait(Until.hasObject(selector), 2000) && device.hasObject(By.scrollable(true))) {
            UiScrollable(UiSelector().scrollable(true)).scrollIntoView(UiSelector().resourceId("$packageName:id/$name"))
        }
        return find(selector, what)
    }

    private fun line() = find(res("network_line"), "the line under the name").text

    @Test fun a_fourPlacesAndWhereTheyLead() {
        launch()
        for (place in listOf("nav_network", "nav_chats", "nav_apps", "nav_settings")) find(res(place), place)
        find(res("nav_settings"), "Settings").click()
        scrollTo("settings_raw", "the place Settings").click()
        assertEquals("Developer & advanced", find(res("raw_settings_title"), "the Developer & advanced page").text)
        scrollTo("raw_log", "the log of the network")
        device.pressBack()
        find(res("settings_list"), "back in Settings")
        device.pressBack()
        assertTrue(device.wait(Until.hasObject(res("network_switch")), 5000))
        find(res("nav_chats"), "Chats").click()
        find(res("inbox_root"), "the inbox")
        device.pressBack()
        assertTrue(device.wait(Until.hasObject(res("network_switch")), 5000))
        find(res("nav_apps"), "Apps").click()
        find(res("app_access_list"), "app access")
        device.pressBack()
        assertTrue(device.wait(Until.hasObject(res("network_switch")), 5000))
        // The place that is shown stays.
        find(res("nav_network"), "Network").click()
        assertTrue(device.hasObject(res("network_switch")))
    }

    @Test fun b_theSwitchTurnsNetworkAndBluetoothOnAndOff() {
        launch()
        assertEquals("Off. Messages wait on this phone.", line())
        val switch = find(res("network_switch"), "the switch")
        assertTrue(switch.isCheckable)
        assertFalse(switch.isChecked)
        switch.click()
        await("the network runs") { NodeController.running && PathweftService.active }
        assertTrue(device.wait(Until.hasObject(res("network_line").textStartsWith("On")), 10_000))
        // Bluetooth is wanted too, also when the phone's Bluetooth is off at that moment.
        await("bluetooth wanted") { NodeController.snapshot.optJSONObject("bluetooth")?.optBoolean("wanted") == true }
        assertTrue(device.wait(Until.hasObject(res("network_switch").checked(true)), 5000))
        find(res("network_switch"), "the switch").click()
        await("the network is off") { !NodeController.running && !PathweftService.active }
        assertTrue(device.wait(Until.hasObject(res("network_line").text("Off. Messages wait on this phone.")), 10_000))
        assertFalse("nothing starts again by itself", NodeController.networkWanted(context))
        assertFalse(device.hasObject(res("network_switch").checked(true)))
    }

    @Test fun c_withNobodyAddedYetOneSentenceAndTwoButtons() {
        launch()
        find(By.text("Nobody added yet. Meet in person and scan each other’s card."), "the sentence")
        find(res("network_my_card"), "My card").click()
        // The card page, the same one as under Add a person; with no name yet it asks for one
        // first, in a dialog over the page. UiAutomator only sees the dialog's window while it
        // is up, so the page's own texts cannot be found until the name question is answered.
        if (ContactNames.own(context) == null) {
            find(By.text("Your name on the card"), "the first-time name question")
            find(By.res("android", "button1"), "Show my card").click()
            assertTrue(
                "the name question closes",
                device.wait(Until.gone(By.text("Your name on the card")), 5000),
            )
        }
        find(By.text("Show this code to someone who wants to add you."), "the card page")
        find(res("together_qr"), "the code")
        device.pressBack()
        find(res("network_add_person"), "Add a person").click()
        find(By.descStartsWith("We’re together, "), "the in-person action").also { assertTrue(it.isEnabled) }
        find(By.descStartsWith("We’re far apart, "), "the invite action").also { assertTrue(it.isEnabled) }
        find(By.text("Add a person"), "the page title")
        device.pressBack()
    }

    @Test fun d_aContactWithoutAPathIsListedBelowNoPathRightNow() {
        saveSettings(listOf(KEY))
        names.edit().putString("names", JSONObject().put(KEY, "Anna").toString()).commit()
        launch()
        find(By.text("No path right now"), "the heading")
        find(By.text("Anna"), "the name")
        // The network is off: nothing is known, so no time is shown, and the person is described as a whole.
        assertFalse(device.hasObject(By.textStartsWith("Last reached")))
        find(By.desc("Anna, no path right now"), "the spoken description of the row")
        find(By.desc("Write to Anna"), "the speech bubble")
        // Running, the same person is still without a path, and says that she was never reached.
        find(res("network_switch"), "the switch").click()
        await("the network runs") { NodeController.running }
        find(By.text("Not reached yet"), "the time of the last contact")
        assertTrue(device.hasObject(By.text("Bluetooth")))
        find(By.text("Wi-Fi"), "the Wi-Fi row")
    }

    @Test fun e_aTapOnThePersonAndOnTheBubbleOpenTheirScreens() {
        saveSettings(listOf(KEY))
        names.edit().putString("names", JSONObject().put(KEY, "Anna").toString()).commit()
        launch()
        find(By.desc("Write to Anna"), "the speech bubble").click()
        find(res("group_chat_root"), "the chat")
        device.pressBack()
        assertTrue(device.wait(Until.hasObject(res("network_switch")), 5000))
        find(By.descStartsWith("Anna, no path right now"), "the row").click()
        find(res("person_screen"), "the page of the person")
        assertEquals("Anna", find(res("person_title"), "the name at the top").text)
    }

    @Test fun f_passingMessagesOnHasNoSwitchAndShowsTheCount() {
        launch()
        find(res("network_switch"), "the switch").click()
        await("the network runs") { NodeController.running }
        val row = scrollTo("network_relay", "the row of what was passed on")
        assertFalse("nothing to switch", row.isCheckable)
        find(By.text("Passed on for others"), "the title")
        assertTrue(device.wait(Until.hasObject(By.textContains("packet")), 10_000))
        assertTrue(NodeController.snapshot.optBoolean("relay", false))
    }

    /** Google Play asks for this: no message before the person has agreed to the terms. */
    @Test fun g_theTermsComeFirstAndOnlyOnce() {
        assertTrue(context.getSharedPreferences("guide", 0).edit().clear().commit())
        val agreement = context.getSharedPreferences("terms", 0)
        // Simulate an upgrade from 0.3.25 (agreed = 3 < Terms.VERSION = 4): must ask again.
        assertTrue(agreement.edit().putInt("agreed", 3).commit())
        assertFalse(Terms.agreed(context))
        assertTrue(agreement.edit().clear().commit())
        val open = {
            context.startActivity(Intent(context, MainActivity::class.java)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        }
        val title = By.text("Before you start")
        open()
        find(title, "the question")
        // "Close" leaves the app and agrees to nothing.
        find(By.res("android", "button2"), "Close").click()
        assertTrue(device.wait(Until.gone(title), 5000))
        assertFalse(Terms.agreed(context))
        open()
        find(title, "the question again")
        for ((button, sentence) in listOf("terms_open" to "3. Not for emergencies", "privacy_open" to "What stays on your phone")) {
            // The links stand after the text, which may need scrolling first.
            repeat(8) {
                if (!device.hasObject(res(button))) device.findObject(res("safe_scroll"))?.scroll(androidx.test.uiautomator.Direction.DOWN, 0.8f)
            }
            find(res(button), button).click()
            assertTrue(button, sentence in find(res("terms_document"), "the text").text)
            find(By.res("android", "button1"), "Close").click()
            assertTrue(device.wait(Until.gone(res("terms_document")), 5000))
        }
        device.pressBack()
        // The title may have scrolled away with the text, so the button stands for the question.
        find(By.res("android", "button1").text("I agree"), "the question, which Back does not answer")
        find(By.res("android", "button1"), "I agree").click()
        await("agreed") { Terms.agreed(context) }
        val welcome = By.text("Welcome to Pathweft")
        find(welcome, "the guide")
        find(By.text("Skip"), "Skip").click()
        find(res("network_switch"), "Network after Skip")
        assertTrue(Guide.seen(context))
        launch()
        assertFalse(device.wait(Until.hasObject(welcome), 2000))
        assertFalse(device.wait(Until.hasObject(title), 2000) == true)
    }

    @Test fun anUpgradeShowsTheGuideAndBackSkipsIt() {
        assertTrue(context.getSharedPreferences("guide", 0).edit().clear().commit())
        context.startActivity(Intent(context, MainActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        find(By.text("Welcome to Pathweft"), "the guide after an upgrade")
        device.pressBack()
        find(res("network_switch"), "Network after Back")
        assertTrue(Guide.seen(context))
    }

    /** Not only the screen: a start without agreement (after a reboot, an update, from Android) runs nothing. */
    @Test fun i_theServiceRunsNothingWithoutAgreement() {
        assertTrue(context.getSharedPreferences("terms", 0).edit().clear().commit())
        context.startForegroundService(Intent(context, PathweftService::class.java).setAction(PathweftService.RESTORE))
        context.startForegroundService(Intent(context, PathweftService::class.java))
        SystemClock.sleep(3000)
        assertFalse(NodeController.running)
        assertFalse(PathweftService.active)
        Terms.agree(context)
    }

    @Test fun h_aPersonCanBeReported() {
        saveSettings(listOf(KEY))
        names.edit().putString("names", JSONObject().put(KEY, "Anna").toString()).commit()
        launch()
        find(By.descStartsWith("Anna, no path right now"), "the row").click()
        // On the page of the person, Report is in the menu at the top; the page is read first.
        find(res("person_block"), "the page, read")
        find(res("person_more"), "the menu").click()
        find(res("contact_report"), "Report").click()
        assertTrue(find(By.textContains(Terms.CONTACT), "where the report goes").text.contains("Call the police first"))
        find(By.res("android", "button2"), "Cancel").click()
    }

    @Test fun j_mapOpensFromNetworkAndReturns() {
        launch()
        scrollTo("network_map", "the map entry").click()
        find(res("network_map_screen"), "the map screen")
        find(res("network_map_view"), "the map view")
        device.pressBack()
        assertTrue(device.wait(Until.hasObject(res("network_switch")), 5000))
    }

    private companion object {
        const val KEY = "b27ea1fffe635725ef4748e2e990c9ba3be8eb8087443c602a4fbdf43132065e3339ee5bc85e982fc3223a66d9e55b1276e41a94746402ae8531c76cead3eb69"
    }
}
