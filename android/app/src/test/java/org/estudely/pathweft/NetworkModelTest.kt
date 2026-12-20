package org.estudely.pathweft

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.w3c.dom.Element
import java.io.File
import java.time.Instant
import java.time.ZoneId
import java.util.Locale
import javax.xml.parsers.DocumentBuilderFactory

/** The texts the screen really shows: read from `res/values/network.xml`, so a change there is seen here. */
internal object XmlTexts : NetworkTexts {
    private val strings = HashMap<String, String>()
    private val plurals = HashMap<String, Map<String, String>>()

    init {
        val root = DocumentBuilderFactory.newInstance().newDocumentBuilder().parse(File("src/main/res/values/network.xml")).documentElement
        for (index in 0 until root.childNodes.length) {
            val node = root.childNodes.item(index) as? Element ?: continue
            when (node.tagName) {
                "string" -> strings[node.getAttribute("name")] = node.textContent
                "plurals" -> plurals[node.getAttribute("name")] = (0 until node.childNodes.length)
                    .mapNotNull { node.childNodes.item(it) as? Element }.associate { it.getAttribute("quantity") to it.textContent }
            }
        }
    }

    fun has(name: String) = name in strings || name in plurals
    fun stringNames(): Set<String> = strings.keys
    fun pluralNames(): Set<String> = plurals.keys

    override fun text(id: Msg, vararg args: Any): String = String.format(Locale.ENGLISH, strings.getValue("network_" + id.name.lowercase()), *args)
    override fun plural(id: Plural, count: Int, vararg args: Any): String =
        String.format(Locale.ENGLISH, plurals.getValue("network_" + id.name.lowercase()).getValue(if (count == 1) "one" else "other"), *args)
}

class NetworkModelTest {
    private val zone = ZoneId.of("UTC")
    private fun ms(text: String) = Instant.parse(text).toEpochMilli()
    /** Wednesday 16 December 2026, 12:32. */
    private val now = ms("2026-12-16T12:32:00Z")
    private val since = ms("2026-12-16T09:12:00Z")
    private val times = NetworkTimes(zone, Locale.ENGLISH, is24Hour = true)

    private fun id(n: Int) = "%064x".format(n)
    private val anna = id(1)
    private val ravi = id(2)
    private val meera = id(3)
    private val jonas = id(4)
    private val contacts = listOf(Contact(anna, "Anna"), Contact(ravi, "Ravi"), Contact(meera, "Meera"), Contact(jonas, "Jonas"))

    private fun person(id: String, over: String? = null, hops: Pair<Int, Int>? = null, reached: Long? = null, waiting: Int = 0, looking: Boolean = false, transport: String? = null) =
        NetworkReply.Person(id, over?.let { NetworkReply.Path(it, hops?.first, hops?.second, transport) }, looking, reached, waiting)

    private fun reply(vararg people: NetworkReply.Person, lately: List<NetworkReply.Event> = emptyList(), findsPaths: Boolean = true,
                      relay: Boolean? = true, passedOn: Long? = 24, sinceMs: Long? = since) =
        NetworkReply(sinceMs, now, findsPaths, relay, passedOn, people.toList(), lately)

    private fun input(reply: NetworkReply?, running: Boolean = true, contacts: List<Contact>? = this.contacts, bluetooth: BluetoothInput = BluetoothInput(listening = true),
                      needs: Needs = Needs(), starting: Boolean = false, wifi: Boolean = false, unread: Int = 0, asking: Int = 0, relayOn: Boolean = true) =
        NetworkInput(running, starting, reply, contacts, relayOn, bluetooth, wifi, needs, unread, asking, now, times,
            internet = InternetModel())

    private fun screen(input: NetworkInput) = NetworkModel.build(input, XmlTexts)
    private inline fun <reified T : Item> NetworkScreen.all() = items.filterIsInstance<T>()
    private fun NetworkScreen.person(id: String) = all<Item.Person>().single { it.id == id }
    private fun NetworkScreen.bluetooth() = all<Item.Connection>().single { it.kind == Item.Connection.Kind.BLUETOOTH }
    private fun NetworkScreen.wifi() = all<Item.Connection>().single { it.kind == Item.Connection.Kind.WIFI }
    private fun NetworkScreen.names() = all<Item.Person>().map { it.name }

    // The line below the name.

    @Test fun internetConnectionReflectsEachSnapshot() {
        val base = input(reply())
        fun connection(state: String) = screen(base.copy(
            internet = InternetModel(JSONObject("""{"enabled":true,"state":"$state"}"""))
        )).all<Item.Connection>().single { it.kind == Item.Connection.Kind.INTERNET }
        assertEquals(Item.Connection.State.LIVE, connection("on").state)
        assertEquals(Item.Connection.State.BAD, connection("no_relay").state)
        assertEquals(Item.Connection.State.IDLE, connection("starting").state)
        assertFalse(screen(base).items.any { it.key == "internet" })
    }

    @Test fun internetIsNeverNearby() {
        val base = input(reply(person(anna), person(ravi, "lan")))
        assertFalse(screen(base).items.any { it.key == "internet" })
        val internet = InternetModel(JSONObject("""{"state":"on","enabled":true,"requests":2,"relay_changes":1,
            "contacts":[{"contact":"$anna","state":"active"},{"contact":"$ravi","state":"active"}]}"""))
        val shown = screen(base.copy(internet = internet, changedContact = anna, requestText = "2 internet requests are waiting"))
        assertEquals(Line.Away, shown.person(anna).line)
        assertTrue(shown.person(anna).description.contains("Internet relay"))
        assertFalse(shown.person(ravi).description.contains("Internet relay"))
        assertTrue(shown.items.any { it.key == "internet" })
        assertEquals(listOf("2 internet requests are waiting", "Anna moved to other relays"),
            shown.all<Item.Need>().map { it.text })
    }

    @Test fun statusOffAndStarting() {
        assertEquals("Off. Messages wait on this phone.", screen(input(null, running = false)).status)
        assertFalse(screen(input(null, running = false)).switchOn)
        val starting = screen(input(null, running = false, starting = true))
        assertEquals("Starting…", starting.status)
        assertTrue(starting.switchOn)
    }

    @Test fun statusOnCountsThePeopleInReach() {
        val shown = screen(input(reply(person(ravi, "bluetooth", 1 to 1), person(anna, "bluetooth", 2 to 2), person(meera), person(jonas))))
        assertEquals("On since 9:12. 2 of 4 people in reach.", shown.status)
        assertEquals(Tone.NORMAL, shown.tone)
        assertTrue(shown.switchOn)
    }

    @Test fun statusSaysSoWhenNobodyIsInReach() {
        val shown = screen(input(reply(person(ravi), person(anna))))
        assertEquals("On, but nobody is in reach", shown.status)
        assertEquals(Tone.ATTENTION, shown.tone)
    }

