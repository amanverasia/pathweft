package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test
import org.w3c.dom.Element
import java.io.File
import java.time.ZoneId
import java.util.Locale
import javax.xml.parsers.DocumentBuilderFactory
import kotlin.math.hypot
import kotlin.math.max

class NetworkMapModelTest {
    private val xml = DocumentBuilderFactory.newInstance().newDocumentBuilder()
        .parse(File("src/main/res/values/network_map.xml")).documentElement
    private fun entries(tag: String) = xml.getElementsByTagName(tag).let { nodes ->
        (0 until nodes.length).map { nodes.item(it) as Element }.associateBy { it.getAttribute("name") }
    }
    private val strings = entries("string")
    private val plurals = entries("plurals")
    private val texts = object : MapTexts {
        override fun text(id: MapMsg, vararg args: Any) =
            String.format(Locale.ENGLISH, strings.getValue("network_map_" + id.name.lowercase()).textContent, *args)
        override fun plural(id: MapPlural, count: Int): String {
            val items = plurals.getValue("network_map_" + id.name.lowercase()).getElementsByTagName("item")
            return String.format(Locale.ENGLISH, items.item(if (count == 1) 0 else 1).textContent, count)
        }
    }

    private fun link(key: Long = 1, over: String = "lan", contact: String? = null, same: Long? = null,
        neighbour: Boolean = true) =
        NetworkReply.Link(key, over, neighbour = neighbour, contact = contact, same = same)

    private fun person(id: String, low: Int = 1, high: Int = low, key: Long? = 1, over: String = "lan",
        transport: String? = null, waiting: Int = 0, reachedMs: Long? = null) =
        NetworkReply.Person(id, NetworkReply.Path(over, low, high, transport, key), false, reachedMs, waiting)

    private fun away(id: String, waiting: Int = 0, looking: Boolean = false, reachedMs: Long? = null) =
        NetworkReply.Person(id, null, looking, reachedMs, waiting)

    private fun internetModel(active: List<String> = emptyList(), state: String = "on", enabled: Boolean = true,
        relaysInUse: Int = 0, reason: String? = null, degraded: Boolean = false): InternetModel {
        val contacts = JSONArray()
        active.forEach { id ->
            contacts.put(JSONObject().put("contact", id).put("state", "active").put("public_key", "key-$id"))
        }
        val relays = JSONArray()
        repeat(relaysInUse) { relays.put(JSONObject().put("in_use", true)) }
        val json = JSONObject().put("enabled", enabled).put("state", state).put("degraded", degraded)
            .put("contacts", contacts).put("relays", relays)
        reason?.let { json.put("network", JSONObject().put("reason", it)) }
        return InternetModel(json)
    }

    private fun screen(people: List<NetworkReply.Person>, links: List<NetworkReply.Link> = listOf(link()),
        internet: InternetModel = InternetModel(), contacts: List<Contact>? = null,
        internetText: String = "", bluetooth: BluetoothInput = BluetoothInput(),
        lan: LanInput = LanInput(on = true)): NetworkMapScreen =
        NetworkMapModel.build(NetworkInput(true, reply = NetworkReply(null, null, true, true, 3, people, emptyList(), links),
            contacts = contacts ?: people.map { Contact(it.id, it.id) }, nowMs = 1000, internet = internet,
            internetText = internetText, bluetooth = bluetooth, lan = lan,
            times = NetworkTimes(ZoneId.of("UTC"), Locale.ENGLISH, true)), texts, XmlTexts)

    private fun layout(screen: NetworkMapScreen, width: Float = 360f, height: Float = 640f, fs: Float = 1f,
        rtl: Boolean = false) = NetworkMapLayout.layout(screen.graph, width, height, fontScale = fs, rtl = rtl)

    private fun drawnPeople(layout: MapLayout) =
        layout.points.filter { it.node.contact != null && it.node.members.isEmpty() }

    private fun accounted(layout: MapLayout): Set<String> =
            drawnPeople(layout).map { it.node.id }.toSet() +
            layout.points.flatMap { it.node.members }.map { it.id }.toSet()

    private fun mixedScreen(): NetworkMapScreen {
        val near = listOf(
            person("Bea", over = "bluetooth", key = 10),
            person("Dev", key = 11),
            person("Eli", over = "direct_wifi", transport = "wifi_direct", key = 12),
            person("Sam", 2, key = 11),
        )
        val links = listOf(
            link(10, "bluetooth", contact = "Bea"), link(11, contact = "Dev"),
            link(12, "direct_wifi", contact = "Eli"),
        )
        val internet = internetModel(listOf("Mira", "Chen", "Dev"), relaysInUse = 3)
        val people = near + listOf(away("Mira"), away("Chen", waiting = 1))
        return screen(people, links, internet = internet)
    }

    @Test fun mixedPictureMatchesTheDesign() {
        val screen = mixedScreen()
        assertEquals("Near you 4 · Internet 2", screen.status)
        val nodes = screen.graph.nodes.associateBy { it.id }
        assertEquals("Bluetooth", nodes.getValue("Bea").caption)
        assertEquals("Same Wi-Fi", nodes.getValue("Dev").caption)
        assertTrue(nodes.getValue("Dev").alsoInternet)
        assertEquals("Wi-Fi, no router", nodes.getValue("Eli").caption)
        assertEquals("Dev", nodes.getValue("Sam").parent)
        assertEquals("2 hops, via Dev", nodes.getValue("Sam").caption)
        assertTrue(nodes.getValue("Sam").detail.startsWith("2 hops, through Dev’s phone."))
        assertTrue(nodes.getValue("Sam").detail.contains(
            "The first step is the same Wi-Fi. Your phone does not know how Dev’s phone reaches Sam."))
        assertEquals(listOf("2 hops, via Dev", "First step: same Wi-Fi"), nodes.getValue("Sam").listLines)
        assertEquals(listOf("Bluetooth", "Direct"), nodes.getValue("Bea").listLines)
        assertEquals(listOf("Same Wi-Fi", "Direct · also by internet"), nodes.getValue("Dev").listLines)
        assertEquals(listOf("Wi-Fi without a router", "Direct"), nodes.getValue("Eli").listLines)
        assertEquals("by internet", nodes.getValue("Mira").caption)
        assertEquals(listOf("By internet", "Not known if online"), nodes.getValue("Mira").listLines)
        assertEquals(1, nodes.getValue("Chen").waitingCount)
        assertTrue(nodes.getValue("Chen").listLines[1].contains("waiting"))
        val cloud = screen.graph.cloud!!
        assertEquals("Internet relays", cloud.title)
        assertEquals("3 in use", cloud.sub)
        assertFalse(cloud.off || cloud.dashed)
        val points = layout(screen).points
        val sam = points.single { it.node.id == "Sam" }
        val dev = points.single { it.node.id == "Dev" }
        assertEquals(dev.x, sam.x, 0.01f)
        assertTrue(sam.y > dev.y)
        val phone = points.first()
        assertTrue(points.single { it.node.id == "Mira" }.y < phone.y)
        assertTrue(points.single { it.node.id == "Dev" }.y > phone.y)
        // The cloud sits between the internet people and this phone.
        val cloudPoint = points.single { it.node.id == "internet" }
        assertTrue(cloudPoint.y < phone.y)
        assertTrue(points.single { it.node.id == "Mira" }.y < cloudPoint.y)
    }

