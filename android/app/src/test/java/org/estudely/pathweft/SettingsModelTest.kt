package org.estudely.pathweft

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.w3c.dom.Element
import java.io.File
import java.util.Locale
import javax.xml.parsers.DocumentBuilderFactory

/** The texts the place really shows: read from `res/values/settings.xml` and the files of the few shared ones. */
internal object SettingsXmlTexts : SettingsTexts {
    private val strings = HashMap<String, String>()
    private val plurals = HashMap<String, Map<String, String>>()
    val ownStrings = HashSet<String>()
    val ownPlurals = HashSet<String>()

    init {
        for (file in listOf("settings.xml", "terms.xml", "about.xml", "guide.xml", "nearby.xml")) {
            val root = DocumentBuilderFactory.newInstance().newDocumentBuilder().parse(File("src/main/res/values/$file")).documentElement
            for (index in 0 until root.childNodes.length) {
                val node = root.childNodes.item(index) as? Element ?: continue
                val name = node.getAttribute("name")
                when (node.tagName) {
                    // Android turns \' into '; the XML parser leaves the backslash, so do what Android does.
                    "string" -> { strings[name] = node.textContent.replace("\\'", "'"); if (file == "settings.xml") ownStrings += name }
                    "plurals" -> {
                        plurals[name] = (0 until node.childNodes.length).mapNotNull { node.childNodes.item(it) as? Element }
                            .associate { it.getAttribute("quantity") to it.textContent }
                        if (file == "settings.xml") ownPlurals += name
                    }
                }
            }
        }
    }

    fun has(name: String) = name in strings || name in plurals

    override fun text(id: SettingsMsg, vararg args: Any): String = String.format(Locale.ENGLISH, strings.getValue(id.resource), *args)
    override fun plural(id: SettingsPlural, count: Int, vararg args: Any): String =
        String.format(Locale.ENGLISH, plurals.getValue(id.resource).getValue(if (count == 1) "one" else "other"), *args)
}

class SettingsModelTest {
    @Test fun everyLinkTargetHasAViewId() {
        // A missing entry crashed the Settings screen when the Internet chat row was added.
        assertEquals(SettingsTarget.entries.toSet(), SETTINGS_TARGET_IDS.keys)
    }

    private fun input(
        running: Boolean = true, startByItself: Boolean = true, blocked: Int? = 0,
        keepRunning: KeepRunningState = KeepRunningState.ALLOWED,
        photoSpaceBytes: Long? = null,
    ) = SettingsInput(running = running, startByItself = startByItself, blocked = blocked, version = "0.2.0",
        keepRunning = keepRunning, photoSpaceBytes = photoSpaceBytes)

    private fun screen(input: SettingsInput) = SettingsModel.build(input, SettingsXmlTexts)
    private fun SettingsScreen.toggle(switch: SettingsSwitch) = items.filterIsInstance<SettingsItem.Toggle>().single { it.switch == switch }
    private fun SettingsScreen.link(target: SettingsTarget) = items.filterIsInstance<SettingsItem.Link>().single { it.target == target }
    private fun SettingsScreen.internet() = items.filterIsInstance<SettingsItem.InternetToggle>().single()
    private fun SettingsScreen.keepRunning() = items.filterIsInstance<SettingsItem.KeepRunning>().single()

    // Photos (review point 13): the row is there only when the node speaks items.

    @Test fun photoRowAbsentWithoutItemSupport() {
        val shown = screen(input(photoSpaceBytes = null))
        assertTrue(shown.items.filterIsInstance<SettingsItem.Link>().none { it.target == SettingsTarget.PHOTOS_DELETE })
    }

    @Test fun photoRowShowsSpaceUsed() {
        val shown = screen(input(photoSpaceBytes = 2048))
        val row = shown.link(SettingsTarget.PHOTOS_DELETE)
        assertEquals("Delete all photos", row.title)
        assertEquals("Photos use 2 KB on this phone.", row.text)
    }

    @Test fun photoRowIsInSettingsBeforeDeveloperAndAdvanced() {
        val shown = screen(input(photoSpaceBytes = 2048))
        val photo = shown.items.indexOf(shown.link(SettingsTarget.PHOTOS_DELETE))
        val nearby = shown.items.indexOf(shown.link(SettingsTarget.NEARBY))
        val raw = shown.items.indexOf(shown.link(SettingsTarget.RAW))
        assertTrue("photo row after Nearby", photo > nearby)
        assertTrue("photo row before Developer & advanced", photo < raw)
    }

    // As drawn.