    @Test fun statusSaysLookingWhileTheFirstSearchesRun() {
        // Ten minutes without use and the node has no paths: for a few seconds nobody is in reach, and that is no warning.
        val shown = screen(input(reply(person(ravi, looking = true), person(anna, looking = true), person(meera), person(jonas))))
        assertEquals("On since 9:12. Looking for people…", shown.status)
        assertEquals(Tone.NORMAL, shown.tone)
        assertEquals("On. Looking for people…", screen(input(reply(person(ravi, looking = true), sinceMs = null))).status)
        // One search is still running: still no warning. When the last one ends, it is one.
        assertEquals(Tone.NORMAL, screen(input(reply(person(ravi), person(anna, looking = true)))).tone)
        assertEquals(Tone.ATTENTION, screen(input(reply(person(ravi), person(anna)))).tone)
        // Somebody in reach: the count, however many are still looked for.
        assertEquals("On since 9:12. 1 of 2 people in reach.",
            screen(input(reply(person(ravi, "bluetooth", 1 to 1), person(anna, looking = true)), contacts = contacts.take(2))).status)
    }

    @Test fun lookingIsNotNobodyInReachWhenThePersonAlreadyHasAPath() {
        // The flag counts only for those without a path.
        assertEquals(Tone.ATTENTION, screen(input(reply(person(ravi, "bluetooth", 1 to 1).copy(path = null, looking = false)))).tone)
    }

    @Test fun statusWithOnePersonAndWithoutAnyPeopleOrStart() {
        assertEquals("On since 9:12. 1 of 1 person in reach.",
            screen(input(reply(person(ravi, "lan", 1 to 1)), contacts = listOf(Contact(ravi, "Ravi")))).status)
        assertEquals("On since 9:12.", screen(input(reply(), contacts = emptyList())).status)
        assertEquals("On. 1 of 2 people in reach.",
            screen(input(reply(person(ravi, "lan", 1 to 1), person(anna), sinceMs = null))).status)
    }

    @Test fun statusBeforeTheFirstAnswerClaimsNothing() {
        val shown = screen(input(null))
        assertEquals("On.", shown.status)
        assertEquals(setOf("Looking…"), shown.all<Item.Person>().mapNotNull { it.looking }.toSet())
        assertTrue(shown.all<Item.Person>().all { it.text == null && it.line == Line.Away })
    }

    @Test fun twelveHourClock() {
        val screen = NetworkModel.build(input(reply()).copy(times = NetworkTimes(zone, Locale.US, is24Hour = false)), XmlTexts)
        assertTrue(screen.status, screen.status.startsWith("On since 9:12") && screen.status.contains("AM"))
    }

    // Bluetooth.

    @Test fun bluetoothShowsTheLinksInUse() {
        val row = screen(input(reply(), bluetooth = BluetoothInput(listening = true, links = 3))).bluetooth()
        assertEquals("Bluetooth", row.title)
        assertEquals("3 of 4 links in use", row.text)
        assertEquals(Item.Connection.State.LIVE, row.state)
        assertNull(row.button)
    }

    @Test fun bluetoothWithoutLinksLooksForDevices() {
        assertEquals("Looking for devices nearby", screen(input(reply())).bluetooth().text)
    }

    @Test fun bluetoothOnAndroid10And11CanOnlyBeFound() {
        val row = screen(input(reply(), bluetooth = BluetoothInput(listening = true, canLookForOthers = false))).bluetooth()
        assertEquals("Can be found, can’t look for others", row.text)
        assertEquals("2 of 4 links in use", screen(input(reply(),
            bluetooth = BluetoothInput(listening = true, canLookForOthers = false, links = 2))).bluetooth().text)
    }

    @Test fun bluetoothSwitchedOffInAndroidOffersToTurnItOn() {
        val row = screen(input(reply(), bluetooth = BluetoothInput(adapter = BluetoothInput.Adapter.OFF, wanted = true,
            error = "Bluetooth is off. Pathweft listens again when you turn it on."))).bluetooth()
        assertEquals("Bluetooth is off", row.title)
        assertEquals("Pathweft needs it to find devices nearby.", row.text)
        assertEquals(Offer("Turn on Bluetooth", Action.TURN_ON_BLUETOOTH), row.button)
        assertEquals(Item.Connection.State.BAD, row.state)
    }

    @Test fun bluetoothWithoutPermissionOffersAllow() {
        val row = screen(input(reply(), bluetooth = BluetoothInput(missingPermission = true))).bluetooth()
        assertEquals(Offer("Allow", Action.ALLOW_BLUETOOTH), row.button)
        assertEquals(Item.Connection.State.BAD, row.state)
    }

    @Test fun bluetoothThatListensButMayNotLookAsksForThePermissionToo() {
        val row = screen(input(reply(), bluetooth = BluetoothInput(listening = true, links = 1, lookingNeedsPermission = true))).bluetooth()
        assertEquals("1 of 4 links in use\nCan’t look for others without permission for Nearby devices.", row.text)
        assertEquals(Action.ALLOW_BLUETOOTH, row.button?.action)
    }

    @Test fun bluetoothShowsTheAppsOwnTextForOtherProblems() {
        val row = screen(input(reply(), bluetooth = BluetoothInput(error = "Bluetooth advertising is unavailable"))).bluetooth()
        assertEquals("Bluetooth advertising is unavailable", row.text)
        assertEquals(Item.Connection.State.BAD, row.state)
    }

    @Test fun bluetoothOtherStates() {
        assertEquals("Bluetooth links need Android 10 or later.", screen(input(reply(), bluetooth = BluetoothInput(tooOld = true))).bluetooth().text)
        assertEquals("This phone has no Bluetooth.", screen(input(reply(), bluetooth = BluetoothInput(adapter = BluetoothInput.Adapter.MISSING))).bluetooth().text)
        assertEquals("Starting…", screen(input(reply(), bluetooth = BluetoothInput(wanted = true))).bluetooth().text)
        val idle = screen(input(reply(), bluetooth = BluetoothInput())).bluetooth()
        assertEquals("Not in use", idle.text)
        assertEquals(Offer("Start Bluetooth", Action.START_BLUETOOTH), idle.button)
    }

    @Test fun bluetoothWithTheNetworkOffOffersNothing() {
        val row = screen(input(null, running = false, bluetooth = BluetoothInput(adapter = BluetoothInput.Adapter.OFF))).bluetooth()
        assertEquals("Off", row.text)
        assertNull(row.button)
        assertEquals(Item.Connection.State.IDLE, row.state)
    }

    // Wi-Fi.

