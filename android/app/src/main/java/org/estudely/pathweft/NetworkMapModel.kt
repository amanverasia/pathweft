package org.estudely.pathweft

import kotlin.math.*

internal enum class MapMsg {
    INTERNET,
    TITLE, PHONE, NEARBY, CONNECTING, LOOKING, ESTIMATED, ESTIMATED_CAPTION, TRAY, WRITE, PAGE, SINCE, EXPLAIN, RANGE, FAR, RELAY_ON, RELAY_OFF, CLOSE, RECENTER, SUMMARY, VIA, VIA_ESTIMATED, MULTIPLE, CLUSTER,
}

internal enum class MapPlural {
    THROUGH, HOPS, GROUP, PASSED, INTERNET_DESCRIPTION,
}

internal interface MapTexts {
    fun text(id: MapMsg, vararg args: Any): String
    fun plural(id: MapPlural, count: Int): String
}

internal data class MapNode(
    val id: String,
    val name: String,
    val detail: String,
    val sector: ConnectionLink? = null,
    val parent: String? = null,
    val contact: String? = null,
    val key: Long? = null,
    val ring: Int = 1,
    val rings: Int = 0,
    val dashed: Boolean = false,
    val directEstimated: Boolean = false,
    val waiting: Boolean = false,
    val transports: List<String> = emptyList(),
    val badge: String? = null,
    val caption: String = "",
    val members: List<MapNode> = emptyList(),
) {
    val description get() = if (id == "internet") detail else listOf(name, detail).filter { it.isNotBlank() }.joinToString(". ")
}

internal data class MapGraph(val me: MapNode, val nodes: List<MapNode>, val running: Boolean,
    val summary: String, val texts: MapTexts)
internal data class NetworkMapScreen(val graph: MapGraph, val status: String, val hint: String?,
    val tray: List<Item.Person>, val addPerson: Boolean)
internal data class Box(val left: Float, val top: Float, val right: Float, val bottom: Float) {
    fun overlaps(other: Box) = left < other.right && right > other.left && top < other.bottom && bottom > other.top
}
internal data class MapPoint(val node: MapNode, val x: Float, val y: Float, val label: Box? = null,
    val compact: Boolean = false)
internal data class MapLayout(val points: List<MapPoint>)

internal object NetworkMapModel {
    private val order = listOf(ConnectionLink.SAME_WIFI, ConnectionLink.WIFI_AWARE, ConnectionLink.WIFI_DIRECT,
        ConnectionLink.DIRECT_WIFI, ConnectionLink.BLUETOOTH, ConnectionLink.OTHER, ConnectionLink.FIXED)

