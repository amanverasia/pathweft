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
                    "string" -> { strings[name] = node.textContent; if (file == "settings.xml") ownStrings += name }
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
    ) = SettingsInput(running, settings, status, startByItself, pending, ownId, blocked, "0.2.0")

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

    // As drawn.

    @Test fun theRowsOfThePictureInTheirOrderAndThenWhatGooglePlayAsksFor() {
        val shown = screen(input())
        assertEquals("Settings", shown.title)
        assertEquals(listOf("Start by itself", "Find paths by itself", "Protect every link", "Change keys as you write",
            "Internet chat", "Blocked people", "Mailbox", "Feeds", "Your ID", "Log, fixed routes and raw settings",
            "Show the guide", "Report a person or a problem", "Terms of use", "Privacy policy", "Open-source licences"),
            shown.items.mapNotNull { (it as? SettingsItem.Toggle)?.title ?: (it as? SettingsItem.InternetToggle)?.title ?: (it as? SettingsItem.Link)?.title })
        assertEquals(listOf("Also after the phone restarts", "Asks devices nearby for a way to your people",
            "Encrypts each hop. Devices without it are refused", "Experimental, not yet checked by outside experts"),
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

    @Test fun theNodeSwitchesAreOnUnlessTheSavedSettingsSayFalse() {
        val shown = screen(input())
        for (switch in SettingsSwitch.values()) assertTrue(switch.name, shown.toggle(switch).on)
        val off = JSONObject(defaults.toString()).put("discovery", false).put("protected_links", false).put("forward_secrecy", false)
        val saved = screen(input(settings = off, startByItself = false))
        for (switch in SettingsSwitch.values()) assertFalse(switch.name, saved.toggle(switch).on)
        // The same with the network off: the switches show what is saved, not what runs.
        assertFalse(screen(input(running = false, status = null, settings = off)).toggle(SettingsSwitch.FIND_PATHS).on)
    }

    @Test fun aChangeShowsAtOnceAndUntilTheSavedSettingsSayTheSame() {
        val wanted = input(pending = mapOf(SettingsSwitch.PROTECT_LINKS to false, SettingsSwitch.START_BY_ITSELF to false))
        assertFalse(screen(wanted).toggle(SettingsSwitch.PROTECT_LINKS).on)
        assertFalse(screen(wanted).toggle(SettingsSwitch.START_BY_ITSELF).on)
        assertTrue(screen(wanted).toggle(SettingsSwitch.FIND_PATHS).on)
        assertFalse("not saved yet", SettingsModel.settled(SettingsSwitch.PROTECT_LINKS, false, wanted))
        val saved = input(settings = JSONObject(defaults.toString()).put("protected_links", false))
        assertTrue(SettingsModel.settled(SettingsSwitch.PROTECT_LINKS, false, saved))
        assertTrue(SettingsModel.settled(SettingsSwitch.START_BY_ITSELF, false, input(startByItself = false)))
    }

    @Test fun eachSwitchNamesTheNodeSettingItChanges() {
        assertNull(SettingsSwitch.START_BY_ITSELF.nodeKey)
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