    @Test fun wifiIsNotConnectedOrConnectedWithItsPeople() {
        val noDirect = "Direct Wi-Fi isn’t available on this phone."
        assertEquals("Not connected\n$noDirect", screen(input(reply())).wifi().text)
        val connected = screen(input(reply(person(ravi, "lan", 1 to 1), person(anna, "fixed")), wifi = true))
        assertEquals("Connected\n$noDirect", connected.wifi().text)
        assertEquals(Item.Connection.State.LIVE, connected.wifi().state)
        assertEquals("Direct · Same Wi-Fi", connected.person(ravi).text)
        assertEquals("Fixed route", connected.person(anna).text)
        // Somebody over a LAN link means that there is a connection, whatever else Android says.
        assertEquals("Connected\n$noDirect", screen(input(reply(person(ravi, "lan", 1 to 1)))).wifi().text)
    }

    @Test fun wifiSaysWhatTheNodeFoundThereByItself() {
        val noDirect = "Direct Wi-Fi isn’t available on this phone."
        fun withLan(lan: LanInput, running: Boolean = true, wifi: Boolean = true) =
            screen(input(reply(), running = running, wifi = wifi).copy(lan = lan)).wifi()
        val looking = withLan(LanInput(on = true))
        assertEquals("Looking for Pathweft devices on this Wi-Fi\n$noDirect", looking.text)
        assertEquals(Item.Connection.State.LIVE, looking.state)
        assertEquals("1 Pathweft device on this Wi-Fi\n$noDirect", withLan(LanInput(on = true, links = 1)).text)
        assertEquals("3 Pathweft devices on this Wi-Fi\n$noDirect", withLan(LanInput(on = true, links = 3)).text)
        // Router isolation hint when peers announce on this Wi-Fi but none connect.
        val blocked = withLan(LanInput(on = true, links = 0, unreachable = 2))
        assertEquals("Pathweft devices are on this Wi-Fi, but the router may not let them connect\n$noDirect", blocked.text)
        assertEquals(Item.Connection.State.BAD, blocked.state)
        // The node announces itself: there is a Wi-Fi, whatever the check of the interface says.
        assertEquals(Item.Connection.State.LIVE, withLan(LanInput(on = true), wifi = false).state)
        assertEquals("Connected\n$noDirect", withLan(LanInput()).text)
        assertEquals("Off", withLan(LanInput(on = true, links = 2), running = false).text)
    }

    @Test fun theWifiPartOfTheStatusIsRead() {
        val status = JSONObject("""{"discovery":{"lan":{"on":true,"links":2,"unreachable":3,"max_links":8}}}""")
        assertEquals(LanInput(on = true, links = 2, unreachable = 3), LanInput.parse(status))
        assertEquals(LanInput(), LanInput.parse(JSONObject("""{"discovery":{"enabled":false}}""")))
        assertEquals(LanInput(), LanInput.parse(null))
        assertEquals(LanInput(on = false, links = 0, unreachable = 0), LanInput.parse(JSONObject("""{"discovery":{"lan":{"links":-1,"unreachable":-2}}}""")))
    }

    @Test fun directWifiStatusAndAllWifiRowStatesRenderCleanly() {
        val parsedAware = WifiAwareInput.parse(JSONObject("""{"wifi_aware":{"supported":true,"too_old":false,"available":true,"missing_permission":false,"active":true,"links":2,"max_links":4,"error":null}}"""))
        assertEquals(WifiAwareInput(supported = true, tooOld = false, available = true, missingPermission = false, active = true, links = 2, maxLinks = 4, error = null), parsedAware)
        assertEquals(WifiAwareInput(), WifiAwareInput.parse(null))

        val parsedDirect = WifiDirectInput.parse(JSONObject("""{"wifi_direct":{"supported":true,"too_old":false,"available":true,"missing_permission":false,"blocked":true,"active":false,"links":1,"max_links":3,"role":"owner","window":true,"error":null}}"""))
        assertEquals(WifiDirectInput(supported = true, tooOld = false, available = true, missingPermission = false, blocked = true, active = false, links = 1, maxLinks = 3, role = "owner", window = true, error = null), parsedDirect)
        assertEquals(WifiDirectInput(), WifiDirectInput.parse(null))

        fun withDirect(
            wa: WifiAwareInput = WifiAwareInput(),
            wd: WifiDirectInput = WifiDirectInput(),
            lan: LanInput = LanInput(),
            wifi: Boolean = false,
            running: Boolean = true,
            reply: NetworkReply = reply(),
        ) = screen(input(reply, running = running, wifi = wifi).copy(lan = lan, wifiAware = wa, wifiDirect = wd)).wifi()

        val awareOnly = WifiAwareInput(supported = true, available = true, active = true)
        val p2pOnly = WifiDirectInput(supported = true, available = true, active = true)

        val lookingAware = withDirect(wa = awareOnly)
        assertEquals("Looking for Direct Wi-Fi devices nearby, using Wi-Fi Aware", lookingAware.text)
        assertEquals(Item.Connection.State.LIVE, lookingAware.state)
        assertNull(lookingAware.button)

        val lookingP2p = withDirect(wd = p2pOnly)
        assertEquals("Looking for Direct Wi-Fi devices nearby, using Wi-Fi Direct", lookingP2p.text)
        assertEquals(Item.Connection.State.LIVE, lookingP2p.state)

        val lookingBoth = withDirect(wa = awareOnly, wd = p2pOnly)
        assertEquals("Looking for Direct Wi-Fi devices nearby, using Wi-Fi Aware and Wi-Fi Direct", lookingBoth.text)
        assertEquals(Item.Connection.State.LIVE, lookingBoth.state)

        assertEquals("1 Direct Wi-Fi device nearby, over Wi-Fi Aware", withDirect(wa = awareOnly.copy(links = 1)).text)
        assertEquals("2 Direct Wi-Fi devices nearby, over Wi-Fi Aware", withDirect(wa = awareOnly.copy(links = 2)).text)
        assertEquals("1 Direct Wi-Fi device nearby, over Wi-Fi Direct", withDirect(wd = p2pOnly.copy(links = 1)).text)
        assertEquals("2 Direct Wi-Fi devices nearby, over Wi-Fi Direct", withDirect(wd = p2pOnly.copy(links = 2)).text)
        assertEquals("2 Direct Wi-Fi devices nearby, over Wi-Fi Aware and Wi-Fi Direct", withDirect(wa = awareOnly.copy(links = 1), wd = p2pOnly.copy(links = 1)).text)

        val blockedWithP2p = withDirect(wd = p2pOnly, lan = LanInput(on = true, links = 0, unreachable = 1), wifi = true)
        assertEquals("Pathweft devices are on this Wi-Fi, but the router may not let them connect\nLooking for Direct Wi-Fi devices nearby, using Wi-Fi Direct", blockedWithP2p.text)
        assertEquals(Item.Connection.State.LIVE, blockedWithP2p.state)

        val combined = withDirect(wa = awareOnly.copy(links = 2), wd = p2pOnly, lan = LanInput(on = true, links = 1), wifi = true)
        assertEquals("1 Pathweft device on this Wi-Fi\n2 Direct Wi-Fi devices nearby, over Wi-Fi Aware", combined.text)
        assertEquals(Item.Connection.State.LIVE, combined.state)

        val needsPerm = withDirect(wd = WifiDirectInput(supported = true, available = true, missingPermission = true))
        assertEquals("Direct Wi-Fi needs permission for Nearby devices.", needsPerm.text)
        assertEquals(Item.Connection.State.BAD, needsPerm.state)
        assertEquals(Offer("Allow", Action.ALLOW_NEARBY_WIFI), needsPerm.button)

        val tooOld = withDirect(wd = WifiDirectInput(supported = false, tooOld = true))
        assertEquals("Not connected\nDirect Wi-Fi needs Android 13 or later.", tooOld.text)
        assertEquals(Item.Connection.State.IDLE, tooOld.state)

        val directErr = withDirect(wd = WifiDirectInput(supported = true, active = true, error = "Wi-Fi Direct could not start."))
        assertEquals("Wi-Fi Direct could not start.", directErr.text)
        assertEquals(Item.Connection.State.BAD, directErr.state)

        val blockedWithAware = withDirect(wa = awareOnly, wd = WifiDirectInput(supported = true, blocked = true, active = true))
        assertEquals("Looking for Direct Wi-Fi devices nearby, using Wi-Fi Aware", blockedWithAware.text)
        assertEquals(Item.Connection.State.LIVE, blockedWithAware.state)

        // Dual-capable phone during a 30 s Direct window while Wi-Fi Aware is paused: shows Wi-Fi Direct cleanly.
        val pausedAwareForWindow = withDirect(
            wa = WifiAwareInput(supported = true, available = true, active = false, error = null),
            wd = WifiDirectInput(supported = true, available = true, active = true, window = true),
        )
        assertEquals("Looking for Direct Wi-Fi devices nearby, using Wi-Fi Direct", pausedAwareForWindow.text)
        assertEquals(Item.Connection.State.LIVE, pausedAwareForWindow.state)

        val linkedOverDirectWhileDual = withDirect(
            wa = WifiAwareInput(supported = true, available = true, active = false, error = null),
            wd = WifiDirectInput(supported = true, available = true, active = true, links = 1, role = "client"),
        )
        assertEquals("1 Direct Wi-Fi device nearby, over Wi-Fi Direct", linkedOverDirectWhileDual.text)
        assertEquals(Item.Connection.State.LIVE, linkedOverDirectWhileDual.state)

        val blockedP2pOnly = withDirect(wd = WifiDirectInput(supported = true, blocked = true, active = false))
        assertEquals("Not connected", blockedP2pOnly.text)
        assertEquals(Item.Connection.State.IDLE, blockedP2pOnly.state)

        val supportedButWifiOff = withDirect(wa = WifiAwareInput(supported = true), wd = WifiDirectInput(supported = true))
        assertEquals("Not connected", supportedButWifiOff.text)
        assertEquals(Item.Connection.State.IDLE, supportedButWifiOff.state)

        val off = withDirect(wa = awareOnly.copy(links = 1), running = false)
        assertEquals("Off", off.text)
        assertEquals(Item.Connection.State.IDLE, off.state)
        assertNull(off.button)

        val directPersonScreen = screen(input(reply(person(ravi, "direct_wifi", 1 to 1), person(jonas))))
        assertEquals(listOf("ravi"), directPersonScreen.all<Item.Person>().filter { it.line is Line.Branch }.map { it.name.lowercase() })
        assertEquals(listOf("bluetooth", "wifi", "person:$ravi", "map", "no-path"), directPersonScreen.items.take(5).map { it.key })
    }