    @Test fun layoutMatrixNoOverlapNobodyLost() {
        for (total in listOf(0, 1, 3, 12, 40)) {
            val nearCount = total / 2
            val internetCount = total - nearCount
            val near = (1..nearCount).map { person("Near%02d".format(it), key = 100L + it) }
            val links = (1..nearCount).map { link(100L + it, contact = "Near%02d".format(it)) }
            val internetIds = (1..internetCount).map { "Net%02d".format(it) }
            val people = near + internetIds.map { away(it) }
            val screen = screen(people, links, internet = internetModel(internetIds, relaysInUse = 2))
            val allIds = people.map { it.id }.toSet()
            for (width in listOf(320f, 360f, 600f)) for (fs in listOf(1f, 1.5f, 2f)) for (rtl in listOf(false, true)) {
                val result = layout(screen, width, 640f, fs, rtl)
                assertEquals("total=$total w=$width fs=$fs rtl=$rtl", allIds, accounted(result))
                assertTrue("drawn over 12: $total $width $fs", drawnPeople(result).size <= 12)
                for (point in result.points) {
                    val r = when (point.node.id) { "me" -> 33f; "internet" -> 34f; else -> 22f }
                    assertTrue("circle of ${point.node.id} outside $width at ${point.x}", point.x - r >= -0.01f && point.x + r <= width + 0.01f)
                }
                result.relayBox?.let { assertTrue("relay box outside $width", it.left >= -0.01f && it.right <= width + 0.01f) }
                val boxes = result.points.mapNotNull { it.label }
                boxes.forEachIndexed { i, box ->
                    assertTrue("$box outside $width", box.left >= -0.01f && box.right <= width + 0.01f)
                    boxes.drop(i + 1).forEach { other -> assertFalse("$box overlaps $other", box.overlaps(other)) }
                }
                // No label may cover another person's circle.
                for (point in result.points) {
                    val box = point.label ?: continue
                    for (other in result.points) {
                        if (other === point) continue
                        val r = when (other.node.id) {
                            "me" -> 33f
                            "internet" -> 34f
                            else -> 22f
                        }
                        val circle = Box(other.x - r, other.y - r, other.x + r, other.y + r)
                        assertFalse("label of ${point.node.id} covers ${other.node.id}", box.overlaps(circle))
                    }
                }
                val again = layout(screen, width, 640f, fs, rtl)
                assertEquals(result.points.map { it.node.id to (it.x to it.y) },
                    again.points.map { it.node.id to (it.x to it.y) })
            }
            // Right-to-left mirrors every point.
            val ltr = layout(screen, 360f, 640f, 1f, false)
            val rtlLayout = layout(screen, 360f, 640f, 1f, true)
            val byId = rtlLayout.points.associateBy { it.node.id }
            for (point in ltr.points) {
                assertEquals(360f - byId.getValue(point.node.id).x, point.x, 0.01f)
            }
        }
    }

    @Test fun stableOrderBetweenRefreshes() {
        val screen = mixedScreen()
        val first = layout(screen).points.filter { it.node.contact != null || it.node.members.isNotEmpty() }
            .map { it.node.id }
        // The same people in a shuffled answer keep their order: by way, then name; people behind someone last.
        val shuffled = screen(screen.graph.nodes.filter { it.contact != null }.reversed().map { node ->
            val original = listOf("Bea", "Dev", "Eli", "Sam", "Mira", "Chen").find { it == node.name }!!
            when (original) {
                "Bea" -> person("Bea", over = "bluetooth", key = 10)
                "Dev" -> person("Dev", key = 11)
                "Eli" -> person("Eli", over = "direct_wifi", transport = "wifi_direct", key = 12)
                "Sam" -> person("Sam", 2, key = 11)
                else -> away(node.id, waiting = node.waitingCount)
            }
        }, listOf(link(10, "bluetooth", contact = "Bea"), link(11, contact = "Dev"),
            link(12, "direct_wifi", contact = "Eli")),
            internet = internetModel(listOf("Mira", "Chen", "Dev"), relaysInUse = 3))
        val second = layout(shuffled).points.filter { it.node.contact != null || it.node.members.isNotEmpty() }
            .map { it.node.id }
        assertEquals(first, second)
        assertEquals(listOf("Bea", "Dev", "Eli", "Sam"), first.take(4))
    }

    @Test fun personDrawnOnceNearbyWins() {
        val screen = screen(listOf(person("Dev")), listOf(link(contact = "Dev")),
            internet = internetModel(listOf("Dev")))
        assertEquals("Near you 1 · Internet 0", screen.status)
        assertEquals(1, screen.graph.nodes.count { it.contact == "Dev" })
        val dev = screen.graph.nodes.single { it.id == "Dev" }
        assertTrue(dev.alsoInternet)
        assertEquals(MapPlace.DIRECT, dev.place)
        assertEquals(1, drawnPeople(layout(screen)).size)
    }

    @Test fun internetStatesNeverInReach() {
        val cases = listOf(
            Triple("off", false, null),
            Triple("waiting_network", true, "cellular"),
            Triple("no_relay", true, null),
            Triple("checking", true, null),
            Triple("starting", true, null),
            Triple("stopped", true, null),
        )
        for ((state, enabled, reason) in cases) {
            val waitingText = if (state == "waiting_network") "Mobile data is not used" else "State text $state"
            val screen = screen(listOf(away("Mira")), emptyList(),
                internet = internetModel(listOf("Mira"), state = state, enabled = enabled, reason = reason),
                internetText = waitingText)
            assertTrue(state, screen.graph.nodes.none { it.place == MapPlace.INTERNET })
            assertEquals(listOf("Mira"), screen.tray.map { it.name })
            assertTrue(layout(screen).points.none { it.node.id == "Mira" })
            val cloud = screen.graph.cloud!!
            assertTrue(cloud.dashed)
            if (!enabled || state == "off") {
                assertTrue(cloud.off)
                assertEquals("Internet chat is off", cloud.title)
            } else {
                assertFalse(cloud.off)
                assertEquals("Internet relays", cloud.title)
                assertEquals(waitingText, cloud.sub)
            }
        }
        val on = screen(listOf(away("Mira")), emptyList(),
            internet = internetModel(listOf("Mira"), relaysInUse = 2))
        assertFalse(on.graph.cloud!!.dashed)
        assertEquals("2 in use", on.graph.cloud!!.sub)
        assertEquals(1, on.graph.nodes.count { it.place == MapPlace.INTERNET })
    }

    @Test fun unknownDevicesOneLineForAllStrangerDevices() {
        // Bea is reached through an unnamed device, and two more stranger devices are linked:
        // one line counts all three, in the list (and, via unknownCount, in the picture).
        val links = listOf(link(1), link(2), link(3, "bluetooth"))
        val screen = screen(listOf(person("Bea", 2, key = 1)), links)
        assertEquals(3, screen.graph.unknownCount)
        assertTrue(screen.graph.nodes.none { it.name == "Nearby device" || it.id.startsWith("link:") })
        val bea = screen.graph.nodes.single { it.id == "Bea" }
        assertEquals(MapPlace.BEHIND, bea.place)
        assertNull(bea.parent)
        assertEquals("2 hops", bea.caption)
        assertEquals(1, bea.rings)
        assertTrue(screen.list.any { it.kind == MapListKind.UNKNOWN && it.title == "3 other Pathweft devices nearby" })
        assertNotNull(layout(screen).unknownLabel)
        assertNotNull(layout(screen, 320f, 640f, 2f, true).unknownLabel)
        // A device that is probably Ada's is drawn as Ada, so it is not counted as somebody else's as well.
        assertEquals(1, screen(listOf(person("Ada")), listOf(link(1), link(2))).graph.unknownCount)
        // A stranger device linked while Ada is direct still counts.
        val alone = screen(listOf(person("Ada")), listOf(link(contact = "Ada"), link(2)))
        assertEquals(1, alone.graph.unknownCount)
        assertTrue(alone.list.any { it.kind == MapListKind.UNKNOWN && it.title == "1 other Pathweft device nearby" })
        // No linked stranger devices: no line.
        val none = screen(listOf(person("Ada")), listOf(link(contact = "Ada")))
        assertEquals(0, none.graph.unknownCount)
        assertTrue(none.list.none { it.kind == MapListKind.UNKNOWN })
        assertNull(layout(none).unknownLabel)
    }

