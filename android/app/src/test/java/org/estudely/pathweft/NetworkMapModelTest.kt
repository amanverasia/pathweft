package org.estudely.pathweft

import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test
import org.w3c.dom.Element
import java.io.File
import java.time.ZoneId
import java.util.Locale
import javax.xml.parsers.DocumentBuilderFactory
import kotlin.math.hypot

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

    private fun link(key: Long = 1, over: String = "lan", contact: String? = null, same: Long? = null) =
        NetworkReply.Link(key, over, neighbour = true, contact = contact, same = same)

    private fun person(id: String, low: Int = 1, high: Int = low, key: Long? = 1, over: String = "lan") =
        NetworkReply.Person(id, NetworkReply.Path(over, low, high, link = key), false, null, 0)

    private fun screen(people: List<NetworkReply.Person>, links: List<NetworkReply.Link> = listOf(link())) =
        NetworkMapModel.build(NetworkInput(true, reply = NetworkReply(null, null, true, true, 3, people, emptyList(), links),
            contacts = people.map { Contact(it.id, it.id) }, nowMs = 1000, internet = InternetModel(),
            times = NetworkTimes(ZoneId.of("UTC"), Locale.ENGLISH, true)), texts, XmlTexts)

    @Test fun internetServiceHasNoParent() {
        fun graph(state: String) = NetworkMapModel.build(NetworkInput(true, nowMs = 10,
            times = NetworkTimes(ZoneId.of("UTC"), Locale.ENGLISH, true),
            internet = InternetModel(JSONObject("""{"enabled":true,"state":"$state"}"""))), texts, XmlTexts).graph
        assertTrue(graph("starting").nodes.isEmpty())
        val service = graph("on").nodes.single()
        assertTrue(service.dashed)
        assertNull(service.parent)
        assertEquals("Internet relay, best effort. 0 contacts can be reached through it. It does not show who is online.",
            service.description)
        assertTrue(NetworkMapModel.layout(graph("on"), 360f, 580f).points.last().y > 500f)
    }

    @Test fun optionalFields() {
        assertTrue(NetworkReply.parse(JSONObject()).links.isEmpty())
        val parsed = NetworkReply.parse(JSONObject("""{"links":[{"key":2,"over":"direct_wifi","transport":"wifi_aware",
            "neighbour":true,"same":1,"contact":"Ada"}],"people":[{"id":"Ada","path":{"link":2,"since_ms":123}}]}"""))
        assertEquals(NetworkReply.Link(2, "direct_wifi", "wifi_aware", true, 1, "Ada"), parsed.links.single())
        assertEquals(2L, parsed.people.single().path?.link)
        assertEquals(123L, parsed.people.single().path?.sinceMs)
    }

    @Test fun estimatedAndConfirmedDirectContacts() {
        val people = listOf(person("Ada").copy(waiting = 2))
        val estimate = screen(people).graph.nodes.single()
        assertTrue(estimate.directEstimated && estimate.waiting)
        assertTrue(estimate.description.contains("Direct (estimated)"))
        val direct = screen(people, listOf(link(contact = "Ada"))).graph.nodes.single()
        assertFalse(direct.directEstimated)
        assertEquals("Ada", direct.contact)
    }

    @Test fun ambiguousAndUnknownLengths() {
        val nodes = screen(listOf(person("Bea"), person("Ada"), person("Zoe", 1, 3))).graph.nodes
        assertEquals("Nearby device", nodes.first().name)
        assertEquals(listOf("link:1", "Ada", "Bea", "Zoe"), nodes.map { it.id })
        assertTrue(nodes.drop(1).all { it.parent == "link:1" && it.ring == 2 })
        assertEquals("In reach", nodes.last().caption)
        assertTrue(nodes.last().dashed)
        assertEquals(0, nodes.last().rings)
    }

    @Test fun relayingAndFallback() {
        val twoThroughAda = person("Bea", 2, 3)
        val threeThroughAda = person("Dan", 3, 3)
        val twoThroughAnon = person("Eli", 2, 2, key = 2)
        val threeThroughAnon = person("Fay", 3, 3, key = 2)
        val nodes = screen(
            listOf(person("Ada"), twoThroughAda, threeThroughAda, twoThroughAnon, threeThroughAnon, person("Cy", 4, key = 99)),
            listOf(link(contact = "Ada"), link(key = 2))
        ).graph.nodes.associateBy { it.id }
        val bea = nodes.getValue("Bea")
        assertEquals("Ada", bea.parent)
        assertEquals(0, bea.rings)
        assertTrue(bea.dashed)
        assertEquals("2–3 hops", bea.caption)
        assertTrue(bea.detail.contains("Via Ada"))
        assertFalse(bea.detail.contains("estimated"))

        val dan = nodes.getValue("Dan")
        assertEquals("Ada", dan.parent)
        assertEquals(1, dan.rings)
        assertFalse(dan.dashed)

        assertEquals("link:2", nodes.getValue("Eli").parent)
        assertEquals(0, nodes.getValue("Eli").rings)
        assertEquals("link:2", nodes.getValue("Fay").parent)
        assertEquals(1, nodes.getValue("Fay").rings)

        val cy = nodes.getValue("Cy")
        assertNull(cy.parent)
        assertEquals(3, cy.rings)
        assertEquals("4+ hops", cy.caption)

        val fixedScreen = screen(listOf(person("Dee", over = "fixed")), emptyList())
        assertNull(fixedScreen.hint)
        val fixed = fixedScreen.graph.nodes.single()
        assertEquals(ConnectionLink.FIXED, fixed.sector)
        assertEquals("Fixed route", fixed.caption)
        assertFalse(fixed.dashed)
        assertEquals(0, fixed.rings)
    }

    @Test fun estimatedParentQualifiesCaptionAndChildDescription() {
        val nodes = screen(listOf(person("Ada"), person("Bea", 2, 2))).graph.nodes.associateBy { it.id }
        val ada = nodes.getValue("Ada")
        assertTrue(ada.directEstimated)
        assertEquals("Same Wi-Fi (est.)", ada.caption)
        val bea = nodes.getValue("Bea")
        assertEquals("Ada", bea.parent)
        assertEquals(0, bea.rings)
        assertTrue(bea.detail.contains("Via Ada (estimated)"))
        assertFalse(bea.detail.endsWith("Via Ada"))
    }

    @Test fun foldOnlyWithEvidence() {
        val links = listOf(link(), link(2, same = 1), link(3, "bluetooth", same = 1))
        assertEquals(listOf("link:1", "link:3"), screen(emptyList(), links).graph.nodes.map { it.id })
        val merged = screen(listOf(person("Ada"), person("Bea", 2, key = 2)),
            links.map { it.copy(contact = "Ada") }).graph.nodes
        assertEquals(2, merged.size)
        assertEquals("×2", merged.first().badge)
        assertEquals("Ada", merged.last().parent)
        assertEquals(2, merged.first().transports.size)
        assertEquals(1, screen(emptyList(), listOf(link(same = 2), link(2, same = 1))).graph.nodes.size)
        assertEquals(1, screen(emptyList(), listOf(link(same = 99))).graph.nodes.size)
    }

    @Test fun unboundAndTray() {
        val away = listOf("Cy", "Bea", "Ada").map { person(it).copy(path = null, waiting = 2, looking = true,
            reachedMs = if (it == "Bea") 100 else null) }
        val screen = screen(away, listOf(link().copy(neighbour = false)))
        assertTrue(screen.graph.nodes.isEmpty())
        assertEquals("Connecting…", screen.hint)
        assertEquals(listOf("Bea", "Ada", "Cy"), screen.tray.map { it.name })
        assertTrue(screen.tray.all { it.waiting == "2 messages waiting" && it.looking == "Looking…" })
        assertTrue(screen(emptyList(), emptyList()).addPerson)
    }

    @Test fun deterministicPositionsSpacingAndReadingOrder() {
        val links = (1L..6L).map { link(it) } + link(7, "bluetooth")
        fun layout(people: List<NetworkReply.Person>) =
            NetworkMapModel.layout(screen(people, links).graph, 360f, 640f)
        val initial = layout(emptyList())
        val after = layout(listOf(person("Ada", 2)))
        assertEquals(after, layout(listOf(person("Ada", 2))))
        assertEquals(initial.points.last(), after.points.last())
        assertEquals(listOf("me", "link:1", "Ada"), after.points.take(3).map { it.node.id })
        assertEquals("link:7", after.points.last().node.id)
        val roots = after.points.filter { it.node.ring == 1 }
        for (p in roots) for (q in roots) if (p !== q) assertTrue(hypot(p.x - q.x, p.y - q.y) >= 52)
        for (p in after.points) {
            assertEquals(p.node, NetworkMapModel.hitTest(after, p.x, p.y))
            assertTrue(p.node.description.isNotBlank())
        }
        assertNull(NetworkMapModel.hitTest(after, -50f, -50f))
    }

    @Test fun addingAnotherWifiRootKeepsBluetoothInPlace() {
        fun bluetooth(links: List<NetworkReply.Link>) =
            NetworkMapModel.layout(screen(emptyList(), links).graph, 360f, 640f).points.last()
        val links = listOf(link(), link(2, "bluetooth"))
        assertEquals(bluetooth(links), bluetooth(links + link(3)))
    }

    @Test fun partialHopInformationDoesNotIdentifySomeone() {
        val person = person("Ada").copy(path = NetworkReply.Path("lan", 1, null, link = 1))
        val graph = screen(listOf(person)).graph
        assertNull(graph.nodes.first().contact)
        assertTrue(graph.nodes.last().dashed)
        assertEquals("In reach", graph.nodes.last().caption)
        assertTrue(graph.nodes.last().detail.contains("In reach · Same Wi-Fi"))
        assertFalse(graph.nodes.last().detail.contains("Direct"))
        assertTrue(graph.summary.contains("Map"))
    }

    @Test fun displayedCoordinatesAndClampedPanTrackTransforms() {
        val first = NetworkMapModel.layout(screen(listOf(person("Ada")), listOf(link(contact = "Ada"))).graph, 360f, 640f)
        val second = NetworkMapModel.layout(screen(listOf(person("Ada"), person("Bea", 2)), listOf(link(contact = "Ada"))).graph, 360f, 640f)
        val prev = first.points.associateBy { it.node.id }
        val moved = NetworkMapModel.displayedPoints(second, prev, progress = 0.5f, panX = 20f, panY = -10f, previewScale = 1.5f)
        val displayed = MapLayout(moved)
        for (p in moved) {
            assertEquals(p.node, NetworkMapModel.hitTest(displayed, p.x, p.y))
        }
        val early = NetworkMapModel.displayedPoints(second, prev, progress = 0.25f, panX = 0f, panY = 0f, previewScale = 1f)
        val beaMoved = early.single { it.node.id == "Bea" }
        val capturedId = NetworkMapModel.hitTest(MapLayout(early), beaMoved.x, beaMoved.y)?.id
        assertEquals("Bea", capturedId)
        assertEquals(beaMoved.node, second.points.find { it.node.id == capturedId }?.node)
        val (clampedMinX, clampedMinY) = NetworkMapModel.clampPan(second, 360f, 640f, -5000f, -5000f)
        val (clampedMaxX, clampedMaxY) = NetworkMapModel.clampPan(second, 360f, 640f, 5000f, 5000f)
        assertTrue(clampedMinX > -5000f && clampedMinY > -5000f)
        assertTrue(clampedMaxX < 5000f && clampedMaxY < 5000f)
        val outer = second.points.maxByOrNull { it.node.ring }!!
        val (cx, cy) = NetworkMapModel.clampPan(second, 360f, 640f, 180f - outer.x, 320f - outer.y)
        assertEquals(180f - outer.x, cx, 0.01f)
        assertEquals(320f - outer.y, cy, 0.01f)
    }

    @Test fun crowdedLabelsAndZoom() {
        val graph = screen((1..30).map { person("Contact $it", 2) }).graph
        val points = NetworkMapModel.layout(graph, 360f, 640f).points
        assertTrue(points.any { it.node.name.startsWith("+") })
        val boxes = points.mapNotNull { it.label }
        assertTrue(boxes.isNotEmpty())
        boxes.forEachIndexed { i, box -> assertFalse(boxes.drop(i + 1).any(box::overlaps)) }
        val scaledBoxes = NetworkMapModel.layout(graph, 360f, 640f, fontScale = 1.35f).points.mapNotNull { it.label }
        scaledBoxes.forEachIndexed { i, box -> assertFalse(scaledBoxes.drop(i + 1).any(box::overlaps)) }
        assertEquals(30, points.sumOf { if (it.node.contact != null) 1 else it.node.members.size })
        assertEquals(32, NetworkMapModel.layout(graph, 360f, 640f, 2f).points.size)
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