    @Test fun mapLinkAndOptionalFields() {
        assertEquals("See the map", screen(input(reply())).all<Item.MapLink>().single().label)
        val parsed = NetworkReply.parse(JSONObject("""{"links":[null,{},{"key":"oops","over":"lan"},
            {"key":4,"over":"lan","neighbour":true,"same":null,"contact":"a"}],
            "people":[{"id":"a","path":{"link":4}},{"id":"b","path":{"link":false}}]}"""))
        assertEquals(NetworkReply.Link(4, "lan", neighbour = true, contact = "a"), parsed.links.single())
        assertEquals(4L, parsed.people.first().path?.link)
        assertNull(parsed.people.last().path?.link)
        assertTrue(NetworkReply.parse(JSONObject("""{"links":null}""")).links.isEmpty())
    }

    @Test fun peopleBranchOffBelowTheirConnection() {
        val shown = screen(input(reply(person(ravi, "bluetooth", 1 to 1), person(anna, "lan", 1 to 1), person(meera, "other", 1 to 1), person(jonas))))
        val order = shown.items.map { it.key }
        assertEquals(listOf("bluetooth", "person:$ravi", "wifi", "person:$anna", "other", "person:$meera", "map", "no-path"),
            order.take(8))
        assertEquals("Other connections", shown.all<Item.Connection>().last().title)
    }

    // Paths.

    private fun text(hops: Pair<Int, Int>?, over: String = "bluetooth", transport: String? = null) =
        NetworkModel.pathText(NetworkReply.Path(over, hops?.first, hops?.second, transport), XmlTexts)

    @Test fun pathTextsFollowTheHops() {
        assertEquals("Direct · Bluetooth", text(1 to 1))
        assertEquals("2 hops, through another device · Bluetooth", text(2 to 2))
        assertEquals("3 hops, through other devices · Bluetooth", text(3 to 3))
        assertEquals("7 hops, through other devices · Bluetooth", text(7 to 7))
        assertEquals("Through other devices · Bluetooth", text(2 to 4))
        assertEquals("Through other devices · Bluetooth", text(3 to 5))
        assertEquals("In reach · Bluetooth", text(1 to 3))
        assertEquals("In reach · Bluetooth", text(1 to 2))
        assertEquals("Fixed route", text(null, "fixed"))
    }

    @Test fun pathTextsWithMissingOrOddHops() {
        assertEquals("In reach · Bluetooth", text(null))
        assertEquals("In reach · Bluetooth", text(0 to 0))
        assertEquals("Direct · Same Wi-Fi", NetworkModel.pathText(NetworkReply.Path("lan", 1, null), XmlTexts))
        assertEquals("2 hops, through another device · Same Wi-Fi", NetworkModel.pathText(NetworkReply.Path("lan", 2, null), XmlTexts))
        // A most below the fewest is read as equal to it.
        assertEquals("4 hops, through other devices · Bluetooth", text(4 to 3))
    }