    fun build(input: NetworkInput, mapTexts: MapTexts, networkTexts: NetworkTexts): NetworkMapScreen {
        val reply = input.reply.takeIf { input.running }
        val names = input.contacts.orEmpty().associate { it.id to it.name }
        fun name(id: String) = names[id]?.takeIf { it.isNotBlank() } ?: SavedMessages.shortId(id)
        val people = NetworkModel.people(input, reply)
        val reached = people.filter { it.path != null }.associateBy { it.id }
        val clock = NetworkModel.Clock(input.times, reply?.nowMs ?: input.nowMs, networkTexts)
        val status = NetworkModel.status(input, reply, people, reached.size, clock, networkTexts).first
        val tray = NetworkModel.awayRows(people.filter { it.path == null }, ::name, reply != null, clock, networkTexts, input.internet)
        val relay = reply?.relay ?: input.relayOn
        val phone = MapNode("me", mapTexts.text(MapMsg.PHONE), listOfNotNull(status,
            mapTexts.text(if (relay) MapMsg.RELAY_ON else MapMsg.RELAY_OFF),
            reply?.passedOn?.let { mapTexts.plural(MapPlural.PASSED, it.coerceIn(0, Int.MAX_VALUE.toLong()).toInt()) }
        ).joinToString("\n"), ring = 0)

        val links = reply?.links.orEmpty().associateBy { it.key }
        // Only descend to older keys. An unbound oldest link can still identify a shared group.
        fun canonical(link: NetworkReply.Link): Long {
            var current = link
            while (true) {
                val next = links[current.same] ?: break
                if (next.key >= current.key || next.over != link.over) break
                current = next
            }
            return current.key
        }
        val groups = links.values.filter { it.neighbour }.sortedBy { it.key }.groupBy(::canonical)
        val roots = linkedMapOf<String, MutableList<NetworkReply.Link>>()
        val owner = mutableMapOf<Long, String>()
        val estimates = mutableSetOf<String>()
        val confirmed = groups.mapValues { (_, group) ->
            group.mapNotNull { it.contact }.distinct().singleOrNull()?.takeIf {
                it in reached && reached[it]?.path?.over != "fixed"
            }
        }
        val confirmedIds = confirmed.values.toSet()
        val claims = reached.values.filter {
            val path = it.path!!
            path.over != "fixed" && path.fewest == 1 && path.most == 1
        }.groupBy { it.path?.link }
        for ((key, group) in groups) {
            val keys = group.map { it.key }.toSet()
            val direct = confirmed[key]
            val estimate = if (group.any { it.contact != null }) null else
                keys.flatMap { claims[it].orEmpty() }.singleOrNull()?.id?.takeUnless { it in confirmedIds }
            if (estimate != null) estimates += estimate
            val id = direct ?: estimate ?: "link:$key"
            roots.getOrPut(id) { mutableListOf() }.addAll(group)
            keys.forEach { owner[it] = id }
        }
        fun transport(link: NetworkReply.Link) = NetworkModel.linkText(link.over, link.transport, networkTexts)
        fun mapPathText(path: NetworkReply.Path): String {
            if (path.over == "fixed") return networkTexts.text(Msg.FIXED_ROUTE)
            val parsed = NetworkModel.hops(path)
            if (parsed == null || path.most == null || (parsed.first == 1 && parsed.second > 1)) {
                val base = if ((parsed?.first ?: 0) >= 2) Msg.PATH_THROUGH_OTHERS else Msg.PATH_IN_REACH
                return networkTexts.text(Msg.PATH_WITH_LINK, networkTexts.text(base),
                    NetworkModel.linkText(path.over, path.transport, networkTexts))
            }
            return NetworkModel.pathText(path, networkTexts)
        }
        fun contact(person: NetworkReply.Person, group: List<NetworkReply.Link> = emptyList()): MapNode {
            val path = person.path!!
            val fixed = path.over == "fixed"
            val parent = if (fixed || group.isNotEmpty()) null else owner[path.link]
            val hops = NetworkModel.hops(path)
            val low = hops?.first ?: 1
            val high = hops?.second ?: 1
            val labels = group.map(::transport).distinct()
            val isEstimatedRoot = group.isNotEmpty() && person.id in estimates
            val caption = when {
                fixed -> networkTexts.text(Msg.FIXED_ROUTE)
                isEstimatedRoot -> mapTexts.text(MapMsg.ESTIMATED_CAPTION, labels.first())
                group.isNotEmpty() -> labels.first()
                hops == null || path.most == null || low == 1 && high > 1 -> networkTexts.text(Msg.PATH_IN_REACH)
                low >= 4 -> mapTexts.text(MapMsg.FAR)
                high > low -> mapTexts.text(MapMsg.RANGE, low, high)
                else -> mapTexts.plural(MapPlural.HOPS, low)
            }
            val totalRings = NetworkModel.rings(path)
            val details = listOfNotNull(mapPathText(path),
                if (person.id in estimates) mapTexts.text(MapMsg.ESTIMATED) else null,
                if (labels.size > 1) labels.joinToString(" · ") else null,
                path.sinceMs?.let { mapTexts.text(MapMsg.SINCE, clock.whenReached(it)) },
                person.reachedMs?.let { networkTexts.text(Msg.LAST_REACHED, clock.whenReached(it)) },
                person.waiting.takeIf { it > 0 }?.let { networkTexts.plural(Plural.MESSAGES_WAITING, it, it) })
            return MapNode(person.id, name(person.id),
                details.joinToString("\n"), group.firstOrNull()?.let { connectionLink(it.over, it.transport) }
                    ?: connectionLink(path.over, path.transport), parent, person.id, group.firstOrNull()?.key,
                ring = if (fixed || group.isNotEmpty()) 1 else low.coerceIn(if (parent == null) 1 else 2, 4),
                rings = when {
                    fixed || group.isNotEmpty() -> 0
                    parent != null -> (totalRings - 1).coerceAtLeast(0)
                    else -> totalRings
                },
                dashed = !fixed && group.isEmpty() && (hops == null || path.most == null || high > low),
                directEstimated = person.id in estimates, waiting = person.waiting > 0, transports = labels,
                badge = if (labels.size > 1) mapTexts.text(MapMsg.MULTIPLE, labels.size) else null, caption = caption)
        }
        val others = reached.values.filter { it.id !in roots }.map { contact(it) }
        val behind = others.groupBy { it.parent }
        val neighbours = roots.map { (id, group) ->
            reached[id]?.let { return@map contact(it, group) }
            val link = group.first()
            val label = transport(link)
            val count = behind[id].orEmpty().size
            val detail = mapTexts.text(MapMsg.EXPLAIN, label) +
                if (count == 0) "" else "\n" + mapTexts.plural(MapPlural.THROUGH, count)
            MapNode(id, mapTexts.text(MapMsg.NEARBY), detail, connectionLink(link.over, link.transport),
                key = canonical(link), transports = listOf(label), caption = label)
        }
        val nodes = mutableListOf<MapNode>()
        val sorted = (neighbours + behind[null].orEmpty()).sortedWith(compareBy({ order.indexOf(it.sector) },
            { it.contact == null }, { it.name.lowercase() }, { if (it.contact == null) it.key else null }, { it.id }))
        for (root in sorted) {
            nodes += root
            val via = if (root.directEstimated) {
                mapTexts.text(MapMsg.VIA_ESTIMATED, root.name)
            } else {
                mapTexts.text(MapMsg.VIA, root.name)
            }
            nodes += behind[root.id].orEmpty().sortedWith(compareBy(
                { reached[it.id]?.path?.fewest ?: Int.MAX_VALUE }, { it.name.lowercase() }, { it.id }
            )).map { it.copy(sector = root.sector, detail = it.detail + "\n" + via) }
        }
        val hint = if (input.running && groups.isEmpty() && nodes.isEmpty())
            mapTexts.text(if (links.isEmpty()) MapMsg.LOOKING else MapMsg.CONNECTING) else null
        if (input.running && input.internet.state == "on") {
            val count = input.internet.contacts.keys.count(input.internet::reaches)
            nodes += MapNode(ConnectionLink.INTERNET.key, mapTexts.text(MapMsg.INTERNET),
                mapTexts.plural(MapPlural.INTERNET_DESCRIPTION, count), dashed = true)
        }
        val summary = mapTexts.text(MapMsg.SUMMARY, mapTexts.text(MapMsg.TITLE), status)
        return NetworkMapScreen(MapGraph(phone, nodes, input.running, summary, mapTexts), status, hint,
            tray, input.contacts?.isEmpty() == true && reached.isEmpty())
    }

