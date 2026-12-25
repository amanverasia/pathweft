package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject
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
        for (file in listOf("settings.xml", "terms.xml", "about.xml", "guide.xml")) {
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

    private val id = "7aaabcb2c18c" + "0".repeat(52)
    private val defaults = JSONObject("""{"name":"Android","listen":"0.0.0.0:0","relay":true,"contacts":[],"routes":[]}""")

    private fun input(
        running: Boolean = true, settings: JSONObject = defaults, status: JSONObject? = status(), startByItself: Boolean = true,
        pending: Map<SettingsSwitch, Boolean> = emptyMap(), ownId: String = id, blocked: Int? = 0,
        keepRunning: KeepRunningState = KeepRunningState.ALLOWED,
    ) = SettingsInput(running, settings, status, startByItself, pending, ownId, blocked, "0.2.0", keepRunning = keepRunning)

    /** The node's status as it comes: every field is there, here only the ones the place reads. */
    private fun status(mailbox: JSONObject = JSONObject().put("configured", false), followed: Int? = 0): JSONObject =
        JSONObject().put("running", true).put("mailbox_client", mailbox)
            .put("feeds", if (followed == null) JSONObject().put("enabled", false) else JSONObject().put("enabled", true).put("followed", followed))

    private fun redeemed(labels: List<String>) = JSONObject().put("configured", true).put("redeemed", true)
        .put("relay", JSONObject().put("public_key", "ab".repeat(64)).put("address", "192.168.0.5:47001"))
        .put("relay_id", "cd".repeat(32)).put("labels", JSONArray(labels))

    private fun screen(input: SettingsInput) = SettingsModel.build(input, SettingsXmlTexts)
    private fun SettingsScreen.toggle(switch: SettingsSwitch) = items.filterIsInstance<SettingsItem.Toggle>().single { it.switch == switch }
    private fun SettingsScreen.link(target: SettingsTarget) = items.filterIsInstance<SettingsItem.Link>().single { it.target == target }
    private fun SettingsScreen.internet() = items.filterIsInstance<SettingsItem.InternetToggle>().single()
    private fun SettingsScreen.keepRunning() = items.filterIsInstance<SettingsItem.KeepRunning>().single()

    // As drawn.

    @Test fun theRowsOfThePictureInTheirOrderAndThenWhatGooglePlayAsksFor() {
        val shown = screen(input())
        assertEquals("Settings", shown.title)
        assertEquals(listOf("Start by itself", "Find paths by itself", "Protect every link", "Change keys as you write",
            "Show names in notifications", "Keep Pathweft running",
            "Internet chat", "Blocked people", "Mailbox", "Feeds", "Your ID", "Log, fixed routes and raw settings",
            "Show the guide", "Report a person or a problem", "Terms of use", "Privacy policy", "Open-source licences"),
            shown.items.mapNotNull { (it as? SettingsItem.Toggle)?.title ?: (it as? SettingsItem.KeepRunning)?.title ?: (it as? SettingsItem.InternetToggle)?.title ?: (it as? SettingsItem.Link)?.title })
        assertEquals(listOf("Also after the phone restarts", "Asks devices nearby for a way to your people",
            "Encrypts each hop. Devices without it are refused", "Experimental, not yet checked by outside experts",
            "Says who wrote, never what. You can then reply from the notification. Apps that may read your notifications, or a watch, see the names too."),
            shown.items.filterIsInstance<SettingsItem.Toggle>().map { it.text })
        assertEquals("None", shown.link(SettingsTarget.BLOCKED_PEOPLE).text)
        assertEquals("None. A relay can keep messages for you while you are away.", shown.link(SettingsTarget.MAILBOX).text)
        assertEquals("None", shown.link(SettingsTarget.FEEDS).text)
        assertEquals("7aaabcb2c18c… Tap to copy it", shown.link(SettingsTarget.YOUR_ID).text)
        assertEquals("For finding faults and for developers", shown.link(SettingsTarget.RAW).text)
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
        assertEquals("Internet chat, Off. For people far away. Opens internet settings.", off.description)
        for (state in listOf("Starting…", "On · 2 relays", "Paused while roaming", "Checking relays…")) {
            val row = screen(input().copy(internetText = state, internetOn = true)).internet()
            assertEquals(state, row.text)
            assertTrue(row.on)
            assertEquals("Internet chat, $state. Opens internet settings.", row.description)
        }
        // Attention (for example a blocked network) is carried on the row, for the attention colour.
        val attention = screen(input().copy(internetText = "Allow background data for Pathweft in Android settings.", internetOn = true, internetAttention = true)).internet()
        assertTrue(attention.attention)
        assertEquals("Internet chat", attention.title)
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
        // Order after the four switches: Show names in notifications (D-96), then Keep Pathweft running.
        assertEquals("after Show names in notifications", 5, row)
        assertEquals(SettingsSwitch.SHOW_NAMES, (shown.items[row - 1] as SettingsItem.Toggle).switch)
        assertEquals(SettingsSwitch.CHANGE_KEYS, (shown.items[row - 2] as SettingsItem.Toggle).switch)
        // With the delivery check row there, "Keep Pathweft running" still comes before it.
        val deliveryTexts = object : DeliveryCheckTexts {
            override fun text(id: DeliveryCheckMsg, vararg args: Any): String = when (id) {
                DeliveryCheckMsg.TITLE -> "Help test delivery"
                DeliveryCheckMsg.OFF -> "Off"
                else -> ""
            }
            override fun plural(id: DeliveryCheckPlural, count: Int, vararg args: Any): String = ""
        }
        TestingTelemetry.requiredForTest = false
        try {
            val withDelivery = screen(input().copy(
                deliveryCheck = DeliveryCheckStatus(available = true, on = false),
                deliveryCheckTexts = deliveryTexts,
            ))
            val keepAt = withDelivery.items.indexOf(withDelivery.keepRunning())
            val deliveryAt = withDelivery.items.indexOfFirst { it is SettingsItem.DeliveryCheckToggle }
            assertEquals(5, keepAt)
            assertTrue("the delivery check row follows", deliveryAt == keepAt + 1)
        } finally {
            TestingTelemetry.requiredForTest = null
        }
    }

    @Test fun theNodeSwitchesAreOnUnlessTheSavedSettingsSayFalse() {
        val shown = screen(input())
        for (switch in SettingsSwitch.values().filter { it != SettingsSwitch.SHOW_NAMES })
            assertTrue(switch.name, shown.toggle(switch).on)
        // "Show names in notifications" (D-96) is a plain app preference, off by default and after an update.
        assertFalse(shown.toggle(SettingsSwitch.SHOW_NAMES).on)
        assertTrue(screen(input().copy(showNames = true)).toggle(SettingsSwitch.SHOW_NAMES).on)
        val off = JSONObject(defaults.toString()).put("discovery", false).put("protected_links", false).put("forward_secrecy", false)
        val saved = screen(input(settings = off, startByItself = false))
        for (switch in SettingsSwitch.values().filter { it != SettingsSwitch.SHOW_NAMES })
            assertFalse(switch.name, saved.toggle(switch).on)
        // The same with the network off: the switches show what is saved, not what runs.
        assertFalse(screen(input(running = false, status = null, settings = off)).toggle(SettingsSwitch.FIND_PATHS).on)
    }

    @Test fun aChangeShowsAtOnceAndUntilTheSavedSettingsSayTheSame() {
        val wanted = input(pending = mapOf(SettingsSwitch.PROTECT_LINKS to false, SettingsSwitch.START_BY_ITSELF to false,
            SettingsSwitch.SHOW_NAMES to true))
        assertFalse(screen(wanted).toggle(SettingsSwitch.PROTECT_LINKS).on)
        assertFalse(screen(wanted).toggle(SettingsSwitch.START_BY_ITSELF).on)
        assertTrue(screen(wanted).toggle(SettingsSwitch.SHOW_NAMES).on)
        assertTrue(screen(wanted).toggle(SettingsSwitch.FIND_PATHS).on)
        assertFalse("not saved yet", SettingsModel.settled(SettingsSwitch.PROTECT_LINKS, false, wanted))
        assertFalse(SettingsModel.settled(SettingsSwitch.SHOW_NAMES, true, wanted))
        val saved = input(settings = JSONObject(defaults.toString()).put("protected_links", false))
        assertTrue(SettingsModel.settled(SettingsSwitch.PROTECT_LINKS, false, saved))
        assertTrue(SettingsModel.settled(SettingsSwitch.START_BY_ITSELF, false, input(startByItself = false)))
        assertTrue(SettingsModel.settled(SettingsSwitch.SHOW_NAMES, true, input().copy(showNames = true)))
        assertTrue(SettingsModel.settled(SettingsSwitch.SHOW_NAMES, false, input()))
    }

    @Test fun eachSwitchNamesTheNodeSettingItChanges() {
        assertNull(SettingsSwitch.START_BY_ITSELF.nodeKey)
        assertNull(SettingsSwitch.SHOW_NAMES.nodeKey)
        assertEquals("discovery", SettingsSwitch.FIND_PATHS.nodeKey)
        assertEquals("protected_links", SettingsSwitch.PROTECT_LINKS.nodeKey)
        assertEquals("forward_secrecy", SettingsSwitch.CHANGE_KEYS.nodeKey)
        for (switch in SettingsSwitch.values()) switch.nodeKey?.let { assertTrue(it, it in NodeSwitches.KEYS) }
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
        assertEquals("2 people", screen(input(running = false, status = null, blocked = 2)).link(SettingsTarget.BLOCKED_PEOPLE).text)
    }

    // The mailbox.

    @Test fun theMailboxSaysWhetherARelayKeepsMessagesAndWhetherAnybodyCanLeaveOne() {
        fun mailbox(input: SettingsInput) = screen(input).link(SettingsTarget.MAILBOX).text
        assertEquals("None. A relay can keep messages for you while you are away.", mailbox(input()))
        assertEquals("On. A relay keeps messages for you while you are away.", mailbox(input(status = status(redeemed(listOf("a1b2"))))))
        assertEquals("On, but nobody can leave messages there yet.", mailbox(input(status = status(redeemed(emptyList())))))
        val byHand = JSONObject().put("configured", true).put("redeemed", false)
        assertEquals("Set up in the raw settings.", mailbox(input(status = status(byHand))))
    }

    @Test fun withTheNetworkOffTheMailboxIsKnownOnlyWhenItWasSetUpByHand() {
        fun mailbox(input: SettingsInput) = screen(input).link(SettingsTarget.MAILBOX).text
        assertEquals("Shown when Pathweft is on.", mailbox(input(running = false, status = null)))
        val settings = JSONObject(defaults.toString()).put("mailbox_client", JSONObject().put("relay", JSONObject()))
        assertEquals("Set up in the raw settings.", mailbox(input(running = false, status = null, settings = settings)))
        // Running, but no status yet, or a status that failed: nothing is said yet.
        assertEquals("", mailbox(input(status = null)))
        assertEquals("", mailbox(input(status = JSONObject().put("running", true).put("error", "busy"))))
    }

    // The feeds.

    @Test fun feedsAreCountedFromTheNodesStatus() {
        fun feeds(input: SettingsInput) = screen(input).link(SettingsTarget.FEEDS).text
        assertEquals("None", feeds(input(status = status(followed = 0))))
        assertEquals("Following 1 feed", feeds(input(status = status(followed = 1))))
        assertEquals("Following 4 feeds", feeds(input(status = status(followed = 4))))
        assertEquals("a node without feeds follows none", "None", feeds(input(status = status(followed = null))))
        assertEquals("Shown when Pathweft is on.", feeds(input(running = false, status = null)))
        assertEquals("", feeds(input(status = null)))
    }

    // The ID.

    @Test fun theIdShowsItsStartAndIsSpokenWithoutTheDots() {
        val row = screen(input()).link(SettingsTarget.YOUR_ID)
        assertEquals("7aaabcb2c18c… Tap to copy it", row.text)
        assertEquals("Your ID, beginning 7aaabcb2c18c. Tap to copy it.", row.description)
        val unknown = screen(input(ownId = "")).link(SettingsTarget.YOUR_ID)
        assertEquals("Not known yet", unknown.text)
        assertEquals("Your ID, Not known yet", unknown.description)
    }

    // Spoken.

    @Test fun everyRowIsOneSpokenThing() {
        val shown = screen(input(blocked = 2))
        assertEquals("Keep Pathweft running, Android lets Pathweft keep running.", shown.keepRunning().description)
        assertEquals("Blocked people, 2 people", shown.link(SettingsTarget.BLOCKED_PEOPLE).description)
        assertEquals("Mailbox, None. A relay can keep messages for you while you are away.", shown.link(SettingsTarget.MAILBOX).description)
        assertEquals("Log, fixed routes and raw settings, For finding faults and for developers", shown.link(SettingsTarget.RAW).description)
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
        val screenOnly = setOf("settings_id_copied", "settings_id_clip", "settings_busy", "settings_not_saved", "settings_back",
            "settings_keys_off_title", "settings_keys_turn_off", "settings_keys_keep_on", "settings_log_title", "settings_log_empty",
            "settings_log_off")
        val used = SettingsMsg.values().map { it.resource } + SettingsPlural.values().map { it.resource }
        assertEquals(emptySet<String>(), SettingsXmlTexts.ownStrings + SettingsXmlTexts.ownPlurals - used.toSet() - screenOnly)
    }
}
