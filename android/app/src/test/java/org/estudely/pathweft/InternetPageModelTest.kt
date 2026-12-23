package org.estudely.pathweft

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.w3c.dom.Element
import java.io.File
import javax.xml.parsers.DocumentBuilderFactory

/** The texts the internet page really shows: read from `res/values/internet.xml` and `settings.xml`. */
internal object InternetPageXmlTexts : InternetPageTexts {
    private val strings = HashMap<String, String>()

    init {
        for (file in listOf("internet.xml", "settings.xml")) {
            val root = DocumentBuilderFactory.newInstance().newDocumentBuilder()
                .parse(File("src/main/res/values/$file")).documentElement
            for (index in 0 until root.childNodes.length) {
                val node = root.childNodes.item(index) as? Element ?: continue
                if (node.tagName == "string") strings[node.getAttribute("name")] = node.textContent
            }
        }
    }

    fun has(name: String) = name in strings

    override fun text(id: InternetPageMsg): String = strings.getValue(id.resource)
}

class InternetPageModelTest {
    private fun relay(verdict: InternetMsg = InternetMsg.OPEN, host: String = "nos.lol") =
        InternetRelayInput(host, "wss://$host/", "Default · Works · checked just now", custom = false, verdict = verdict)

    private fun input(
        enabled: Boolean = true, state: String = "on", stateText: String = "On · 1 relay",
        attention: Boolean = false, needsEnrollment: Boolean = false,
        relays: List<InternetRelayInput> = listOf(relay()), advancedOpen: Boolean? = null,
    ) = InternetPageInput(enabled, state, stateText, attention, needsEnrollment,
        mobileData = false, customOnly = false, relays = relays, advancedOpen = advancedOpen)

    private fun items(input: InternetPageInput) = InternetPageModel.build(input, InternetPageXmlTexts)

    @Test fun rowsPerState() {
        // Off: the switch is off, the state line is plain, and Advanced stays closed.
        val off = items(input(enabled = false, state = "off", stateText = "Off"))
        val offSwitch = off.filterIsInstance<InternetPageItem.Switch>().single()
        assertFalse(offSwitch.on)
        assertEquals("Internet chat", offSwitch.title)
        assertEquals("When nobody is nearby, messages go through free relays on the internet.", offSwitch.text)
        assertEquals(InternetPageTone.SOFT, offSwitch.tone)
        assertFalse(off.any { it is InternetPageItem.SetupAgain })
        assertFalse(off.any { it is InternetPageItem.AdvancedHeader && it.expanded })

        // On: the state line is live, and the rows of the picture are there in order (Advanced's rows are built
        // too, and hidden by the page while it is closed).
        val on = items(input())
        assertEquals(listOf("switch", "relays_see", "mobile_data", "advanced", "relays_caption",
            "relay:wss://nos.lol/", "custom_only", "add_relay", "forget"), on.map { it.key })
        assertEquals(InternetPageTone.LIVE, on.filterIsInstance<InternetPageItem.Switch>().single().tone)
        assertEquals("What relays see", on.filterIsInstance<InternetPageItem.RelaysSee>().single().title)
        assertEquals("Relays pass on your sealed messages. They see your IP address, when you send or check, and how much. Never the text.",
            on.filterIsInstance<InternetPageItem.RelaysSee>().single().text)
        assertEquals("How it works", on.filterIsInstance<InternetPageItem.RelaysSee>().single().link)

        // Needs enrollment: the Set up again card is under the switch, in the attention colour.
        val missing = items(input(state = "needs_enrollment", attention = true, needsEnrollment = true))
        val again = missing.filterIsInstance<InternetPageItem.SetupAgain>().single()
        assertEquals("Set up again", again.button)
        assertEquals(InternetPageTone.ATTENTION, missing.filterIsInstance<InternetPageItem.Switch>().single().tone)
        assertEquals(1, missing.indexOf(again))

        // Waiting for a network that is blocked: attention colour, Advanced still closed.
        val blocked = items(input(state = "waiting_network", stateText = "Allow background data for Pathweft in Android settings.", attention = true))
        assertEquals(InternetPageTone.ATTENTION, blocked.filterIsInstance<InternetPageItem.Switch>().single().tone)
        assertFalse(blocked.filterIsInstance<InternetPageItem.AdvancedHeader>().single().expanded)
    }