    @Test fun estimatedAndConfirmedDirectContacts() {
        val people = listOf(person("Ada").copy(waiting = 2))
        val estimate = screen(people).graph.nodes.single { it.id == "Ada" }
        assertTrue(estimate.dashed)
        assertEquals("Same Wi-Fi (est.)", estimate.caption)
        assertEquals(2, estimate.waitingCount)
        assertTrue(estimate.detail.contains("Direct (estimated)"))
        val direct = screen(people, listOf(link(contact = "Ada"))).graph.nodes.single { it.id == "Ada" }
        assertFalse(direct.dashed)
        assertEquals("Ada", direct.contact)
    }

    @Test fun estimatedParentIsProbably() {
        val screen = screen(listOf(person("Ada"), person("Sam", 2)), listOf(link()))
        val sam = screen.graph.nodes.single { it.id == "Sam" }
        assertEquals("Ada", sam.parent)
        assertEquals("2 hops, probably via Ada", sam.caption)
        assertTrue(sam.detail.startsWith("2 hops, probably through Ada’s phone."))
    }

    @Test fun foldOnlyWithEvidence() {
        val links = listOf(link(), link(2, same = 1), link(3, "bluetooth", same = 1))
        // No people are drawn for unknown links on their own: only the (off) internet cloud is there.
        assertTrue(screen(emptyList(), links).graph.nodes.all { it.id == "internet" })
        val merged = screen(listOf(person("Ada"), person("Bea", 2, key = 2)),
            links.map { it.copy(contact = "Ada") }).graph.nodes.filter { it.contact != null }
        assertEquals(2, merged.size)
        // The other way is named in her card, not hidden in a badge.
        assertTrue(merged.first().detail.contains("also Bluetooth"))
        assertEquals("Ada", merged.last().parent)
    }

    @Test fun unboundAndTray() {
        val awayPeople = listOf("Cy", "Bea", "Ada").map { away(it, waiting = 2, looking = true,
            reachedMs = if (it == "Bea") 100 else null) }
        val screen = screen(awayPeople, listOf(link().copy(neighbour = false)))
        assertTrue(screen.graph.nodes.none { it.contact != null })
        assertEquals(listOf("Bea", "Ada", "Cy"), screen.tray.map { it.name })
        assertTrue(screen.tray.all { it.waiting == "2 messages waiting" && it.looking == "Looking…" })
        assertTrue(screen.list.filter { it.kind == MapListKind.TRAY }.map { it.title } == listOf("Bea", "Ada", "Cy"))
        assertTrue(screen(emptyList(), emptyList(), contacts = emptyList()).addPerson)
    }

    /** Checks the rows of people behind [parents]: next to each other, below their parent, each with a line from them. */
    private fun assertBehind(result: MapLayout, parent: String, shown: List<String>, more: Set<String>) {
        val at = result.points.single { it.node.id == parent }
        val kids = result.points.filter { it.node.parent == parent }
        assertEquals(shown, kids.filter { it.node.members.isEmpty() }.map { it.node.id })
        assertEquals(more, kids.flatMap { it.node.members }.map { it.id }.toSet())
        assertEquals("one row", 1, kids.map { it.y }.distinct().size)
        assertTrue(kids.first().y > at.label!!.bottom + 22f)
        val cell = kids.map { it.x }.sorted().zipWithNext { a, b -> b - a }
        assertTrue("next to each other: $cell", cell.all { it > 100f && it < 170f && kotlin.math.abs(it - cell[0]) < 0.1f })
        assertTrue("below $parent", at.x in kids.minOf { it.x } - 0.1f..kids.maxOf { it.x } + 0.1f)
        for (kid in kids) {
            val line = result.lines.single { it.toId == kid.node.id }
            assertEquals(parent, line.fromId)
            assertEquals(at.x, line.pieces.first().from.x, 0.01f)
            assertEquals(at.label!!.bottom + 4f, line.pieces.first().from.y, 0.01f)
            assertEquals(kid.x, line.pieces.last().to.x, 0.01f)
        }
    }

    @Test fun peopleBehindOnePersonStandNextToEachOther() {
        fun kids(of: String, count: Int, key: Long) = (1..count).map { person("$of$it", 2, key = key) }
        val ada = listOf(person("Ada", key = 200L))
        val adaLink = listOf(link(200, contact = "Ada"))
        for (count in 1..3) for (rtl in listOf(false, true)) {
            val one = layout(screen(ada + kids("Kid", count, 200L), adaLink), 360f, 900f, rtl = rtl)
            assertBehind(one, "Ada", (1..count).map { "Kid$it" }, emptySet())
        }
        // Five behind one person: two and "+3" where three fit, three and "+2" where four fit.
        val five = screen(ada + kids("Kid", 5, 200L), adaLink)
        assertBehind(layout(five, 360f, 900f), "Ada", listOf("Kid1", "Kid2"), setOf("Kid3", "Kid4", "Kid5"))
        assertBehind(layout(five, 480f, 900f), "Ada", listOf("Kid1", "Kid2", "Kid3"), setOf("Kid4", "Kid5"))
        // Two people who both lead to others share the row; whoever has no free cell gets +N under their own parent.
        val both = screen(ada + person("Ben", key = 201L) + kids("KidA", 3, 200L) + kids("KidB", 5, 201L),
            adaLink + link(201, contact = "Ben"))
        val narrow = layout(both, 360f, 900f)
        assertEquals(10, accounted(narrow).size)
        assertBehind(narrow, "Ada", emptyList(), setOf("KidA1", "KidA2", "KidA3"))
        assertBehind(narrow, "Ben", emptyList(), setOf("KidB1", "KidB2", "KidB3", "KidB4", "KidB5"))
        val wide = layout(both, 480f, 900f)
        assertBehind(wide, "Ada", listOf("KidA1"), setOf("KidA2", "KidA3"))
        assertBehind(wide, "Ben", listOf("KidB1"), setOf("KidB2", "KidB3", "KidB4", "KidB5"))
        // The testers' normal case: Eli in the second row leaves the cells below and beside Fay to Sam and Tom.
        val six = layout(screen(listOf(person("Bea", over = "bluetooth", key = 10), person("Dev", key = 11),
            person("Eli", over = "direct_wifi", transport = "wifi_direct", key = 12), person("Fay", over = "bluetooth", key = 13),
            person("Sam", 2, key = 13), person("Tom", 2, key = 13)),
            listOf(link(10, "bluetooth", "Bea"), link(11, contact = "Dev"), link(12, "direct_wifi", "Eli"), link(13, "bluetooth", "Fay"))))
        assertBehind(six, "Fay", listOf("Sam", "Tom"), emptySet())
        assertEquals(6, drawnPeople(six).size)
    }

    @Test fun talkBackHearsTheWayOnce() {
        val nodes = mixedScreen().graph.nodes.associateBy { it.id }
        for ((id, way) in listOf("Bea" to "Bluetooth", "Dev" to "Same Wi-Fi", "Sam" to "2 hops", "Mira" to "By internet")) {
            val words = nodes.getValue(id).description
            assertEquals(words, 1, Regex(Regex.escape(way), RegexOption.IGNORE_CASE).findAll(words).count())
        }
    }

    @Test fun openGroupCardStaysWhileItsMembersAreThere() {
        val netIds = (1..20).map { "Net%02d".format(it) }
        fun graph(ids: List<String>) = screen(ids.map { away(it, waiting = 1) }, emptyList(),
            internet = internetModel(netIds, relaysInUse = 2)).graph
        val group = NetworkMapLayout.layout(graph(netIds), 360f, 640f).points.single { it.node.members.isNotEmpty() }.node
        val members = group.members.map { it.id }
        // The same answer again: the same card, although the group is not a node of the graph.
        assertEquals(group, NetworkMapModel.find(graph(netIds), group.id, members))
        val fewer = NetworkMapModel.find(graph(netIds - members.first()), group.id, members)!!
        assertEquals(members.drop(1), fewer.members.map { it.id })
        assertEquals("+${members.size - 1}", fewer.name)
        assertNull(NetworkMapModel.find(graph(netIds - members.toSet()), group.id, members))
        assertEquals("Net01", NetworkMapModel.find(graph(netIds), "Net01")?.id)
        assertEquals("me", NetworkMapModel.find(graph(netIds), "me")?.id)
    }