    fun layout(graph: MapGraph, widthDp: Float, heightDp: Float, scale: Float = 1f, trayPeekDp: Float = 0f, fontScale: Float = 1f): MapLayout {
        if (widthDp <= 0f || heightDp <= 0f) return MapLayout(emptyList())
        val cx = widthDp / 2
        val service = graph.nodes.find { it.id == "internet" }
        val cy = (heightDp - trayPeekDp - if (service == null) 0f else 56f) / 2
        val base = min(widthDp, cy * 2)
        val first = (.30f * base).coerceIn(96f, 150f) * scale
        val step = (.18f * base).coerceIn(60f, 90f) * scale
        fun radius(ring: Int) = first + (ring - 1) * step
        val points = mutableListOf(MapPoint(graph.me, cx, cy))
        val children = graph.nodes.filterNot { it == service }.groupBy { it.parent }
        val sectors = children[null].orEmpty().groupBy { it.sector }
        val gap = Math.toRadians(min(10.0, 60.0 / sectors.size.coerceAtLeast(1)))
        val space = 2 * PI - gap * sectors.size
        fun weight(root: MapNode) = children[root.id].orEmpty().size.coerceAtLeast(1)
        fun cluster(members: List<MapNode>, parent: String?): MapNode {
            val node = members.first()
            return MapNode("cluster:${node.sector}:$parent:${node.ring}", graph.texts.text(MapMsg.CLUSTER, members.size),
                graph.texts.plural(MapPlural.GROUP, members.size), node.sector, parent, ring = node.ring,
                members = members, waiting = members.any { it.waiting })
        }
        fun place(node: MapNode, angle: Double) {
            val distance = radius(node.ring)
            points += MapPoint(node, cx + distance * cos(angle).toFloat(), cy + distance * sin(angle).toFloat())
        }
        // Reserve a slot for each active sector before sharing out any spare circumference.
        val total = sectors.values.flatten().sumOf(::weight).coerceAtLeast(1)
        val minimum = 2 * asin((26.0 / first).coerceIn(0.0, 1.0))
        val slots = floor(space / minimum).toInt().coerceAtLeast(sectors.size)
        val roots = sectors.values.flatMap { group ->
            val capacity = 1 + (slots - sectors.size) * group.sumOf(::weight) / total
            if (group.size <= capacity || children[null].orEmpty().size <= slots) group else {
                val rest = group.drop(capacity - 1).flatMap { listOf(it) + children[it.id].orEmpty() }
                group.take(capacity - 1) + cluster(rest, null)
            }
        }
        // Distribute the angle by weight, pinning small wedges to the minimum tap spacing.
        val spans = mutableMapOf<String, Double>()
        var remaining = space
        var units = roots.sumOf(::weight)
        for (root in roots.sortedBy(::weight)) {
            val span = max(min(minimum, space / roots.size), remaining * weight(root) / units)
            spans[root.id] = span
            remaining -= span
            units -= weight(root)
        }
        // Aim for the same bearings when a neighbouring sector grows. Clamp to the
        // weighted wedge only when the old bearing would crowd its boundary.
        val bySector = roots.groupBy { it.sector }
        val anchors = mutableMapOf<String, Double>()
        bySector.values.forEachIndexed { index, group ->
            val origin = -PI / 2 + index * 2 * PI / bySector.size
            group.forEachIndexed { i, node ->
                anchors[node.id] = origin + (i + .5) * space / bySector.size / group.size
            }
        }
        var start = -PI / 2
        for ((index, root) in roots.withIndex()) {
            if (index > 0 && roots[index - 1].sector != root.sector) start += gap
            val span = spans.getValue(root.id)
            val slack = max(0.0, (span - minimum) / 2)
            val middle = start + span / 2
            val bearing = anchors.getValue(root.id).coerceIn(middle - slack, middle + slack)
            place(root, bearing)
            val branch = children[root.id].orEmpty()
            val positions = mutableMapOf<MapNode, Double>()
            for ((ring, group) in branch.groupBy { it.ring }) {
                val capacity = floor(span * radius(ring) / 44).toInt().coerceAtLeast(1)
                val shown = if (group.size <= capacity) group else
                    group.take(capacity - 1) + cluster(group.drop(capacity - 1), root.id)
                val interval = min(span / shown.size, 76.0 / radius(ring))
                val half = interval * (shown.size - 1) / 2
                val margin = half + interval / 2
                val room = (span / 2 - margin).coerceAtLeast(0.0)
                val centre = bearing.coerceIn(middle - room, middle + room)
                shown.forEachIndexed { i, node -> positions[node] = centre - half + interval * i }
            }
            branch.forEach { node -> positions.remove(node)?.let { place(node, it) } }
            positions.forEach { (node, angle) -> place(node, angle) }
            start += span
        }
        service?.let { points += MapPoint(it, cx - 58f, heightDp - trayPeekDp - 24f) }
        val boxes = mutableListOf<Box>()
        val dots = points.map {
            val r = if (it.node.members.isEmpty()) 14 else 18
            Box(it.x - r, it.y - r, it.x + r, it.y + r)
        }
        val fs = fontScale.coerceIn(0.85f, 1.5f)
        val labelW = 96f * fs
        val labelH = 34f * fs
        val stepY = 20f * fs
        val farY = 38f * fs
        return MapLayout(points.map { point ->
            val dense = point.node.contact != null && points.any {
                it !== point && it.node.ring == point.node.ring && hypot(it.x - point.x, it.y - point.y) < 72
            }
            val right = point.node == service || point.x >= cx
            val left = when {
                point.node.ring == 0 -> cx - labelW / 2
                right -> point.x + 14
                else -> point.x - 14 - labelW
            }
            val top = if (point.node.ring == 0) cy + 22 else point.y - labelH / 2
            val box = if (dense || point.node.members.isNotEmpty()) null else
                listOf(0f, -stepY, stepY, -farY, farY).map { dy ->
                    val x = if (abs(dy) < farY) left else left.coerceIn(0f, max(0f, widthDp - labelW))
                    Box(x, top + dy, x + labelW, top + dy + labelH)
                }.sortedBy { max(0f, -it.left) + max(0f, it.right - widthDp) }
                    .firstOrNull { candidate -> boxes.none(candidate::overlaps) && dots.none(candidate::overlaps) }
            if (box != null) boxes += box
            point.copy(label = box, compact = box == null)
        })
    }