    @Test fun pathTextsNameEveryConnectionType() {
        assertEquals("Direct · Same Wi-Fi", text(1 to 1, "lan"))
        assertEquals("Direct · Wi-Fi Aware", text(1 to 1, "direct_wifi", "wifi_aware"))
        assertEquals("Direct · Wi-Fi Direct", text(1 to 1, "direct_wifi", "wifi_direct"))
        assertEquals("Direct · Direct Wi-Fi", text(1 to 1, "direct_wifi"))
        assertEquals("Direct · Bluetooth", text(1 to 1, "bluetooth"))
        assertEquals("In reach · Another connection", text(null, "other"))
    }

    @Test fun ringsAreDrawnOnlyForWhatIsCertain() {
        fun rings(hops: Pair<Int, Int>?) = screen(input(reply(person(ravi, "bluetooth", hops)), contacts = listOf(Contact(ravi, "Ravi"))))
            .person(ravi).line.let { (it as Line.Branch).rings }
        assertEquals(0, rings(1 to 1))
        assertEquals(1, rings(2 to 2))
        assertEquals(2, rings(3 to 3))
        assertEquals(3, rings(4 to 4))
        assertEquals(3, rings(9 to 9))
        assertEquals(1, rings(2 to 5))
        assertEquals(0, rings(1 to 4))
        assertEquals(0, rings(null))
    }

    @Test fun reachedPeopleAreOrderedByFewestHopsThenName() {
        val shown = screen(input(reply(person(jonas, "bluetooth", 2 to 2), person(anna, "bluetooth", 3 to 3), person(ravi, "bluetooth", 1 to 1),
            person(meera, "bluetooth", 2 to 2))))
        assertEquals(listOf("Ravi", "Jonas", "Meera", "Anna"), shown.names())
        val lines = shown.all<Item.Person>().map { it.line as Line.Branch }
        assertEquals(listOf(false, false, false, true), lines.map { it.last })
    }

    @Test fun peopleWithEqualHopsAndNamesKeepAStableOrder() {
        val a = id(10)
        val b = id(11)
        val shown = screen(input(reply(person(b, "bluetooth", 1 to 1), person(a, "bluetooth", 1 to 1)),
            contacts = listOf(Contact(a, "Sam"), Contact(b, "sam"))))
        assertEquals(listOf(a, b), shown.all<Item.Person>().map { it.id })
    }

    @Test fun aPersonWithoutNameShowsTheShortId() {
        val shown = screen(input(reply(person(ravi, "bluetooth", 1 to 1)), contacts = emptyList()))
        assertEquals(SavedMessages.shortId(ravi), shown.person(ravi).name)
        assertEquals(SavedMessages.shortId(ravi), screen(input(reply(person(ravi)), contacts = listOf(Contact(ravi, "  ")))).person(ravi).name)
    }

    // No path right now.

    @Test fun noPathRowsAreOrderedByWhenTheyWereLastReachedNewestFirst() {
        val shown = screen(input(reply(
            person(meera, reached = ms("2026-12-16T09:40:00Z")), person(jonas, reached = ms("2026-12-15T20:00:00Z")),
            person(anna, reached = ms("2026-12-16T12:31:00Z")), person(ravi))))
        assertEquals(listOf("Anna", "Meera", "Jonas", "Ravi"), shown.names())
        assertEquals("Last reached 12:31", shown.person(anna).text)
        assertEquals("Last reached 9:40", shown.person(meera).text)
        assertEquals("Last reached yesterday", shown.person(jonas).text)
        assertEquals("Not reached yet", shown.person(ravi).text)
        assertEquals("No path right now", shown.all<Item.Heading>().single { it.key == "no-path" }.text)
        assertTrue(shown.all<Item.Person>().all { it.line == Line.Away })
    }

    @Test fun lastReachedWithinAWeekIsTheWeekdayThenTheDate() {
        fun last(at: String) = screen(input(reply(person(ravi, reached = ms(at))), contacts = listOf(Contact(ravi, "Ravi")))).person(ravi).text
        assertEquals("Last reached Monday", last("2026-12-14T08:00:00Z"))
        assertEquals("Last reached Thursday", last("2026-12-10T23:59:00Z"))
        assertEquals("Last reached Dec 9, 2026", last("2026-12-09T10:00:00Z"))
        assertEquals("Last reached Nov 3, 2026", last("2026-11-03T10:00:00Z"))
        // The day counts by the clock of the owner, not by the hours between.
        assertEquals("Last reached yesterday", last("2026-12-15T23:59:00Z"))
        assertEquals("Last reached 0:01", last("2026-12-16T00:01:00Z"))
        // A clock that was set back must not break the line.
        assertEquals("Last reached 15:00", last("2026-12-16T15:00:00Z"))
        assertEquals("Last reached 10:00", last("2026-12-18T10:00:00Z"))
    }

    @Test fun theDayFollowsTheTimeZone() {
        val east = NetworkTimes(ZoneId.of("Asia/Kolkata"), Locale.ENGLISH, true)
        val given = input(reply(person(ravi, reached = ms("2026-12-15T20:00:00Z"))), contacts = listOf(Contact(ravi, "Ravi")))
        val shown = NetworkModel.build(given.copy(times = east), XmlTexts)
        // 20:00 UTC on the 15th is 01:30 on the 16th in India, where it is 18:02 now.
        assertEquals("Last reached 1:30", shown.person(ravi).text)
    }

    @Test fun lookingAndWaitingMessagesAreShownBelowTheTime() {
        val shown = screen(input(reply(person(jonas, reached = ms("2026-12-15T20:00:00Z"), waiting = 1, looking = true), person(anna, waiting = 2),
            person(meera, looking = true))))
        val jonasRow = shown.person(jonas)
        assertEquals("Looking…", jonasRow.looking)
        assertEquals("1 message waiting", jonasRow.waiting)
        assertEquals("2 messages waiting", shown.person(anna).waiting)
        assertNull(shown.person(anna).looking)
        assertNull(shown.person(meera).waiting)
        assertEquals("Jonas, no path right now. Last reached yesterday. Looking…. 1 message waiting", jonasRow.description.replace("..", "."))
    }

    @Test fun theNoteAboutWaitingMessagesIsShownOnlyWhenSomethingWaits() {
        val note = "Waiting messages go out by themselves as soon as there is a path."
        assertTrue(screen(input(reply(person(anna, waiting = 1)))).all<Item.Note>().any { it.text == note })
        assertFalse(screen(input(reply(person(anna)))).all<Item.Note>().any { it.text == note })
        // A message that waits for somebody with a path goes out at once; it is not a reason for the note.
        assertFalse(screen(input(reply(person(anna, "bluetooth", 1 to 1, waiting = 1)))).all<Item.Note>().any { it.text == note })
    }

    @Test fun noSectionWhenEverybodyIsInReach() {
        val shown = screen(input(reply(person(ravi, "bluetooth", 1 to 1)), contacts = listOf(Contact(ravi, "Ravi"))))
        assertTrue(shown.all<Item.Heading>().none { it.key == "no-path" })
    }