    @Test fun nobodyNearAndRelayTexts() {
        val both = screen(listOf(away("Mira")), emptyList(),
            internet = internetModel(listOf("Mira"), relaysInUse = 1),
            bluetooth = BluetoothInput(listening = true))
        assertEquals("Nobody nearby right now", both.graph.emptyTitle)
        assertEquals("Your phone keeps looking over Bluetooth and Wi-Fi.", both.graph.emptyBody)
        assertEquals("Relays do not tell who is online. Messages wait there until the other phone looks.",
            both.graph.relaySentence)
        assertTrue(both.list.any { it.kind == MapListKind.TEXT && both.graph.relaySentence in it.lines })
        // Bluetooth not listening (adapter on) and Wi-Fi looking: only Wi-Fi is named.
        val wifiOnly = screen(listOf(away("Mira")), emptyList(),
            bluetooth = BluetoothInput(listening = false))
        assertEquals("Your phone keeps looking over Wi-Fi.", wifiOnly.graph.emptyBody)
        // Bluetooth permission refused: not named even though the adapter is on.
        val refused = screen(listOf(away("Mira")), emptyList(),
            bluetooth = BluetoothInput(listening = true, missingPermission = true), lan = LanInput(on = true))
        assertEquals("Your phone keeps looking over Wi-Fi.", refused.graph.emptyBody)
        // Nothing looks: say so.
        val neither = screen(listOf(away("Mira")), emptyList(),
            bluetooth = BluetoothInput(adapter = BluetoothInput.Adapter.OFF), lan = LanInput())
        assertEquals("Your phone is not looking nearby right now.", neither.graph.emptyBody)
        // No answer yet: do not claim nobody is nearby.
        val noReply = NetworkMapModel.build(NetworkInput(true, reply = null,
            contacts = listOf(Contact("Mira", "Mira")), nowMs = 1000,
            internet = internetModel(listOf("Mira"), relaysInUse = 1),
            times = NetworkTimes(ZoneId.of("UTC"), Locale.ENGLISH, true)), texts, XmlTexts)
        assertNull(noReply.graph.emptyTitle)
        assertNull(noReply.graph.emptyBody)
        assertTrue("the list says nobody is near without an answer", noReply.list.none { "Nobody nearby" in it.title })
        val empty = screen(emptyList(), emptyList(), contacts = emptyList(),
            internet = internetModel(state = "off", enabled = false))
        assertEquals("Nobody added yet", empty.graph.emptyTitle)
        assertEquals("Meet in person and scan each other’s card, or send an internet invite.", empty.graph.emptyBody)
        assertEquals("Internet chat is off", empty.graph.cloud!!.title)
    }

    @Test fun listEqualsPicture() {
        val near = (1..15).map { person("Near%02d".format(it), key = 100L + it) }
        val links = (1..15).map { link(100L + it, contact = "Near%02d".format(it)) }
        val internetIds = (1..15).map { "Net%02d".format(it) }
        val screen = screen(near + internetIds.map { away(it) }, links,
            internet = internetModel(internetIds, relaysInUse = 1))
        val listIds = screen.list.filter { it.kind == MapListKind.PERSON }.map { it.node!!.id }
        val graphIds = screen.graph.nodes.filter { it.contact != null }.map { it.id }
        assertEquals(listOf("me") + graphIds, listIds)
        val result = layout(screen)
        assertEquals(graphIds.toSet(), accounted(result))
        assertTrue(drawnPeople(result).size <= 12)
        // Drawn people keep the list order, and each half that overflows has one +N circle.
        val drawnOrder = drawnPeople(result).map { it.node.id }
        assertEquals(drawnOrder, listIds.filter { it in drawnOrder.toSet() })
        assertEquals(2, result.points.count { it.node.members.isNotEmpty() })
        assertEquals("Near you 15 · Internet 15", screen.status)
        for (cluster in result.points.filter { it.node.members.isNotEmpty() }) {
            assertTrue(cluster.node.name.startsWith("+"))
            assertEquals(cluster.node.members.size,
                cluster.node.name.removePrefix("+").toInt())
        }
    }

    @Test fun fixedRoute() {
        val fixed = screen(listOf(person("Dee", over = "fixed")), emptyList()).graph.nodes.single { it.id == "Dee" }
        assertEquals(ConnectionLink.FIXED, fixed.sector)
        assertEquals("Fixed route", fixed.caption)
        assertFalse(fixed.dashed)
        assertEquals(0, fixed.rings)
    }

    @Test fun displayedCoordinatesAndClampedPanTrackTransforms() {
        val first = layout(screen(listOf(person("Ada")), listOf(link(contact = "Ada"))))
        val second = layout(screen(listOf(person("Ada"), person("Sam", 2)), listOf(link(contact = "Ada"))))
        val prev = first.points.associateBy { it.node.id }
        for (zoom in listOf(0.8f, 1f, 1.5f)) {
            val moved = NetworkMapLayout.onScreen(NetworkMapLayout.between(second, prev, 0.5f), zoom, 20f, -10f)
            for (p in moved.points) {
                // Anywhere inside the circle as it is drawn at this size, and at least 24 dp around its middle.
                val edge = max(24f, 22f * zoom) - 0.5f
                assertEquals(p.node, NetworkMapLayout.hitTest(moved, p.x, p.y, zoom))
                assertEquals(p.node, NetworkMapLayout.hitTest(moved, p.x + edge, p.y, zoom))
            }
            // Any circle can be brought to the middle of the screen, at every size, and nothing further.
            val still = NetworkMapLayout.onScreen(second, zoom, 0f, 0f)
            val outer = still.points.maxByOrNull { it.y }!!
            val pan = NetworkMapLayout.clampPan(second, 360f, 640f, zoom, 180f - outer.x, 320f - outer.y)
            assertEquals(180f - outer.x, pan.x, 0.01f)
            assertEquals(320f - outer.y, pan.y, 0.01f)
            val far = NetworkMapLayout.clampPan(second, 360f, 640f, zoom, -5000f, 5000f)
            assertTrue(far.x > -1000f && far.y < 1000f)
        }
        // On the way, the end of every line stays with its circle.
        val early = NetworkMapLayout.between(second, prev, 0.25f)
        for (line in early.lines) {
            val end = line.pieces.last().to
            val point = early.points.single { it.node.id == line.toId }
            assertEquals(point.x, end.x, 0.01f)
            assertTrue(kotlin.math.abs(kotlin.math.abs(point.y - end.y) - if (line.toId == "me") 33f else 22f) < 0.01f)
        }
    }

    @Test fun optionalFields() {
        assertTrue(NetworkReply.parse(JSONObject()).links.isEmpty())
        val parsed = NetworkReply.parse(JSONObject("""{"links":[{"key":2,"over":"direct_wifi","transport":"wifi_aware",
            "neighbour":true,"same":1,"contact":"Ada"}],"people":[{"id":"Ada","path":{"link":2,"since_ms":123}}]}"""))
        assertEquals(NetworkReply.Link(2, "direct_wifi", "wifi_aware", true, 1, "Ada"), parsed.links.single())
        assertEquals(2L, parsed.people.single().path?.link)
        assertEquals(123L, parsed.people.single().path?.sinceMs)
    }