    fun displayedPoints(
        layout: MapLayout,
        previous: Map<String, MapPoint>,
        progress: Float,
        panX: Float,
        panY: Float,
        previewScale: Float,
    ): List<MapPoint> {
        val anchor = layout.points.firstOrNull() ?: return emptyList()
        return layout.points.map { p ->
            val ix = if (progress < 1f) previous[p.node.id]?.let { it.x + (p.x - it.x) * progress } ?: p.x else p.x
            val iy = if (progress < 1f) previous[p.node.id]?.let { it.y + (p.y - it.y) * progress } ?: p.y else p.y
            val dx = anchor.x + (ix - anchor.x) * previewScale + panX
            val dy = anchor.y + (iy - anchor.y) * previewScale + panY
            val box = p.label?.let {
                val shiftX = dx - p.x
                val shiftY = dy - p.y
                Box(it.left + shiftX, it.top + shiftY, it.right + shiftX, it.bottom + shiftY)
            }
            p.copy(x = dx, y = dy, label = box)
        }
    }

    fun clampPan(layout: MapLayout, widthDp: Float, heightDp: Float, panX: Float, panY: Float): Pair<Float, Float> {
        if (layout.points.isEmpty() || widthDp <= 0f || heightDp <= 0f) return 0f to 0f
        val minX = layout.points.minOf { it.x }
        val maxX = layout.points.maxOf { it.x }
        val minY = layout.points.minOf { it.y }
        val maxY = layout.points.maxOf { it.y }
        val lowX = (widthDp / 2f - maxX).coerceAtMost(0f)
        val highX = (widthDp / 2f - minX).coerceAtLeast(0f)
        val lowY = (heightDp / 2f - maxY).coerceAtMost(0f)
        val highY = (heightDp / 2f - minY).coerceAtLeast(0f)
        return panX.coerceIn(lowX, highX) to panY.coerceIn(lowY, highY)
    }

    fun hitTest(layout: MapLayout, xDp: Float, yDp: Float, radiusDp: Float = 24f): MapNode? {
        fun distance(point: MapPoint) = hypot(point.x - xDp, point.y - yDp)
        return layout.points.minByOrNull(::distance)?.takeIf { distance(it) <= radiusDp }?.node
    }
}