    @Test fun findingPathsSwitchedOffIsSaidUnderNoPathWithAWayToSettings() {
        val shown = screen(input(reply(person(anna), findsPaths = false)))
        val note = shown.all<Item.Note>().single { it.key == "finding-off" }
        assertEquals(Offer("Settings", Action.OPEN_SETTINGS), note.button)
        assertTrue(shown.items.indexOf(note) > shown.items.indexOfFirst { it.key == "no-path" })
        assertTrue(screen(input(reply(person(anna)))).all<Item.Note>().none { it.key == "finding-off" })
        // Everybody is in reach: nothing to say.
        assertTrue(screen(input(reply(person(ravi, "bluetooth", 1 to 1), findsPaths = false), contacts = listOf(Contact(ravi, "Ravi"))))
            .all<Item.Note>().none { it.key == "finding-off" })
    }

    // With the network off.

    @Test fun withTheNetworkOffTheContactsAreShownWithoutPathOrTimes() {
        val shown = screen(input(null, running = false))
        assertEquals(setOf(anna, ravi, meera, jonas), shown.all<Item.Person>().map { it.id }.toSet())
        assertTrue(shown.all<Item.Person>().all { it.line == Line.Away && it.text == null && it.looking == null && it.waiting == null })
        assertTrue(shown.items.any { it.key == "no-path" })
        assertTrue(shown.all<Item.Log>().isEmpty())
        assertEquals("Passes messages on while Pathweft is on.", shown.all<Item.Relay>().single().text)
        assertEquals("Off", shown.wifi().text)
    }

    @Test fun anAnswerThatArrivesAfterTheNetworkWasSwitchedOffIsNotShown() {
        val shown = screen(input(reply(person(ravi, "bluetooth", 1 to 1)), running = false))
        assertTrue(shown.all<Item.Person>().all { it.line == Line.Away })
    }

    // Nobody added, the buttons.

    @Test fun nobodyAddedYetShowsOneSentenceAndTheHighlightedButtons() {
        val shown = screen(input(reply(), contacts = emptyList()))
        assertEquals("Nobody added yet. Meet in person and scan each other’s card.", shown.all<Item.Note>().single { it.key == "nobody-added" }.text)
        assertTrue(shown.all<Item.Actions>().single().highlightFirst)
        assertTrue(shown.all<Item.Heading>().none { it.key == "no-path" })
    }

    @Test fun beforeTheContactsAreReadNobodyIsMissingYet() {
        val shown = screen(input(reply(person(ravi, "bluetooth", 1 to 1), person(anna)), contacts = null))
        assertTrue(shown.all<Item.Note>().none { it.key == "nobody-added" })
        assertFalse(shown.all<Item.Actions>().single().highlightFirst)
        assertTrue(shown.all<Item.Person>().isEmpty())
        assertEquals("On since 9:12.", shown.status)
        assertEquals(Tone.NORMAL, shown.tone)
        // The buttons are there all the same: a person can be added before the list is read.
        assertEquals(1, shown.all<Item.Actions>().size)
        // And without an answer from the node too, with the network off.
        val off = screen(input(null, running = false, contacts = null))
        assertTrue(off.all<Item.Note>().none { it.key == "nobody-added" })
        assertFalse(off.all<Item.Actions>().single().highlightFirst)
        assertTrue(off.items.none { it.key == "no-path" })
    }

    @Test fun withPeopleTheButtonsAreNotHighlighted() {
        val shown = screen(input(reply(person(anna))))
        assertFalse(shown.all<Item.Actions>().single().highlightFirst)
        assertTrue(shown.all<Item.Note>().none { it.key == "nobody-added" })
    }

    // Passing messages on.

    @Test fun relayShowsThePacketsSinceTheStart() {
        val on = screen(input(reply())).all<Item.Relay>().single()
        assertEquals("Pass messages on for others", on.title)
        assertEquals("24 packets since 9:12, all sealed", on.text)
        assertTrue(on.on)
        assertEquals("1 packet since 9:12, all sealed", screen(input(reply(passedOn = 1))).all<Item.Relay>().single().text)
        assertEquals("0 packets since 9:12, all sealed", screen(input(reply(passedOn = 0))).all<Item.Relay>().single().text)
        assertEquals("24 packets, all sealed", screen(input(reply(sinceMs = null))).all<Item.Relay>().single().text)
        assertEquals("0 packets, all sealed", screen(input(reply(passedOn = null))).all<Item.Relay>().single().text)
    }

    @Test fun relaySwitchedOff() {
        val off = screen(input(reply(relay = false))).all<Item.Relay>().single()
        assertFalse(off.on)
        assertEquals("Off. Messages for others are not passed on.", off.text)
        // The running node's answer counts, and when it has none, the saved setting.
        assertFalse(screen(input(null, running = false, relayOn = false)).all<Item.Relay>().single().on)
        assertTrue(screen(input(reply(relay = null), relayOn = true)).all<Item.Relay>().single().on)
        assertFalse(screen(input(reply(relay = null), relayOn = false)).all<Item.Relay>().single().on)
    }

    // Lately.

    private fun event(at: String, what: String, contact: String? = null, hops: Int? = null, count: Long? = null) =
        NetworkReply.Event(ms(at), what, contact, hops, count)

    @Test fun latelyShowsTheLastThreeThingsAPersonUnderstands() {
        val shown = screen(input(reply(lately = listOf(
            event("2026-12-16T12:31:00Z", "confirmed", anna), event("2026-12-16T12:30:00Z", "link_opened"),
            event("2026-12-16T12:29:00Z", "path_found", anna, hops = 2), event("2026-12-16T12:25:00Z", "link_closed"),
            event("2026-12-16T12:20:00Z", "passed_on", count = 3), event("2026-12-16T12:10:00Z", "path_lost", ravi)))))
        assertEquals(listOf("12:31" to "Anna’s device confirmed a message", "12:29" to "Found a path to Anna, 2 hops",
            "12:20" to "Passed on 3 packets"), shown.all<Item.Log>().map { it.time to it.text })
        assertEquals("Lately", shown.all<Item.Heading>().single { it.key == "lately" }.text)
    }

    @Test fun latelyTextsForEveryKindOfLine() {
        fun one(e: NetworkReply.Event) = screen(input(reply(lately = listOf(e)))).all<Item.Log>().singleOrNull()?.text
        assertEquals("Found a path to Ravi", one(event("2026-12-16T12:00:00Z", "path_found", ravi)))
        assertEquals("Found a path to Ravi, direct", one(event("2026-12-16T12:00:00Z", "path_found", ravi, hops = 1)))
        assertEquals("Found a path to Ravi, 3 hops", one(event("2026-12-16T12:00:00Z", "path_found", ravi, hops = 3)))
        assertEquals("Lost the path to Ravi", one(event("2026-12-16T12:00:00Z", "path_lost", ravi)))
        assertEquals("Passed on 1 packet", one(event("2026-12-16T12:00:00Z", "passed_on", count = 1)))
        // Lines without what they need, links, and kinds of the future say nothing.
        assertNull(one(event("2026-12-16T12:00:00Z", "passed_on")))
        assertNull(one(event("2026-12-16T12:00:00Z", "confirmed")))
        assertNull(one(event("2026-12-16T12:00:00Z", "link_opened")))
        assertNull(one(event("2026-12-16T12:00:00Z", "something_new", ravi)))
        // Somebody who is not among the contacts any more (blocked, removed) is not named.
        assertNull(one(event("2026-12-16T12:00:00Z", "confirmed", id(99))))
    }