    private fun lineScreen(direct: Int, behind: Int, unknown: Int, internet: Int): NetworkMapScreen {
        val ways = listOf("bluetooth" to null, "lan" to null, "direct_wifi" to "wifi_direct", "lan" to null)
        val directIds = (1..direct).map { "Dir%02d".format(it) }
        val people = mutableListOf<NetworkReply.Person>()
        val links = mutableListOf<NetworkReply.Link>()
        directIds.forEachIndexed { index, id ->
            val (over, transport) = ways[index % ways.size]
            people += person(id, key = 200L + index, over = over, transport = transport)
            links += link(200L + index, over, contact = id).copy(transport = transport)
        }
        if (direct > 0) {
            (1..behind).forEach { people += person("Behind%02d".format(it), 2, key = 200L) }
        }
        if (unknown > 0) {
            links += link(900)
            (1..unknown).forEach { people += person("Unk%02d".format(it), 2, key = 900) }
        }
        val netIds = (1..internet).map { "Net%02d".format(it) }
        people += netIds.map { away(it) }
        val contacts = people.map { Contact(it.id, it.id) }
        return screen(people, links, internet = internetModel(netIds, relaysInUse = 2), contacts = contacts)
    }

    /** The way of a line as the view draws it, rounded corners included, at most about 1.5 dp from point to point. */
    private fun way(line: MapLine): List<MapPos> = line.pieces.flatMap { piece -> (0..60).map { piece.point(it / 60f) } }

    private fun distance(p: MapPos, a: MapPos, b: MapPos): Float {
        val dx = b.x - a.x
        val dy = b.y - a.y
        val len = dx * dx + dy * dy
        val t = if (len == 0f) 0f else (((p.x - a.x) * dx + (p.y - a.y) * dy) / len).coerceIn(0f, 1f)
        return hypot(p.x - a.x - dx * t, p.y - a.y - dy * t)
    }

    private fun distance(p: MapPos, box: Box) =
        hypot(p.x - p.x.coerceIn(box.left, box.right), p.y - p.y.coerceIn(box.top, box.bottom))

    private fun assertLinesClean(result: MapLayout, label: String) {
        // One example of each kind of fault, so that one does not hide the others.
        val fails = linkedMapOf<String, String>()
        fun fail(kind: String, what: String) { fails.getOrPut(kind) { "$label: $kind: $what" } }
        val circles = result.points.filter { it.node.id != "internet" }
            .map { Triple(it.node.id, MapPos(it.x, it.y), if (it.node.id == "me") 33f else 22f) }
        val cloud = result.points.find { it.node.id == "internet" }
        // Every text, the line's own person included. +N has no text below it.
        val texts = result.points.filter { it.node.members.isEmpty() }.mapNotNull { p -> p.label?.let { p.node.id to it } } +
            listOfNotNull(result.internetLabel?.let { "Through the internet" to it.box }, result.nearLabel?.let { "Near you" to it.box },
                result.unknownLabel?.let { "other devices" to it.box }, result.cloudText?.let { "the cloud's text" to it })
        texts.forEachIndexed { i, (a, box) ->
            for ((b, other) in texts.drop(i + 1)) if (box.overlaps(other)) fail("text on text", "$a and $b")
            for ((id, c, r) in circles) if (distance(c, box) < r) fail("text on circle", "$a on $id")
        }
        val ways = result.lines.map { it to way(it) }
        for (point in result.points.drop(1)) if (result.lines.count { it.toId == point.node.id } != (if (point.node.id == "internet") 0 else 1))
            fail("lines per person", point.node.id)
        for ((line, way) in ways) {
            val to = line.toId
            for (s in way) {
                for ((id, c, r) in circles) if (hypot(s.x - c.x, s.y - c.y) < r - 0.5f) fail("line in circle", "$to in $id at $s")
                // The cloud is a circle of 24 pulled 10 to each side.
                if (cloud != null && hypot(s.x - cloud.x - (s.x - cloud.x).coerceIn(-10f, 10f), s.y - cloud.y) < 23.5f)
                    fail("line in cloud", "$to at $s")
                for ((id, box) in texts) if (distance(s, box) < 2f) fail("line on text", "$to on $id at $s")
                for ((other, _) in ways) {
                    if (other === line) continue
                    other.sign?.let { if (hypot(s.x - it.x, s.y - it.y) < 15f) fail("line on sign", "$to on that of ${other.toId}") }
                    for (ring in other.rings) if (hypot(s.x - ring.x, s.y - ring.y) < 8f) fail("line on ring", "$to on that of ${other.toId}")
                }
            }
            // A line has no corner: each piece goes on in the direction in which the one before ended.
            for ((a, b) in line.pieces.zipWithNext()) {
                val inX = a.to.x - a.c2.x; val inY = a.to.y - a.c2.y
                val outX = b.c1.x - b.from.x; val outY = b.c1.y - b.from.y
                val turn = (inX * outX + inY * outY) / (hypot(inX, inY) * hypot(outX, outY))
                if (a.to != b.from || turn < 0.999f) fail("corner", "$to at ${a.to}")
            }
            if (line.pieces.any { piece -> piece.from.x != piece.to.x && piece.from.y != piece.to.y &&
                    kotlin.math.abs(piece.to.x - piece.from.x) < 9f }) fail("tight corner", to)
            for ((name, spot, r) in listOfNotNull(line.sign?.let { Triple("sign", it, 14f) }) + line.rings.map { Triple("ring", it, 7f) }) {
                if (way.zipWithNext().minOf { (p, q) -> distance(spot, p, q) } > 0.5f) fail("$name off its line", to)
                for ((id, c, radius) in circles) if (hypot(spot.x - c.x, spot.y - c.y) < radius + r) fail("$name on circle", "$to on $id")
                for ((id, box) in texts) if (distance(spot, box) < r) fail("$name on text", "$to on $id")
            }
            val spots = listOfNotNull(line.sign?.let { it to 14f }) + line.rings.map { it to 7f }
            spots.forEachIndexed { i, (a, ra) -> for ((b, rb) in spots.drop(i + 1))
                if (hypot(a.x - b.x, a.y - b.y) < ra + rb) fail("sign or ring on ring", "$to $spots") }
        }
        val signs = result.lines.mapNotNull { it.sign }
        signs.forEachIndexed { i, a -> for (b in signs.drop(i + 1)) if (hypot(a.x - b.x, a.y - b.y) < 28f) fail("sign on sign", "$a $b") }
        // Two lines from one circle may run on one another up to where they part, and never meet again. Others never meet.
        for ((a, wayA) in ways) for ((b, wayB) in ways) {
            if (a === b) continue
            val segments = wayB.zipWithNext()
            var parted = a.fromId != b.fromId
            for (s in wayA) {
                val d = segments.minOf { (p, q) -> distance(s, p, q) }
                if (d > 6f) parted = true
                if (parted && d < 4f) { fail("lines meet", "${a.toId} and ${b.toId} at $s"); break }
            }
        }
        assertTrue(fails.values.joinToString("\n"), fails.isEmpty())
    }

    @Test fun linesThatShareAGapAreOneLineUpToTheSplit() {
        // Four and five in the second row share the gap between the first two columns, near and by internet.
        val result = layout(lineScreen(5, 0, 0, 5), 360f, 900f)
        for ((a, b) in listOf("Dir04" to "Dir05", "Net04" to "Net05")) {
            // Dir04 and Dir05 by the order of ways: the two people of the second row.
            val row = result.points.filter { it.node.contact != null && it.node.id.startsWith(a.take(3)) }
                .groupBy { it.y }.values.single { it.size == 2 }.map { p -> result.lines.single { it.toId == p.node.id } }
            val (one, two) = row
            assertEquals("$a $b", one.pieces.take(2), two.pieces.take(2))
            assertNotEquals(one.pieces[2], two.pieces[2])
        }
    }