    @Test fun advancedClosedOpenAndAttentionOpensIt() {
        // Closed by default: the header is collapsed (the page hides the rows below it without rebuilding).
        val closed = items(input())
        assertFalse(closed.filterIsInstance<InternetPageItem.AdvancedHeader>().single().expanded)
        assertTrue(closed.any { it is InternetPageItem.Relay && it.host == "nos.lol" })
        // Open: caption, one row per relay, only-relays, add, forget — in that order.
        val open = items(input(advancedOpen = true))
        assertEquals(listOf("switch", "relays_see", "mobile_data", "advanced", "relays_caption",
            "relay:wss://nos.lol/", "custom_only", "add_relay", "forget"), open.map { it.key })
        assertTrue(open.filterIsInstance<InternetPageItem.AdvancedHeader>().single().expanded)
        assertEquals("Relays, your own relay, forget setup", open.filterIsInstance<InternetPageItem.AdvancedHeader>().single().text)
        assertEquals("Forget internet setup", open.filterIsInstance<InternetPageItem.Forget>().single().title)
        // No relay at all, and a refused relay, open it by themselves.
        assertTrue(items(input(state = "no_relay", relays = emptyList()))
            .filterIsInstance<InternetPageItem.AdvancedHeader>().single().expanded)
        assertTrue(items(input(relays = listOf(relay(InternetMsg.REFUSED))))
            .filterIsInstance<InternetPageItem.AdvancedHeader>().single().expanded)
        // A checked-but-failed relay does not.
        assertFalse(items(input(relays = listOf(relay(InternetMsg.CHECK_FAILED))))
            .filterIsInstance<InternetPageItem.AdvancedHeader>().single().expanded)
        // The owner's closed choice wins over the attention signal, and an open choice stays open.
        assertFalse(items(input(state = "no_relay", relays = emptyList(), advancedOpen = false))
            .filterIsInstance<InternetPageItem.AdvancedHeader>().single().expanded)
        assertTrue(items(input(advancedOpen = true)).filterIsInstance<InternetPageItem.AdvancedHeader>().single().expanded)
    }

    @Test fun everyTextHasItsEntryInTheResources() {
        assertEquals("a text in the table for each id", InternetPageMsg.values().toSet(), INTERNET_PAGE_STRINGS.keys)
        val strings = R.string::class.java.fields.associate { it.getInt(null) to it.name }
        for ((id, resource) in INTERNET_PAGE_STRINGS) assertEquals(id.resource, strings[resource])
        for (id in InternetPageMsg.values()) assertTrue(id.resource, InternetPageXmlTexts.has(id.resource))
        // The renamed switch, and the one sentence of the full explanation that changed with it.
        assertEquals("Internet chat", InternetPageXmlTexts.text(InternetPageMsg.SWITCH_TITLE))
        assertEquals("Turn on internet chat?", InputStreamTexts.explain)
    }

    /** Not a text of the page: the sheet's title, read from the same file. */
    private object InputStreamTexts {
        val explain: String
        init {
            val root = DocumentBuilderFactory.newInstance().newDocumentBuilder()
                .parse(File("src/main/res/values/internet.xml")).documentElement
            var found = ""
            for (index in 0 until root.childNodes.length) {
                val node = root.childNodes.item(index) as? Element ?: continue
                if (node.tagName == "string" && node.getAttribute("name") == "internet_explain") found = node.textContent
            }
            explain = found
        }
    }
}