    @Test fun latelyTakesTheThreeAfterLeavingOutLinesThatSayNothing() {
        val lines = listOf(event("2026-12-16T12:09:00Z", "link_opened")) + (1..5).map { event("2026-12-16T12:0$it:00Z", "path_lost", anna) }
        assertEquals(3, screen(input(reply(lately = lines))).all<Item.Log>().size)
    }

    @Test fun latelyShowsTheDayWhenItIsNotToday() {
        val shown = screen(input(reply(lately = listOf(event("2026-12-14T09:00:00Z", "confirmed", anna)))))
        assertEquals("14 Dec", shown.all<Item.Log>().single().time)
    }

    @Test fun everyRowOfLatelyKeepsTheRoomOfTheWidestTime() {
        val lines = listOf(event("2026-12-16T12:31:00Z", "confirmed", anna), event("2026-12-16T09:12:00Z", "path_lost", ravi), event("2026-12-16T10:30:00Z", "passed_on", count = 2))
        val twelve = NetworkModel.build(input(reply(lately = lines)).copy(times = NetworkTimes(zone, Locale.US, is24Hour = false)), XmlTexts)
        val widths = twelve.all<Item.Log>().map { it.timeWidth }.toSet()
        assertEquals(1, widths.size)
        assertEquals(3, twelve.all<Item.Log>().size)
        assertTrue(widths.single(), widths.single().length >= twelve.all<Item.Log>().maxOf { it.time.length })
        val twentyFour = screen(input(reply(lately = lines))).all<Item.Log>()
        assertEquals(1, twentyFour.map { it.timeWidth }.toSet().size)
        assertTrue(twentyFour.first().timeWidth.length >= 5)
        // Nothing depends on the lines shown: the same format gives the same width.
        assertEquals(twentyFour.first().timeWidth, screen(input(reply(lately = lines.take(1)))).all<Item.Log>().single().timeWidth)
    }

    @Test fun latelyIsHiddenWithoutLines() {
        assertTrue(screen(input(reply())).all<Item.Heading>().none { it.key == "lately" })
    }

    // What needs the owner.

    @Test fun whatNeedsTheOwnerGoesToTheTopWithOneButtonEach() {
        val shown = screen(input(reply(), needs = Needs(olderIdentity = true, localNetworkRefused = true, restartRequests = 2, invitations = 1)))
        val needs = shown.items.takeWhile { it is Item.Need }.filterIsInstance<Item.Need>()
        assertEquals(listOf(Action.OLDER_IDENTITY, Action.ALLOW_LOCAL_NETWORK, Action.ANSWER_RESTART, Action.REVIEW_INVITATIONS), needs.map { it.button.action })
        assertEquals("2 contacts ask to start a new secure session.", needs[2].text)
        assertEquals("1 group invitation waits for you.", needs[3].text)
        assertEquals(listOf("Review", "Allow", "Answer", "Review"), needs.map { it.button.label })
        assertEquals("A contact asks to start a new secure session.",
            screen(input(reply(), needs = Needs(restartRequests = 1))).all<Item.Need>().single().text)
        assertEquals("3 group invitations wait for you.", screen(input(reply(), needs = Needs(invitations = 3))).all<Item.Need>().single().text)
        assertTrue(screen(input(reply())).all<Item.Need>().isEmpty())
    }

    @Test fun aRefusedQuestionLeavesTheSwitchOffAndAWayToGoOn() {
        val shown = screen(input(null, running = false, needs = Needs(localNetworkRefused = true)))
        assertFalse(shown.switchOn)
        assertEquals(Action.ALLOW_LOCAL_NETWORK, shown.all<Item.Need>().single().button.action)
    }

    // Spoken descriptions and badges.

    @Test fun everyPersonIsOneSpokenThing() {
        val shown = screen(input(reply(person(ravi, "bluetooth", 1 to 1), person(anna, "bluetooth", 2 to 2), person(meera, reached = ms("2026-12-16T09:40:00Z")))))
        assertEquals("Ravi, in reach, Direct · Bluetooth", shown.person(ravi).description)
        assertEquals("Anna, in reach, 2 hops, through another device · Bluetooth", shown.person(anna).description)
        assertEquals("Meera, no path right now. Last reached 9:40", shown.person(meera).description)
        assertEquals("Write to Anna", shown.person(anna).writeDescription)
    }

    @Test fun badgesAndTheirDescriptions() {
        val shown = screen(input(reply(), unread = 2, asking = 1))
        assertEquals(2, shown.unreadChats)
        assertEquals(1, shown.appsAsking)
        assertEquals("Chats, 2 unread", shown.chatsDescription)
        assertEquals("Apps, 1 app asks for access", shown.appsDescription)
        val none = screen(input(reply()))
        assertEquals("Chats", none.chatsDescription)
        assertEquals("Apps", none.appsDescription)
    }

    // Many people and missing fields.

    @Test fun manyPeopleAreAllShownInOrder() {
        val many = (1..300).map { Contact(id(1000 + it), "Person %03d".format(it)) }
        val people = many.mapIndexed { index, contact ->
            when (index % 3) {
                0 -> person(contact.id, "bluetooth", (1 + index % 5) to (1 + index % 5))
                1 -> person(contact.id, "lan", 1 to 1)
                else -> person(contact.id, reached = now - index * 60_000L)
            }
        }
        val shown = screen(input(NetworkReply(since, now, true, true, 5, people, emptyList()), contacts = many))
        assertEquals(300, shown.all<Item.Person>().size)
        assertEquals(shown.items.size, shown.items.map { it.key }.toSet().size)
        val bluetooth = shown.all<Item.Person>().filter { (it.line as? Line.Branch) != null }.take(100)
        assertTrue(bluetooth.isNotEmpty())
        assertEquals("On since 9:12. 200 of 300 people in reach.", shown.status)
    }