    @Test fun signOfTheWayStandsInTheMiddleOfItsLine() {
        val result = layout(mixedScreen())
        val phone = result.points.first()
        val dev = result.points.single { it.node.id == "Dev" }
        // The approved picture: 64 dp between the circles below one another.
        assertEquals(64f, dev.y - 22f - (phone.y + 33f), 0.01f)
        assertEquals((dev.y - 22f + phone.y + 33f) / 2f, result.lines.single { it.toId == "Dev" }.sign!!.y, 0.01f)
    }

    @Test fun linesTouchNothingOfAnyoneElse() {
        val cases = listOf(
            intArrayOf(1, 0, 0, 0), intArrayOf(2, 0, 0, 1), intArrayOf(3, 0, 0, 1),
            intArrayOf(3, 1, 0, 1), intArrayOf(4, 1, 0, 1), intArrayOf(4, 2, 0, 1),
            intArrayOf(6, 2, 1, 3), intArrayOf(16, 3, 1, 20),
            intArrayOf(1, 5, 0, 5), intArrayOf(2, 3, 2, 7), intArrayOf(5, 5, 0, 8), intArrayOf(0, 0, 3, 0), intArrayOf(8, 4, 0, 4),
        )
        for ((index, case) in cases.withIndex()) {
            val screen = lineScreen(case[0], case[1], case[2], case[3])
            for (width in listOf(320f, 360f, 411f, 600f, 840f)) for (fs in listOf(1f, 1.3f, 1.5f, 2f)) for (rtl in listOf(false, true)) {
                assertLinesClean(layout(screen, width, 1400f, fs, rtl),
                    "case$index ${case.toList()} w=$width fs=$fs rtl=$rtl")
            }
        }
        // Unnamed phones in between, one to three, on people in the first and the second row and behind somebody.
        val people = (1..6).map { person("Dir$it", key = 200L + it) } + (1..3).map { person("Far$it", it + 2, key = 201L) } +
            (1..3).map { person("Unk$it", it + 1, key = 900L + it) }
        val links = (1..6).map { link(200L + it, contact = "Dir$it") } + (1..3).map { link(900L + it) }
        for (some in listOf(people, people.drop(5), people.filter { it.id.startsWith("Unk") }, people.take(1) + people.drop(6)))
            for (width in listOf(320f, 360f, 480f)) for (fs in listOf(1f, 2f))
                assertLinesClean(layout(screen(some, links), width, 1400f, fs), "rings ${some.map { it.id }} w=$width fs=$fs")
    }

    @Test fun connectingStandsInTheHeaderUntilTheFirstAnswer() {
        fun status(reply: NetworkReply?, contacts: List<Contact>?) = NetworkMapModel.build(NetworkInput(true, reply = reply,
            contacts = contacts, nowMs = 1000, internet = InternetModel(), times = NetworkTimes(ZoneId.of("UTC"), Locale.ENGLISH, true)), texts, XmlTexts).status
        assertEquals("Connecting…", status(null, null))
        assertEquals("Connecting…", status(null, listOf(Contact("Mira", "Mira"))))
        assertEquals("On.", status(null, emptyList()))
        // A stranger's linked phone is an answer too.
        assertEquals("Near you 0 · Internet 0", screen(listOf(away("Mira")), listOf(link(7))).status)
    }

    @Test fun aPersonWhoMovesToTheOtherHalfGetsANewRow() {
        val internet = internetModel(listOf("Dev", "Mira"), relaysInUse = 1)
        fun rows(dev: NetworkReply.Person) =
            screen(listOf(dev, away("Mira"), away("Lea")), listOf(link(contact = "Dev")), internet = internet).list
        val near = rows(person("Dev"))
        val away = rows(away("Dev"))
        for (rows in listOf(near, away)) assertEquals(rows.size, rows.map { it.key }.toSet().size)
        fun key(rows: List<MapListRow>, id: String) = rows.single { it.node?.id == id }.key
        assertNotEquals(key(near, "Dev"), key(away, "Dev"))
        assertEquals(key(near, "Mira"), key(away, "Mira"))
    }

    @Test fun lowScreensAndLargeTextStartWithTheList() {
        assertFalse(NetworkMapModel.startsWithList(false, 1f, 914))
        assertFalse(NetworkMapModel.startsWithList(false, 1.3f, 480))
        assertTrue(NetworkMapModel.startsWithList(false, 1f, 411))
        assertTrue(NetworkMapModel.startsWithList(false, 1.5f, 914))
        assertTrue(NetworkMapModel.startsWithList(true, 1f, 914))
    }

    @Test fun ownPathNamesTheWayOthersAreAlsoNamed() {
        // Ada is reached directly over Bluetooth (her own path), and also has a same-Wi-Fi link:
        // sign, caption and list name her own way; the other way is named as also.
        val links = listOf(link(1, contact = "Ada"), link(3, "bluetooth", contact = "Ada"))
        val ada = screen(listOf(person("Ada", over = "bluetooth", key = 3)), links)
            .graph.nodes.single { it.id == "Ada" }
        assertEquals(ConnectionLink.BLUETOOTH, ada.sector)
        assertEquals("Bluetooth", ada.caption)
        assertEquals("Bluetooth", ada.listLines[0])
        assertTrue(ada.detail.contains("also Same Wi-Fi"))
        assertTrue(ada.listLines.any { it.contains("also Same Wi-Fi") })
    }

    @Test fun estimatedPeopleAreDashed() {
        val links = listOf(link())
        val ada = screen(listOf(person("Ada")), links).graph.nodes.single { it.id == "Ada" }
        assertTrue(ada.dashed)
        val sam = screen(listOf(person("Ada"), person("Sam", 2)), links)
            .graph.nodes.single { it.id == "Sam" }
        assertEquals("Ada", sam.parent)
        assertTrue(sam.dashed)
        val confirmed = screen(listOf(person("Ada")), listOf(link(contact = "Ada")))
            .graph.nodes.single { it.id == "Ada" }
        assertFalse(confirmed.dashed)
    }

    @Test fun listShowsWaitingCloudStateOwnPhoneAndInReachLength() {
        // Waiting messages of a near person are visible in the list.
        val waiting = screen(listOf(person("Ada", waiting = 2)), listOf(link(contact = "Ada")))
        assertTrue(waiting.list.any { it.kind == MapListKind.PERSON && it.node?.id == "Ada" &&
            it.lines.any { line -> line.contains("2 messages waiting") } })
        // Some relays did not answer: the list heading says so even with people listed by internet.
        val degraded = screen(listOf(away("Mira")), emptyList(),
            internet = internetModel(listOf("Mira"), relaysInUse = 1, degraded = true),
            internetText = "On · some relays did not answer")
        assertTrue(degraded.list.any { it.kind == MapListKind.HEADING &&
            it.section == MapListSection.INTERNET && it.title.contains("did not answer") })
        // Internet is on but nobody is only by internet: the list still shows the cloud's state.
        val cloudOnly = screen(listOf(person("Ada")), listOf(link(contact = "Ada")),
            internet = internetModel(emptyList(), relaysInUse = 2))
        assertTrue(cloudOnly.list.any { it.kind == MapListKind.HEADING && it.section == MapListSection.INTERNET })
        assertTrue(cloudOnly.list.any { it.kind == MapListKind.TEXT && it.title == "Internet relays" })
        // This phone's own card is reachable from the list.
        assertTrue(cloudOnly.list.any { it.kind == MapListKind.PERSON && it.node?.id == "me" })
        // Unknown path length: the list says In reach, not the way twice.
        val unknownLength = screen(listOf(NetworkReply.Person("Ada",
            NetworkReply.Path("lan", null, null, null, 1), false, null, 0)), listOf(link(contact = "Ada")))
        val row = unknownLength.list.single { it.kind == MapListKind.PERSON && it.node?.id == "Ada" }
        assertEquals(listOf("Same Wi-Fi", "In reach"), row.lines)
    }