    @Test fun theRowsOfThePictureInTheirOrderAndThenWhatGooglePlayAsksFor() {
        val shown = screen(input())
        assertEquals("Settings", shown.title)
        assertEquals(listOf("Start by itself",
            "Show names in notifications", "Keep Pathweft running",
            "Internet", "Blocked people", "Nearby", "Developer & advanced",
            "Show the guide", "Report a person or a problem", "Terms of use", "Privacy policy", "Open-source licences"),
            shown.items.mapNotNull { (it as? SettingsItem.Toggle)?.title ?: (it as? SettingsItem.KeepRunning)?.title ?: (it as? SettingsItem.InternetToggle)?.title ?: (it as? SettingsItem.Link)?.title })
        assertEquals(listOf("Also after the phone restarts",
            "Says who wrote, never what. You can then reply from the notification. Apps that may read your notifications, or a watch, see the names too."),
            shown.items.filterIsInstance<SettingsItem.Toggle>().map { it.text })
        assertEquals("None", shown.link(SettingsTarget.BLOCKED_PEOPLE).text)
        assertEquals("Log, mailbox, feeds, your ID, raw tools", shown.link(SettingsTarget.RAW).text)
        // The version is the last thing on the page, after a gap that parts the rows of the design from the rest.
        assertEquals(SettingsItem.Caption("version", "Pathweft 0.2.0"), shown.items.last())
        val gap = shown.items.indexOfFirst { it is SettingsItem.Gap }
        assertEquals(shown.items.indexOf(shown.link(SettingsTarget.RAW)) + 1, gap)
        // The rows about the app have their title only.
        for (target in listOf(SettingsTarget.GUIDE, SettingsTarget.REPORT, SettingsTarget.TERMS, SettingsTarget.PRIVACY, SettingsTarget.LICENCES)) {
            assertNull(target.name, shown.link(target).text)
        }
        assertEquals("every key once", shown.items.size, shown.items.map { it.key }.toSet().size)
    }

    // The switches.

    @Test fun internetRowReflectsCurrentState() {
        // Off: the split row says so in its own words, and the switch is off.
        val off = screen(input().copy(internetText = "Off", internetOn = false, internetOff = true)).internet()
        assertEquals("Off. For people far away", off.text)
        assertFalse(off.on)
        assertFalse(off.attention)
        assertEquals("Internet, Off. For people far away. Opens internet settings.", off.description)
        for (state in listOf("Starting…", "On · 2 relays", "Paused while roaming", "Checking relays…")) {
            val row = screen(input().copy(internetText = state, internetOn = true)).internet()
            assertEquals(state, row.text)
            assertTrue(row.on)
            assertEquals("Internet, $state. Opens internet settings.", row.description)
        }
        // Attention (for example a blocked network) is carried on the row, for the attention colour.
        val attention = screen(input().copy(internetText = "Allow background data for Pathweft in Android settings.", internetOn = true, internetAttention = true)).internet()
        assertTrue(attention.attention)
        assertEquals("Internet", attention.title)
    }

    // Keep Pathweft running.

    @Test fun keepRunningSaysWhatAndroidSaysInEveryState() {
        val stopped = screen(input(keepRunning = KeepRunningState.BACKGROUND_RESTRICTED)).keepRunning()
        assertEquals("Keep Pathweft running", stopped.title)
        assertEquals("Android stops Pathweft in the background. Messages may not arrive.", stopped.text)
        assertTrue("the stopped state takes the attention colour", stopped.attention)
        assertEquals(KeepRunningState.BACKGROUND_RESTRICTED, stopped.state)
        assertEquals("Keep Pathweft running, Android stops Pathweft in the background. Messages may not arrive.", stopped.description)

        val mayPause = screen(input(keepRunning = KeepRunningState.MAY_PAUSE)).keepRunning()
        assertEquals("Android may pause Pathweft to save battery. Tap to allow it to keep running.", mayPause.text)
        assertFalse(mayPause.attention)
        assertEquals("Keep Pathweft running, Android may pause Pathweft to save battery. Tap to allow it to keep running.", mayPause.description)

        val allowed = screen(input(keepRunning = KeepRunningState.ALLOWED)).keepRunning()
        assertEquals("Android lets Pathweft keep running.", allowed.text)
        assertFalse(allowed.attention)
        assertEquals("Keep Pathweft running, Android lets Pathweft keep running.", allowed.description)

        // Not read (or cannot be read): the row stays, and never claims all is well.
        val unknown = screen(input(keepRunning = KeepRunningState.UNKNOWN)).keepRunning()
        assertEquals("Check Android's battery setting for Pathweft.", unknown.text)
        assertFalse(unknown.attention)
        assertEquals("Keep Pathweft running, Check Android's battery setting for Pathweft.", unknown.description)
        assertEquals("row:keep_running", unknown.key)
    }