    @Test fun parsingAnAnswerWithEveryFieldMissing() {
        val parsed = NetworkReply.parse(JSONObject("""{"people":[{"id":"a1"},{"id":"a2","path":{"over":"fixed"}},{"id":"a3","path":{"over":"bluetooth","hops":[2]}}]}"""))
        assertNull(parsed.sinceMs)
        assertNull(parsed.relay)
        assertNull(parsed.passedOn)
        assertTrue(parsed.findsPaths)
        assertEquals(listOf("a1", "a2", "a3"), parsed.people.map { it.id })
        assertNull(parsed.people[0].path)
        assertNull(parsed.people[1].path!!.fewest)
        assertEquals(2, parsed.people[2].path!!.fewest)
        assertNull(parsed.people[2].path!!.most)
        assertTrue(parsed.lately.isEmpty())
        assertTrue(NetworkReply.parse(JSONObject("{}")).people.isEmpty())
    }

    @Test fun parsingTheWholeAnswer() {
        val parsed = NetworkReply.parse(JSONObject("""{"since_ms":5,"now_ms":9,"finds_paths":false,"relay":false,"passed_on":24,
            "people":[{"id":"a","path":{"over":"lan","hops":[1,3],"since_ms":4},"looking":true,"reached_ms":7,"waiting":2},{"id":""},{"nothing":1},5],
            "lately":[{"at_ms":8,"what":"path_found","contact":"a","hops":2},{"at_ms":8},{"what":"passed_on"},{"at_ms":6,"what":"passed_on","count":3},"x"]}"""))
        assertEquals(5L, parsed.sinceMs)
        assertEquals(9L, parsed.nowMs)
        assertFalse(parsed.findsPaths)
        assertEquals(false, parsed.relay)
        assertEquals(24L, parsed.passedOn)
        val person = parsed.people.single()
        assertEquals(NetworkReply.Path("lan", 1, 3, sinceMs = 4), person.path)
        assertTrue(person.looking)
        assertEquals(7L, person.reachedMs)
        assertEquals(2, person.waiting)
        assertEquals(listOf("path_found", "passed_on"), parsed.lately.map { it.what })
        assertEquals(2, parsed.lately[0].hops)
        assertEquals(3L, parsed.lately[1].count)
    }

    @Test fun parsingNullFields() {
        val parsed = NetworkReply.parse(JSONObject("""{"since_ms":null,"relay":null,"people":[{"id":"a","reached_ms":null,"path":null}],
            "lately":[{"at_ms":1,"what":"path_found","contact":null,"hops":null}]}"""))
        assertNull(parsed.sinceMs)
        assertNull(parsed.relay)
        assertNull(parsed.people.single().reachedMs)
        assertNull(parsed.people.single().path)
        assertNull(parsed.lately.single().hops)
        assertNull(parsed.lately.single().contact)
    }

    @Test fun parsingReadsPathTransport() {
        val parsed = NetworkReply.parse(JSONObject("""{"people":[
            {"id":"a1","path":{"over":"direct_wifi","hops":[1,1],"transport":"wifi_aware"}},
            {"id":"a2","path":{"over":"direct_wifi","hops":[1,1],"transport":"wifi_direct"}},
            {"id":"a3","path":{"over":"direct_wifi","hops":[1,1],"transport":null}},
            {"id":"a4","path":{"over":"lan","hops":[1,1]}}
        ]}"""))
        assertEquals(NetworkReply.Path("direct_wifi", 1, 1, "wifi_aware"), parsed.people[0].path)
        assertEquals(NetworkReply.Path("direct_wifi", 1, 1, "wifi_direct"), parsed.people[1].path)
        assertEquals(NetworkReply.Path("direct_wifi", 1, 1, null), parsed.people[2].path)
        assertEquals(NetworkReply.Path("lan", 1, 1, null), parsed.people[3].path)
    }

    @Test fun parsingRejectsMalformedTimestampsAndPartialNullHops() {
        val parsed = NetworkReply.parse(JSONObject("""{
            "since_ms":"bad","now_ms":true,"passed_on":-5,
            "people":[{"id":"a","reached_ms":"nope","path":{"over":"lan","hops":[1,null],"since_ms":-1}},
                      {"id":"b","reached_ms":1.5,"path":{"over":"lan","hops":[2,2],"since_ms":true}},
                      {"id":"c","path":{"over":"lan","hops":[4294967297,4294967297]}},
                      {"id":"d","path":{"over":"lan","hops":[-1,256]}}],
            "lately":[{"at_ms":"bad","what":"confirmed"},{"at_ms":10,"what":"confirmed","count":false}]
        }"""))
        assertNull(parsed.sinceMs)
        assertNull(parsed.nowMs)
        assertNull(parsed.passedOn)
        assertNull(parsed.people[0].reachedMs)
        assertEquals(1, parsed.people[0].path?.fewest)
        assertNull(parsed.people[0].path?.most)
        assertNull(parsed.people[0].path?.sinceMs)
        assertNull(parsed.people[1].reachedMs)
        assertNull(parsed.people[1].path?.sinceMs)
        assertNull(parsed.people[2].path?.fewest)
        assertNull(parsed.people[2].path?.most)
        assertNull(parsed.people[3].path?.fewest)
        assertNull(parsed.people[3].path?.most)
        assertEquals(1, parsed.lately.size)
        assertNull(parsed.lately.single().count)
    }

    // The texts.

    @Test fun everyTextHasItsEntryInTheResources() {
        assertEquals("a text in the table for each id", Msg.values().toSet(), NETWORK_STRINGS.keys)
        assertEquals(Plural.values().toSet(), NETWORK_PLURALS.keys)
        val strings = R.string::class.java.fields.associate { it.getInt(null) to it.name }
        val plurals = R.plurals::class.java.fields.associate { it.getInt(null) to it.name }
        for ((id, resource) in NETWORK_STRINGS) assertEquals("network_" + id.name.lowercase(), strings[resource])
        for ((id, resource) in NETWORK_PLURALS) assertEquals("network_" + id.name.lowercase(), plurals[resource])
        for (id in Msg.values()) assertTrue(id.name, XmlTexts.has("network_" + id.name.lowercase()))
        for (id in Plural.values()) assertTrue(id.name, XmlTexts.has("network_" + id.name.lowercase()))
        // Nothing in the file is left without a use, except what the activity writes itself.
        val used = Msg.values().map { "network_" + it.name.lowercase() } + Plural.values().map { "network_" + it.name.lowercase() }
        assertEquals(setOf("network_app_name", "network_nav_network", "network_nav_settings"), XmlTexts.stringNames() + XmlTexts.pluralNames() - used.toSet())
    }

    @Test fun theListOfItemsHasUniqueKeys() {
        val shown = screen(input(reply(person(anna, "bluetooth", 1 to 1), person(ravi), person(meera, "lan", 1 to 1),
            lately = listOf(event("2026-12-16T12:00:00Z", "confirmed", anna), event("2026-12-16T12:00:00Z", "confirmed", anna))),
            needs = Needs(true, 1, 1, true)))
        val keys = shown.items.map { it.key }
        assertEquals(keys.size, keys.toSet().size)
    }
}