    @Test fun startPositionShowsThisPhoneWhenContentIsTall() {
        // Two internet rows and near rows at phone sizes: this phone starts near the middle
        // of what the tray and the line above it leave free, in portrait and in landscape.
        val screen = lineScreen(6, 2, 0, 9)
        for ((w, h) in listOf(360f to 640f, 640f to 360f, 840f to 260f)) {
            val phone = layout(screen, w, h).points.first()
            assertTrue("$w x $h: phone at ${phone.y}", kotlin.math.abs(phone.y - (h - 86f) / 2f) <= 30f)
        }
        // When there is room, the heading stands at the top as in the approved picture, and all is above the tray.
        val roomy = layout(mixedScreen(), 360f, 700f)
        assertEquals(26f, roomy.internetLabel!!.baseline, 0.01f)
        assertTrue(roomy.points.mapNotNull { it.label }.all { it.bottom <= 700f - 86f })
        // Every text, the relay sentence too, can be brought to the middle.
        val texts = screen(listOf(away("Mira")), emptyList(), internet = internetModel(listOf("Mira"), relaysInUse = 1))
        for ((w, h) in listOf(360f to 640f, 640f to 260f)) {
            val shown = layout(texts, w, h)
            assertNotNull(shown.relayBox)
            for (box in shown.texts) {
                val needed = h / 2f - (box.top + box.bottom) / 2f
                assertEquals(needed, NetworkMapLayout.clampPan(shown, w, h, 1f, 0f, needed).y, 0.01f)
            }
        }
    }

    @Test fun clusterShowsSumOfWaitingMessages() {
        val netIds = (1..20).map { "Net%02d".format(it) }
        val people = netIds.map { away(it, waiting = 2) }
        val result = layout(screen(people, emptyList(), internet = internetModel(netIds, relaysInUse = 2)))
        val cluster = result.points.single { it.node.members.isNotEmpty() }
        val expected = cluster.node.members.sumOf { it.waitingCount }
        assertTrue("cluster members wait $expected in total", expected > 0)
        assertEquals(expected, cluster.node.waitingCount)
    }

    @Test fun ownLinkIsDirectAndMutualPointersLoseNobody() {
        // Ada has her own linked device, but her path runs over Dev's: she is direct, never behind.
        val links = listOf(link(10, contact = "Dev"), link(11, contact = "Ada"))
        val ada = screen(listOf(person("Dev", key = 10), person("Ada", 2, key = 10)), links)
            .graph.nodes.single { it.id == "Ada" }
        assertEquals(MapPlace.DIRECT, ada.place)
        assertNull(ada.parent)
        // Her path runs over Dev's Wi-Fi, her own link is Bluetooth: sign, caption, card and list name her own.
        val own = screen(listOf(person("Dev", key = 10), person("Ada", 2, key = 10)),
            listOf(link(10, contact = "Dev"), link(11, "bluetooth", contact = "Ada"))).graph.nodes.single { it.id == "Ada" }
        assertEquals(ConnectionLink.BLUETOOTH, own.sector)
        assertEquals("Bluetooth", own.caption)
        assertTrue(own.detail, own.detail.contains("Bluetooth") && !own.detail.contains("Wi-Fi") && !own.detail.contains("hops"))
        assertEquals(listOf("Bluetooth", "Direct"), own.listLines)
        // Two people pointing at each other: both stay, both drawn.
        val mutualLinks = listOf(link(20, contact = "Ben"), link(21, contact = "Ada"))
        val mutual = screen(listOf(person("Ada", 2, key = 20), person("Ben", 2, key = 21)), mutualLinks)
        val mutualLayout = layout(mutual, 360f, 900f)
        assertEquals(setOf("Ada", "Ben"), accounted(mutualLayout))
        assertTrue(mutual.graph.nodes.filter { it.contact != null && it.id != "me" }
            .all { it.place == MapPlace.DIRECT })
    }

    private fun peopleCountCase(count: Int, near: Int) {
        val nearIds = (1..near).map { "Near%02d".format(it) }
        val netIds = (1..(count - near)).map { "Net%02d".format(it) }
        val people = nearIds.mapIndexed { index, id -> person(id, key = 300L + index) } + netIds.map { away(it) }
        val links = nearIds.mapIndexed { index, id -> link(300L + index, contact = id) }
        val scr = screen(people, links, internet = internetModel(netIds, relaysInUse = 2))
        for ((w, h) in listOf(360f to 640f, 640f to 360f)) {
            val result = layout(scr, w, h, 1f, false)
            assertEquals("count=$count ${w}x$h", people.map { it.id }.toSet(), accounted(result))
            assertTrue("count=$count drawn over 12", drawnPeople(result).size <= 12)
            for (point in result.points) {
                val r = when (point.node.id) { "me" -> 33f; "internet" -> 34f; else -> 22f }
                assertTrue("count=$count circle ${point.node.id} outside width",
                    point.x - r >= -0.01f && point.x + r <= w + 0.01f)
            }
        }
        assertLinesClean(layout(scr, 360f, 1400f, 1f, false), "count=$count")
    }

    @Test fun onePerson() { peopleCountCase(1, 1) }
    @Test fun threePeople() { peopleCountCase(3, 2) }
    @Test fun fourPeople() { peopleCountCase(4, 2) }
    @Test fun fivePeople() { peopleCountCase(5, 3) }
    @Test fun sixPeople() { peopleCountCase(6, 3) }
    @Test fun sevenPeople() { peopleCountCase(7, 4) }
    @Test fun elevenPeople() { peopleCountCase(11, 6) }
    @Test fun twelvePeople() { peopleCountCase(12, 6) }
    @Test fun sixteenPeople() { peopleCountCase(16, 8) }
    @Test fun seventeenPeople() { peopleCountCase(17, 9) }

    private fun move(contact: String, over: MoveOver? = MoveOver.LAN, dir: MoveDir = MoveDir.OUT, atMs: Long = 1_000L) =
        NetworkMove(atMs, contact, dir, over)

    private fun near(expected: MapPos, actual: MapPos, what: String, by: Float = 0.1f) =
        assertTrue("$what: $actual, not $expected", kotlin.math.hypot(expected.x - actual.x, expected.y - actual.y) <= by)

    private fun ends(layout: MapLayout, move: NetworkMove) =
        MapDots.place(layout, move, 0f)!!.at to MapDots.place(layout, move, 1f)!!.at