    @Test fun keepRunningIsDirectlyAfterTheSwitchesAndBeforeTheDeliveryCheck() {
        val shown = screen(input())
        val row = shown.items.indexOf(shown.keepRunning())
        // Start by itself, Show names in notifications (D-96), then Keep Pathweft running.
        assertEquals("after Show names in notifications", 2, row)
        assertEquals(SettingsSwitch.SHOW_NAMES, (shown.items[row - 1] as SettingsItem.Toggle).switch)
        assertEquals(SettingsSwitch.START_BY_ITSELF, (shown.items[row - 2] as SettingsItem.Toggle).switch)
        // With the required testing data row present, "Keep Pathweft running" still comes before it.
        val validAppKey = "0123456789abcdef0123456789abcdef"
        DeliveryCheckKey.appKeyForTest = validAppKey
        TestingTelemetry.requiredForTest = true
        try {
            val withDelivery = screen(input().copy(
                deliveryCheck = DeliveryCheckStatus(available = true, on = true, testerDisplay = "7F3K-92QD"),
                deliveryCheckTexts = DeliveryCheckXmlTexts,
            ))
            val keepAt = withDelivery.items.indexOf(withDelivery.keepRunning())
            val deliveryAt = withDelivery.items.indexOfFirst { it is SettingsItem.Link && it.target == SettingsTarget.DELIVERY_CHECK_SENT }
            assertEquals(2, keepAt)
            assertEquals("the testing data row follows", keepAt + 1, deliveryAt)
        } finally {
            TestingTelemetry.requiredForTest = null
            DeliveryCheckKey.appKeyForTest = null
        }
        // When TestingTelemetry.required is false, no legacy toggle row is emitted (E-120).
        TestingTelemetry.requiredForTest = false
        try {
            val withoutDelivery = screen(input().copy(
                deliveryCheck = DeliveryCheckStatus(available = true, on = true),
                deliveryCheckTexts = DeliveryCheckXmlTexts,
            ))
            assertFalse(withoutDelivery.items.any { it is SettingsItem.Link && it.target == SettingsTarget.DELIVERY_CHECK_SENT })
        } finally {
            TestingTelemetry.requiredForTest = null
        }
    }

    @Test fun theSwitchesShowTheAppsChoices() {
        assertTrue(screen(input()).toggle(SettingsSwitch.START_BY_ITSELF).on)
        assertFalse(screen(input(startByItself = false)).toggle(SettingsSwitch.START_BY_ITSELF).on)
        // "Show names in notifications" (D-96) is off by default and after an update.
        assertFalse(screen(input()).toggle(SettingsSwitch.SHOW_NAMES).on)
        assertTrue(screen(input().copy(showNames = true)).toggle(SettingsSwitch.SHOW_NAMES).on)
    }

    // Blocked people.

    @Test fun blockedPeopleAreCountedAndNothingIsSaidBeforeTheListWasRead() {
        assertEquals("None", screen(input(blocked = 0)).link(SettingsTarget.BLOCKED_PEOPLE).text)
        assertEquals("1 person", screen(input(blocked = 1)).link(SettingsTarget.BLOCKED_PEOPLE).text)
        assertEquals("3 people", screen(input(blocked = 3)).link(SettingsTarget.BLOCKED_PEOPLE).text)
        val unread = screen(input(blocked = null)).link(SettingsTarget.BLOCKED_PEOPLE)
        assertEquals("the row keeps its room", "", unread.text)
        assertEquals("Blocked people", unread.description)
        // The list is read with the network off too.
        assertEquals("2 people", screen(input(running = false, blocked = 2)).link(SettingsTarget.BLOCKED_PEOPLE).text)
    }

    // Spoken.

    @Test fun everyRowIsOneSpokenThing() {
        val shown = screen(input(blocked = 2))
        assertEquals("Keep Pathweft running, Android lets Pathweft keep running.", shown.keepRunning().description)
        assertEquals("Blocked people, 2 people", shown.link(SettingsTarget.BLOCKED_PEOPLE).description)
        assertEquals("Developer & advanced, Log, mailbox, feeds, your ID, raw tools", shown.link(SettingsTarget.RAW).description)
        assertEquals("Terms of use", shown.link(SettingsTarget.TERMS).description)
    }

    // The texts.

    @Test fun everyTextHasItsEntryInTheResources() {
        assertEquals("a text in the table for each id", SettingsMsg.values().toSet(), SETTINGS_STRINGS.keys)
        assertEquals(SettingsPlural.values().toSet(), SETTINGS_PLURALS.keys)
        val strings = R.string::class.java.fields.associate { it.getInt(null) to it.name }
        val plurals = R.plurals::class.java.fields.associate { it.getInt(null) to it.name }
        for ((id, resource) in SETTINGS_STRINGS) assertEquals(id.resource, strings[resource])
        for ((id, resource) in SETTINGS_PLURALS) assertEquals(id.resource, plurals[resource])
        for (id in SettingsMsg.values()) assertTrue(id.resource, SettingsXmlTexts.has(id.resource))
        for (id in SettingsPlural.values()) assertTrue(id.resource, SettingsXmlTexts.has(id.resource))
        // Every text of the place's own file is used: by the model, or by the screen itself.
        val screenOnly = setOf(
            "settings_id_copied", "settings_id_clip", "settings_busy", "settings_not_saved", "settings_back",
            "settings_log_title", "settings_log_empty", "settings_log_off",
            "settings_public_key", "settings_public_key_copy", "settings_public_key_copied", "settings_public_key_clip",
            "settings_secure_sessions", "settings_saved_outgoing", "settings_saved_incoming",
            "settings_connection_settings", "settings_connection_settings_text",
        )
        val used = SettingsMsg.values().map { it.resource } + SettingsPlural.values().map { it.resource }
        assertEquals(emptySet<String>(), SettingsXmlTexts.ownStrings + SettingsXmlTexts.ownPlurals - used.toSet() - screenOnly)
    }
}
