package org.estudely.pathweft

import android.Manifest
import android.content.ClipboardManager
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
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.FixMethodOrder
import org.junit.Test
import org.junit.runners.MethodSorters

/** The place Settings on a disposable emulator: its rows, the switches, Start by itself, the ID, and where each row leads. */
@FixMethodOrder(MethodSorters.NAME_ASCENDING)
class SettingsUiTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val context = instrumentation.targetContext
    private val device = UiDevice.getInstance(instrumentation)
    private val packageName = context.packageName
    private val settings = context.getSharedPreferences("node", 0)
    private val byItself = context.getSharedPreferences("start_by_itself", 0)
    private val noticeNames = context.getSharedPreferences("notice_names", 0)
    private var savedSettings: String? = null

    @Before fun prepare() {
        savedSettings = settings.getString("settings", null)
        val grant = { permission: String -> instrumentation.uiAutomation.grantRuntimePermission(packageName, permission) }
        if (Build.VERSION.SDK_INT >= 33) grant(Manifest.permission.POST_NOTIFICATIONS)
        if (Build.VERSION.SDK_INT >= 37) grant(StartFlow.LOCAL_NETWORK)
        stopEverything()
        val json = JSONObject().put("name", "Android").put("listen", "127.0.0.1:0").put("relay", true)
            .put("contacts", JSONArray()).put("routes", JSONArray())
        assertTrue(settings.edit().putString("settings", json.toString()).commit())
        assertTrue(byItself.edit().clear().commit())
        assertTrue(noticeNames.edit().clear().commit())
        Terms.agree(context)
        Guide.markSeen(context)
    }

    @After fun restore() {
        StartByItself.bootForTest = null
        StartByItself.checkAgainForTest()
        stopEverything()
        settings.edit().apply { savedSettings?.let { putString("settings", it) } ?: remove("settings") }.commit()
        byItself.edit().clear().commit()
        noticeNames.edit().clear().commit()
    }

    private fun stopEverything() {
        PathweftService.stopForGood(context)
        await("stopped") { !PathweftService.active && !NodeController.running }
    }

    private fun await(what: String, seconds: Int = 15, condition: () -> Boolean) {
        val deadline = SystemClock.elapsedRealtime() + seconds * 1000
        while (!condition()) {
            check(SystemClock.elapsedRealtime() < deadline) { "Timed out: $what; ${NodeController.lastMessage}" }
            SystemClock.sleep(100)
        }
    }

    private fun launch() {
        context.startActivity(Intent(context, SettingsPlaceActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        assertTrue(device.wait(Until.hasObject(res("settings_list")), 10_000))
    }

    private fun res(name: String): BySelector = By.res(packageName, name)

    /** Rows below the fold are scrolled to first: UiAutomator sees only what is on the screen. */
    private fun find(selector: BySelector, what: String): UiObject2 {
        device.wait(Until.findObject(selector), 3000)?.let { return it }
        if (device.hasObject(By.scrollable(true))) UiScrollable(UiSelector().scrollable(true)).flingToEnd(5)
        return device.wait(Until.findObject(selector), 5000) ?: error("Missing $what")
    }

    private fun saved() = JSONObject(NodeController.settings())

    @Test fun a_theRowsOfThePlaceWithWhatTheySay() {
        launch()
        assertTrue(find(res("nav_settings"), "the place").isSelected)
        for ((row, description) in listOf(
            "settings_start_by_itself" to "Start by itself. Also after the phone restarts",
            "settings_find_paths" to "Find paths by itself. Asks devices nearby for a way to your people",
            "settings_protect_links" to "Protect every link. Encrypts each hop. Devices without it are refused",
            "settings_change_keys" to "Change keys as you write. Experimental, not yet checked by outside experts",
        )) {
            val view = find(res(row), row)
            assertEquals(description, view.contentDescription)
            assertTrue(row, view.isCheckable)
            assertTrue(row, view.isChecked)
        }
        // D-96: after the four switches, off by default, saying what it lets through.
        val showNames = find(res("settings_show_names"), "show names")
        assertEquals("Show names in notifications. Says who wrote, never what. You can then reply from the " +
            "notification. Apps that may read your notifications, or a watch, see the names too.",
            showNames.contentDescription)
        assertTrue(showNames.isCheckable)
        assertFalse("off by default", showNames.isChecked)
        // "Keep Pathweft running" (checked here, while the row is still on the first screen):
        // it says what Android says about the background, so whichever of the four texts the
        // emulator gives is accepted, and no other.
        val keepRunning = find(res("settings_keep_running"), "keep Pathweft running")
        val keepTexts = listOf(
            R.string.settings_keep_running_stopped, R.string.settings_keep_running_may_pause,
            R.string.settings_keep_running_allowed, R.string.settings_keep_running_unknown,
        ).map { context.getString(it) }
        assertTrue("keep running description: ${keepRunning.contentDescription}",
            keepTexts.any { keepRunning.contentDescription == "Keep Pathweft running, $it" })
        assertTrue("keep running is at least 48dp high",
            keepRunning.visibleBounds.height() >= 47 * context.resources.displayMetrics.density)
        keepRunning.click()
        // The framework dialog draws its buttons in capitals; their ids are the stable way to find them.
        find(By.res("android", "button1"), "open settings")
        find(By.res("android", "button2"), "not now").click()
        assertTrue(device.wait(Until.gone(By.res("android", "button2")), 5000))
        // The block list is read in the background.
        find(res("settings_blocked_people"), "blocked people")
        assertTrue("blocked people", device.wait(Until.hasObject(res("settings_blocked_people").desc("Blocked people, None")), 5000))
        assertEquals("Mailbox, Shown when Pathweft is on.", find(res("settings_mailbox"), "mailbox").contentDescription)
        assertEquals("Feeds, Shown when Pathweft is on.", find(res("settings_feeds"), "feeds").contentDescription)
        val id = NodeController.publicIdentity.optString("id")
        assertTrue(find(res("settings_your_id"), "your ID").contentDescription.startsWith("Your ID, beginning ${id.take(12)}"))
        find(res("settings_raw"), "the raw page")
        for (row in listOf("settings_guide", "settings_report", "settings_terms", "settings_privacy", "settings_licences")) find(res(row), row)
        assertEquals("Pathweft " + BuildConfig.VERSION_NAME, find(res("settings_version"), "the version").text)
    }

    @Test fun theGuideCanBeReopenedAfterItWasSkipped() {
        launch()
        find(res("settings_guide"), "Show the guide").click()
        find(By.text("Welcome to Pathweft"), "the guide")
        find(By.text("Next"), "Next").click()
        find(By.text("Add people"), "the second page")
        device.pressBack()
        find(By.text("Welcome to Pathweft"), "the first page again")
        device.pressBack()
        find(res("settings_list"), "Settings after Back")
        assertTrue(Guide.seen(context))
    }

    @Test fun b_theNodeSwitchesSaveTheOwnersChoice() {
        launch()
        find(res("settings_find_paths"), "find paths").click()
        await("discovery saved off") { saved().has("discovery") && !NodeSwitches.discovery(saved()) }
        assertTrue(device.wait(Until.hasObject(res("settings_find_paths").checked(false)), 5000))
        find(res("settings_find_paths"), "find paths").click()
        await("discovery saved on") { NodeSwitches.discovery(saved()) }
        find(res("settings_protect_links"), "protect links").click()
        await("protected links saved off") { saved().has("protected_links") && !NodeSwitches.protectedLinks(saved()) }
        find(res("settings_protect_links"), "protect links").click()
        await("protected links saved on") { NodeSwitches.protectedLinks(saved()) }
        assertTrue(device.wait(Until.hasObject(res("settings_protect_links").checked(true)), 5000))
    }

    @Test fun c_changingKeysIsTurnedOffOnlyAfterTheQuestion() {
        launch()
        val question = By.text(context.getString(R.string.settings_keys_off_title))
        find(res("settings_change_keys"), "change keys").click()
        assertNotNull(device.wait(Until.findObject(question), 5000))
        // Today's explanation of what happens to messages from contacts with a secure session.
        assertNotNull(device.findObject(By.text(NodeSwitches.FORWARD_SECRECY_OFF_BODY)))
        find(By.res("android", "button2"), "Keep on").click()
        assertTrue(device.wait(Until.gone(question), 5000))
        assertTrue(NodeSwitches.forwardSecrecy(saved()))
        assertTrue(find(res("settings_change_keys"), "change keys").isChecked)
        find(res("settings_change_keys"), "change keys").click()
        find(By.res("android", "button1"), "Turn off").click()
        await("forward secrecy saved off") { saved().has("forward_secrecy") && !NodeSwitches.forwardSecrecy(saved()) }
        assertTrue(device.wait(Until.hasObject(res("settings_change_keys").checked(false)), 5000))
        // Back on without a question.
        find(res("settings_change_keys"), "change keys").click()
        await("forward secrecy saved on") { NodeSwitches.forwardSecrecy(saved()) }
    }

    /**
     * Off: a restart of the phone forgets that the owner had switched the network on, so nothing starts by itself after
     * it. An update and Android bringing the service back still start what the owner left running, because neither is
     * the owner's choice. On, as by default, a restart starts it too (E-54).
     */
    @Test fun d_startByItselfDecidesWhetherARestartStartsPathweft() {
        StartByItself.checkAgainForTest()
        NodeController.networkWanted(context) // the boot as it is now
        // The owner switches the network on; it is wanted.
        context.startForegroundService(Intent(context, PathweftService::class.java))
        await("the network runs") { NodeController.running }
        assertTrue(NodeController.networkWanted(context))
        launch()
        find(res("settings_start_by_itself"), "start by itself").click()
        await("saved off") { !StartByItself.on(context) }
        assertTrue(device.wait(Until.hasObject(res("settings_start_by_itself").checked(false)), 5000))
        // Android ends it without the owner; an update and Android itself bring it back.
        endWithoutTheOwner()
        BootReceiver().onReceive(context, Intent(Intent.ACTION_MY_PACKAGE_REPLACED))
        await("an update started the network") { NodeController.running }
        endWithoutTheOwner()
        context.startForegroundService(Intent(context, PathweftService::class.java).setAction(PathweftService.RESTORE))
        await("Android brought the network back") { NodeController.running }
        endWithoutTheOwner()
        // The phone restarts: the first look forgets the wish, so nothing starts.
        restartThePhone()
        assertFalse("a restart kept the wish", NodeController.networkWanted(context))
        BootReceiver().onReceive(context, Intent(Intent.ACTION_BOOT_COMPLETED))
        SystemClock.sleep(3000)
        assertFalse("a restart started the network", PathweftService.active)
        // On, as it is by default: a network the owner switched on comes back after a restart (E-54).
        find(res("settings_start_by_itself"), "start by itself").click()
        await("saved on") { StartByItself.on(context) }
        context.startForegroundService(Intent(context, PathweftService::class.java))
        await("the network runs again") { NodeController.running }
        endWithoutTheOwner()
        restartThePhone()
        assertTrue("a restart forgot the wish with the switch on", NodeController.networkWanted(context))
        BootReceiver().onReceive(context, Intent(Intent.ACTION_BOOT_COMPLETED))
        await("a restart started the network") { NodeController.running }
    }

    /** As when Android ends the app: the service stops, and the owner's wish stays. */
    private fun endWithoutTheOwner() {
        context.stopService(Intent(context, PathweftService::class.java))
        await("stopped") { !PathweftService.active && !NodeController.running }
        assertTrue("the owner's wish stays", NodeController.networkWanted(context))
    }

    /** What the first process after a restart of the phone sees: another boot. */
    private fun restartThePhone() {
        val count = (StartByItself.bootForTest?.count ?: 1_000) + 1
        StartByItself.bootForTest = StartByItself.Boot(count, count * 3_600_000L)
        StartByItself.checkAgainForTest()
    }

    @Test fun e_theIdIsCopied() {
        launch()
        val id = NodeController.publicIdentity.optString("id")
        assertEquals(64, id.length)
        find(res("settings_your_id"), "your ID").click()
        var copied: String? = null
        await("copied") {
            instrumentation.runOnMainSync {
                copied = context.getSystemService(ClipboardManager::class.java).primaryClip?.getItemAt(0)?.text?.toString()
            }
            copied == id
        }
    }

    @Test fun f_eachRowLeadsWhereItSays() {
        launch()
        // The network is off: the mailbox and the feeds say so, as on the old page.
        find(res("settings_mailbox"), "mailbox").click()
        assertTrue(find(res("mailbox_notice"), "the mailbox notice").text.contains("Start the network first"))
        find(By.res("android", "button2"), "Close").click()
        find(res("settings_feeds"), "feeds").click()
        assertTrue(find(res("feeds_notice"), "the feeds notice").text.contains("Start the network first"))
        find(By.res("android", "button2"), "Close").click()
        // The page with every control of today's main screen, and Back to the place.
        find(res("settings_raw"), "the raw page").click()
        assertEquals("Log, fixed routes and raw settings", find(res("raw_settings_title"), "its title").text)
        find(res("start_network"), "a control of the old page")
        find(res("raw_settings_back"), "Back").click()
        find(res("settings_list"), "the place again")
        // Blocked people opens the list of people.
        val people = instrumentation.addMonitor(ContactsActivity::class.java.name, null, false)
        try {
            find(res("settings_blocked_people"), "blocked people").click()
            assertNotNull("the list of people", instrumentation.waitForMonitorWithTimeout(people, 10_000)?.also { it.finish() })
        } finally { instrumentation.removeMonitor(people) }
        find(res("settings_list"), "the place again")
        // What Google Play asks for.
        for ((row, sentence) in listOf("settings_terms" to "3. Not for emergencies", "settings_privacy" to "What stays on your phone")) {
            find(res(row), row).click()
            assertTrue(row, sentence in find(res("terms_document"), "the text").text)
            find(By.res("android", "button1"), "Close").click()
            assertTrue(device.wait(Until.gone(res("terms_document")), 5000))
        }
        find(res("settings_report"), "report").click()
        assertTrue(find(By.textContains(Terms.CONTACT), "where the report goes").text.contains("Call the police first"))
        find(By.res("android", "button2"), "Cancel").click()
        find(res("settings_licences"), "licences").click()
        assertTrue(find(res("licenses_text"), "the notices").text.contains("Apache"))
        find(By.res("android", "button1"), "Close").click()
    }

    @Test fun g_theRawPageShowsTheLogOfTheNetworkWhileItRuns() {
        context.startActivity(Intent(context, SettingsActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        assertTrue(device.wait(Until.hasObject(res("start_network")), 10_000))
        val off = context.getString(R.string.settings_log_off)
        assertEquals(off, find(res("raw_log"), "the log").text)
        context.startForegroundService(Intent(context, PathweftService::class.java))
        await("the network runs") { NodeController.running }
        // Alone on this phone the node has nothing to tell yet: no link, no path.
        assertTrue(device.wait(Until.hasObject(res("raw_log").text(context.getString(R.string.settings_log_empty))), 10_000))
    }

    /** Network says when finding paths is off, and its button leads to the switch, in the place Settings. */
    @Test fun h_networksNoteAboutFindingPathsLeadsToThePlace() {
        val json = JSONObject(settings.getString("settings", "{}")!!).put("discovery", false).put("contacts", JSONArray().put(KEY))
        assertTrue(settings.edit().putString("settings", json.toString()).commit())
        context.startForegroundService(Intent(context, PathweftService::class.java))
        await("the network runs") { NodeController.running }
        context.startActivity(Intent(context, MainActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        find(By.textStartsWith("Finding paths is switched off"), "the note")
        find(By.text("Settings").clazz("android.widget.Button"), "its button").click()
        assertFalse(find(res("settings_find_paths"), "the switch").isChecked)
        assertTrue(find(res("nav_settings"), "the place").isSelected)
    }

    @Test fun i_showNamesInNotificationsSavesTheChoice() {
        launch()
        find(res("settings_show_names"), "show names").click()
        await("names on") { NoticeNames.on(context) }
        assertTrue(device.wait(Until.hasObject(res("settings_show_names").checked(true)), 5000))
        find(res("settings_show_names"), "show names").click()
        await("names off") { !NoticeNames.on(context) }
        assertTrue(device.wait(Until.hasObject(res("settings_show_names").checked(false)), 5000))
    }

    private companion object {
        /** A real two-key identity's public key (as in NetworkUiTest), never seen on the network. */
        const val KEY = "b27ea1fffe635725ef4748e2e990c9ba3be8eb8087443c602a4fbdf43132065e3339ee5bc85e982fc3223a66d9e55b1276e41a94746402ae8531c76cead3eb69"
    }
}