    @Test fun dotRunsAlongTheDrawnLines() {
        for (rtl in listOf(false, true)) {
            val shown = layout(mixedScreen(), rtl = rtl)
            val at = shown.points.associate { it.node.id to MapPos(it.x, it.y) }
            val phone = at.getValue("me")
            val cloud = at.getValue("internet")
            fun top(id: String) = at.getValue(id).let { MapPos(it.x, it.y - NetworkMapLayout.PERSON) }
            val below = MapPos(phone.x, phone.y + NetworkMapLayout.PHONE)
            // Near: from this phone to the person, and a confirmation the other way, on a line of that way only.
            val ways = mapOf("Bea" to MoveOver.BLUETOOTH, "Dev" to MoveOver.LAN, "Eli" to MoveOver.DIRECT_WIFI)
            for ((id, drawn) in ways) for (over in MoveOver.values().toList() - MoveOver.INTERNET) {
                if (over != drawn) {
                    assertNull("$id by $over", MapDots.way(shown, move(id, over)))
                    assertNull("$id by $over", MapDots.way(shown, move(id, over, MoveDir.IN)))
                    continue
                }
                val (from, to) = ends(shown, move(id, over))
                near(below, from, "$id out from"); near(top(id), to, "$id out to")
                val (back, home) = ends(shown, move(id, over, MoveDir.IN))
                near(top(id), back, "$id in from"); near(below, home, "$id in to")
            }
            // Behind Dev: out only as far as Dev, which is all this phone knows; back only words.
            val sam = MapDots.way(shown, move("Sam"))!!
            near(below, sam.first(), "Sam from"); near(top("Dev"), sam.last(), "Sam to")
            val line = way(shown.lines.single { it.toId == "Dev" })
            for (point in sam) assertTrue("$point is not on the line",
                line.zipWithNext().any { (a, b) -> distance(point, a, b) < 0.5f })
            assertNull(MapDots.way(shown, move("Sam", dir = MoveDir.IN)))
            assertNull(MapDots.way(shown, move("Sam", MoveOver.BLUETOOTH)))
            // By internet: out only as far as the cloud, back from the cloud, also for a person who is near.
            for (id in listOf("Mira", "Dev")) {
                val up = MapPos(phone.x, phone.y - NetworkMapLayout.PHONE)
                val edge = MapPos(cloud.x, cloud.y + NetworkMapLayout.CLOUD_HALF_HEIGHT)
                val (from, to) = ends(shown, move(id, MoveOver.INTERNET))
                near(up, from, "$id out from"); near(edge, to, "$id out to")
                val (back, home) = ends(shown, move(id, MoveOver.INTERNET, MoveDir.IN))
                near(edge, back, "$id in from"); near(up, home, "$id in to")
            }
            assertTrue(MapDots.place(shown, move("Mira", MoveOver.INTERNET), 0.5f)!!.internet)
            assertFalse(MapDots.place(shown, move("Dev"), 0.5f)!!.internet)
            // Only words: nobody there, no known way, or no line of that way.
            assertNull(MapDots.way(shown, move("Gone")))
            assertNull(MapDots.way(shown, move("Gone", MoveOver.INTERNET)))
            assertNull(MapDots.way(shown, move("Bea", null)))
            assertNull(MapDots.way(shown, move("Mira", MoveOver.LAN)))
        }
    }

    @Test fun dotToSomeoneInAGroupEndsAtTheGroup() {
        val people = (1..20).map { person("Near%02d".format(it), key = 100L + it) }
        val shown = layout(screen(people, (1..20).map { link(100L + it, contact = "Near%02d".format(it)) }))
        val group = shown.points.single { it.node.members.isNotEmpty() }
        val (_, to) = ends(shown, move(group.node.members.last().id))
        near(MapPos(group.x, group.y - NetworkMapLayout.PERSON), to, "+N")
        // The +N has no sign, so the member's own way counts.
        assertNull(MapDots.way(shown, move(group.node.members.last().id, MoveOver.BLUETOOTH)))
    }

    @Test fun onlyWordsWhereTheFirstStepIsNotKnown() {
        // Ada is only probably the device next to this phone.
        val estimated = layout(screen(listOf(person("Ada"), person("Sam", 2)), listOf(link())))
        assertEquals("Ada", estimated.points.single { it.node.id == "Sam" }.node.parent)
        for (id in listOf("Ada", "Sam")) for (dir in MoveDir.values()) assertNull(MapDots.way(estimated, move(id, dir = dir)))
        // Behind a device of nobody we know: its ring is on the line.
        val unknown = layout(screen(listOf(person("Sam", 2)), listOf(link())))
        assertTrue(unknown.lines.single { it.toId == "Sam" }.rings.isNotEmpty())
        for (dir in MoveDir.values()) assertNull(MapDots.way(unknown, move("Sam", dir = dir)))
        // Unnamed devices beyond Dev, or a +N behind him, change nothing about the step to Dev.
        val far = layout(screen(listOf(person("Dev"), person("Far", 3)) + (1..6).map { person("Kid$it", 2) },
            listOf(link(contact = "Dev"))))
        val dev = far.points.single { it.node.id == "Dev" }
        val inGroup = far.points.single { it.node.id == "cluster:behind:Dev" }.node.members.map { it.id }
        for (id in listOf("Far", "Kid1") + inGroup) {
            near(MapPos(dev.x, dev.y - NetworkMapLayout.PERSON), ends(far, move(id)).second, id)
            assertNull(MapDots.way(far, move(id, dir = MoveDir.IN)))
        }
    }

    @Test fun dotsRunOneAfterTheOtherAndOnce() {
        val shown = layout(mixedScreen())
        val out = move("Mira", MoveOver.INTERNET)
        val back = move("Mira", MoveOver.INTERNET, MoveDir.IN)
        val dots = MapDots()
        assertNull(dots.at(shown, 0))
        dots.add(listOf(out, back))
        assertTrue(dots.running)
        // The run begins with the first picture, however late that is.
        assertEquals(MapDots.place(shown, out, 0f), dots.at(shown, 5_000))
        assertEquals(MapDots.place(shown, out, 0.5f), dots.at(shown, 5_400))
        assertEquals(MapDots.place(shown, back, 0f), dots.at(shown, 5_800))
        assertEquals(MapDots.place(shown, back, 0.5f), dots.at(shown, 6_200))
        assertNull(dots.at(shown, 6_600))
        assertFalse(dots.running)
        assertNull(dots.at(shown, 6_700))
        // Somebody who is not in the picture holds nobody up.
        dots.add(listOf(move("Gone"), out))
        assertEquals(MapDots.place(shown, out, 0f), dots.at(shown, 7_000))
        // The page is hidden or the list shown: nothing is left to run later.
        dots.clear()
        assertFalse(dots.running)
        assertNull(dots.at(shown, 7_100))
    }

    @Test fun aNewArrangementNeverMakesTheDotJump() {
        val before = layout(mixedScreen())
        // More people and a lower picture: Bea gets another place.
        val after = layout(lineScreen(6, 2, 0, 9).let { it.copy(graph = it.graph.copy(nodes = it.graph.nodes.map { node ->
            if (node.id == it.graph.nodes.first { n -> n.place != MapPlace.INTERNET && n.contact != null }.id) node.copy(id = "Bea") else node })) }, height = 560f)
        val out = move("Bea", MoveOver.BLUETOOTH)
        val end = MapDots.place(after, out, 1f)!!.at
        assertTrue(kotlin.math.hypot(end.x - MapDots.place(before, out, 1f)!!.at.x, end.y - MapDots.place(before, out, 1f)!!.at.y) > 10f)
        val dots = MapDots()
        dots.add(listOf(out))
        dots.at(before, 0)
        var last = dots.at(before, 400)!!.at
        dots.rearrange(before, after, 400)
        near(last, dots.at(after, 400)!!.at, "at the change")
        for (ms in 401L..799L) {
            val now = dots.at(after, ms)!!.at
            near(last, now, "at $ms ms", 1.5f)
            last = now
        }
        near(end, last, "the end", 1f)
        assertNull(dots.at(after, 800))
        // The person is gone from the picture: the dot ends, and the next one runs.
        dots.add(listOf(out, move("Mira", MoveOver.INTERNET)))
        dots.at(before, 1_000)
        dots.at(before, 1_400)
        val without = before.copy(points = before.points.filter { it.node.id != "Bea" })
        dots.rearrange(before, without, 1_400)
        assertEquals(MapDots.place(without, move("Mira", MoveOver.INTERNET), 0f), dots.at(without, 1_410))
    }

    @Test fun everyTextHasItsEntryInTheResources() {
        assertEquals(MapMsg.values().toSet(), MAP_STRINGS.keys)
        assertEquals(MapPlural.values().toSet(), MAP_PLURALS.keys)
        val values = R.string::class.java.fields.associate { it.getInt(null) to it.name }
        val quantities = R.plurals::class.java.fields.associate { it.getInt(null) to it.name }
        for ((id, resource) in MAP_STRINGS) assertEquals("network_map_" + id.name.lowercase(), values[resource])
        for ((id, resource) in MAP_PLURALS) assertEquals("network_map_" + id.name.lowercase(), quantities[resource])
        assertEquals(strings.keys, MAP_STRINGS.values.map { values[it] }.toSet())
        assertEquals(plurals.keys, MAP_PLURALS.values.map { quantities[it] }.toSet())
    }
}
