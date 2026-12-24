package org.estudely.pathweft

import kotlin.math.abs
import kotlin.math.ceil
import kotlin.math.hypot
import kotlin.math.max
import kotlin.math.min

internal data class Box(val left: Float, val top: Float, val right: Float, val bottom: Float) {
    fun overlaps(other: Box) = left < other.right && right > other.left && top < other.bottom && bottom > other.top
}
internal data class MapPos(val x: Float, val y: Float)
/** A circle on the map, and the room its name and caption take below it. */
internal data class MapPoint(val node: MapNode, val x: Float, val y: Float, val label: Box? = null)
/** One line of text: where it starts (its end in right-to-left), its baseline, and the room it takes. */
internal data class MapLabel(val x: Float, val baseline: Float, val box: Box)

/** One piece of a line, as a cubic Bézier curve. */
internal data class MapCubic(val from: MapPos, val c1: MapPos, val c2: MapPos, val to: MapPos) {
    fun point(t: Float): MapPos {
        val u = 1f - t
        fun axis(a: Float, b: Float, c: Float, d: Float) =
            u * u * u * a + 3 * u * u * t * b + 3 * u * t * t * c + t * t * t * d
        return MapPos(axis(from.x, c1.x, c2.x, to.x), axis(from.y, c1.y, c2.y, to.y))
    }
}

/** The line from [fromId] to [toId], with the sign of its way and the rings of unnamed phones in between. */
internal data class MapLine(
    val fromId: String,
    val toId: String,
    val pieces: List<MapCubic>,
    val sign: MapPos? = null,
    val rings: List<MapPos> = emptyList(),
)

/** Everything the view draws, in dp. The first point is this phone. */
internal data class MapLayout(
    val points: List<MapPoint> = emptyList(),
    val lines: List<MapLine> = emptyList(),
    val internetLabel: MapLabel? = null,
    val nearLabel: MapLabel? = null,
    val unknownLabel: MapLabel? = null,
    val cloudText: Box? = null,
    val emptyTitle: Box? = null,
    val emptyBody: Box? = null,
    val relayBox: Box? = null,
    val rtl: Boolean = false,
    val fontScale: Float = 1f,
) {
    val texts get() = listOfNotNull(internetLabel?.box, nearLabel?.box, unknownLabel?.box, cloudText,
        emptyTitle, emptyBody, relayBox)

    /** The same picture with every position moved by [f]; [f] must keep straight lines straight. */
    fun map(f: (MapPos) -> MapPos): MapLayout {
        fun box(b: Box): Box {
            val p = f(MapPos(b.left, b.top))
            val q = f(MapPos(b.right, b.bottom))
            return Box(min(p.x, q.x), min(p.y, q.y), max(p.x, q.x), max(p.y, q.y))
        }
        fun label(l: MapLabel): MapLabel { val p = f(MapPos(l.x, l.baseline)); return MapLabel(p.x, p.y, box(l.box)) }
        return copy(
            points = points.map { p -> f(MapPos(p.x, p.y)).let { p.copy(x = it.x, y = it.y, label = p.label?.let(::box)) } },
            lines = lines.map { l -> l.copy(pieces = l.pieces.map { MapCubic(f(it.from), f(it.c1), f(it.c2), f(it.to)) },
                sign = l.sign?.let(f), rings = l.rings.map(f)) },
            internetLabel = internetLabel?.let(::label), nearLabel = nearLabel?.let(::label),
            unknownLabel = unknownLabel?.let(::label), cloudText = cloudText?.let(::box),
            emptyTitle = emptyTitle?.let(::box), emptyBody = emptyBody?.let(::box), relayBox = relayBox?.let(::box))
    }
}

/**
 * Where everything on the map stands. People stand in the cells of a grid: this phone on the horizon, two rows of
 * people by internet above it, and up to three rows of near people below it.
 *
 * Lines use only the room that is always free:
 *  - the open band next to this phone and next to the cloud: one family of S-curves from one point. They share their
 *    heights, so two of them never cross;
 *  - the gaps between two columns: a line to the second row passes the first row there;
 *  - the band between the captions of one row and the circles of the next: lines turn there, on one height ("lane").
 *    Whoever shares a lane stands in their own cells, so nobody's turn reaches anybody else's.
 */
internal object NetworkMapLayout {
    const val PERSON = 22f
    const val PHONE = 33f
    const val CLOUD_HALF_WIDTH = 34f
    const val CLOUD_HALF_HEIGHT = 24f
    const val SIGN = 13f
    private const val MOST_CIRCLES = 12
    private const val CORNER = 12f
    /** The tray's bar lies over the bottom of the map, and above it one line about the latest message. */
    private const val TRAY = 52f
    private const val LATEST = 34f
    private val signed = setOf(ConnectionLink.BLUETOOTH, ConnectionLink.SAME_WIFI, ConnectionLink.WIFI_AWARE,
        ConnectionLink.WIFI_DIRECT, ConnectionLink.DIRECT_WIFI)

    /** A person (or +N) in the grid. [col] can be halfway between two columns when a row is centred. */
    private class Cell(val node: MapNode, val row: Int, val col: Float) {
        val hasSign get() = node.members.isEmpty() && node.sector in signed
        val rings get() = if (node.members.isEmpty()) node.rings else 0
    }

    fun layout(graph: MapGraph, widthDp: Float, heightDp: Float, fontScale: Float = 1f, rtl: Boolean = false): MapLayout {
        if (widthDp <= 0f || heightDp <= 0f) return MapLayout(rtl = rtl)
        val fs = fontScale.coerceIn(0.8f, 2.5f)
        val cols = (widthDp / (108f * fs)).toInt().coerceIn(2, 4)
        val cellW = widthDp / cols
        fun colX(col: Float) = (col + 0.5f) * cellW
        val centre = widthDp / 2f

        val cloudNode = graph.nodes.find { it.id == ConnectionLink.INTERNET.key }
        val nearAll = graph.nodes.filter { it.place != MapPlace.INTERNET && it !== cloudNode }
        val internetAll = graph.nodes.filter { it.place == MapPlace.INTERNET }
        val near = nearCells(nearAll, cols, MOST_CIRCLES - min(internetAll.size, cols), graph.texts)
        val net = internetCells(internetAll, cols, MOST_CIRCLES - near.size, graph.texts)

        // The heights, from top to bottom. Below a circle: its two lines of text, then where its line starts.
        val captionBottom = PERSON + 40f * fs
        val lineStart = captionBottom + 4f
        val headingY = 8f + 18f * fs
        val lane = 13.5f
        var netFarY = headingY + 54f
        var netNearY = if (net.any { it.row == 1 }) netFarY + lineStart + 2 * lane + PERSON else netFarY
        // With more than three lines above the cloud their curves need more room and a steeper way.
        val manyNet = net.size > 3
        var cloudY = if (net.isEmpty()) netFarY else
            netNearY + lineStart + (if (!manyNet) 32f else if (cols > 3) 44f else 36f) + CLOUD_HALF_HEIGHT + 2f
        var phoneY = cloudY + 96f + max(0f, 48f * fs - 48f)
        val nearRings = near.filter { it.row == 0 }.maxOfOrNull { it.rings } ?: 0
        // As in the design; four in a row need more, because the outer lines pass over the signs of the inner ones.
        val crowded = near.count { it.row == 0 } > 3
        val fan = when {
            nearRings == 0 -> if (crowded) 88f else 64f
            crowded -> max(130f, (18f + 19f * nearRings) / 0.41f)
            else -> 2 * (22f + 17f * nearRings)
        }
        // Per row after the first: from the captions above to the lane, and from the lane to the circles.
        val toLane = FloatArray(3)
        val rowY = FloatArray(3)
        rowY[0] = phoneY + PHONE + fan + PERSON
        for (row in 1..2) {
            val cells = near.filter { it.row == row }
            val sign = cells.any { it.node.parent == null && it.hasSign }
            toLane[row] = lineStart + if (sign) 15f else lane
            rowY[row] = rowY[row - 1] + toLane[row] + (if (sign) 19f else lane) +
                16f * (cells.maxOfOrNull { it.rings } ?: 0) + PERSON
        }
        fun rows(text: String?, size: Float, width: Float) =
            if (text.isNullOrEmpty()) 0 else ceil(textWidth(text, size * fs) / width).toInt()
        val nearBottom = near.maxOfOrNull { it.row }?.let { rowY[it] + captionBottom } ?: (phoneY + PHONE)
        val bodyWidth = min(widthDp - 48f, 300f * fs)
        val emptyTitleY = phoneY + 91f + 33f * fs
        val titleBottom = emptyTitleY + 5f * fs + (rows(graph.emptyTitle, 16f, widthDp - 32f) - 1).coerceAtLeast(0) * 21f * fs
        val emptyBottom = titleBottom + 5f * fs + rows(graph.emptyBody, 13.5f, bodyWidth) * 18f * fs
        val relayTop = emptyBottom + 24f
        val relayBottom = relayTop + 24f + rows(graph.relaySentence, 13.5f, widthDp - 64f) * 18f * fs
        var bottom = when {
            graph.relaySentence != null -> relayBottom
            graph.emptyTitle != null -> emptyBottom
            else -> nearBottom
        }
        val unknownY = bottom + 26f * fs
        if (graph.unknownCount > 0) bottom = unknownY + 8f * fs

        // When everything fits, the heading stays at the top and the rest stands in the middle of the room.
        // When it does not, this phone stands as near to the middle of the free height as the ends of the picture allow.
        // Also without a tray or a message yet, so that nothing moves when they come.
        val free = heightDp - TRAY - LATEST * fs
        val room = free - bottom
        val shift = if (room >= 0f) room / 2f else (free / 2f - phoneY).coerceIn(room, 0f)
        val headingShift = min(shift, 0f)
        netFarY += shift; netNearY += shift; cloudY += shift; phoneY += shift
        for (row in rowY.indices) rowY[row] += shift

        val points = mutableListOf(MapPoint(graph.me, centre, phoneY))
        fun put(cells: List<Cell>, all: List<MapNode>, y: (Cell) -> Float) {
            val half = (cellW - 24f) / 2f
            // The same order as in the list; +N comes where the last of its people would be.
            for (cell in cells.sortedBy { c -> (c.node.members.ifEmpty { listOf(c.node) }).maxOf { m -> all.indexOfFirst { it.id == m.id } } }) {
                val x = colX(cell.col)
                points += MapPoint(cell.node, x, y(cell), Box(x - half, y(cell) + PERSON + 2f * fs, x + half, y(cell) + captionBottom))
            }
        }
        put(near, nearAll) { rowY[it.row] }
        if (cloudNode != null) points += MapPoint(cloudNode, centre, cloudY)
        put(net, internetAll) { if (it.row == 1) netFarY else netNearY }

        val lines = mutableListOf<MapLine>()
        if (cloudNode != null) lines += MapLine(cloudNode.id, "me",
            route(MapPos(centre, cloudY + CLOUD_HALF_HEIGHT), MapPos(centre, phoneY - PHONE)))
        /** The gap beside a column, on the side of this phone, so that two neighbours can share one. */
        fun gap(col: Float) = (if (col < (cols - 1) / 2f) col + 1f else col) * cellW
        // Where on its line a sign stands: in the middle, or lower beside others, where the lines are further apart.
        val secondRow = near.any { it.row == 1 && it.node.parent == null }
        fun signAt(x: Float) = when {
            nearRings > 0 -> if (crowded) 0.65f else 0.5f
            crowded -> 0.8f
            !secondRow && abs(x - centre) < 1f -> 0.5f
            else -> 0.6f
        }
        for (cell in near) {
            val x = colX(cell.col)
            val top = rowY[cell.row] - PERSON
            val laneY = if (cell.row == 0) 0f else rowY[cell.row - 1] + toLane[cell.row]
            val ringsBelowLane = (1..cell.rings).map { MapPos(x, top - 9f - 16f * (cell.rings - it)) }
            val parent = near.find { it.node.id == cell.node.parent }
            lines += when {
                parent != null -> colX(parent.col).let { px ->
                    MapLine(parent.node.id, cell.node.id, route(MapPos(px, rowY[parent.row] + lineStart),
                        MapPos(px, laneY), MapPos(x, laneY), MapPos(x, top)), rings = ringsBelowLane)
                }
                cell.row == 0 -> {
                    val curve = bend(MapPos(centre, phoneY + PHONE), MapPos(x, top), 0.627f)
                    val sign = if (cell.hasSign) curve.point(signAt(x)) else null
                    val free = if (sign != null) sign.y + SIGN else phoneY + PHONE
                    MapLine("me", cell.node.id, listOf(curve), sign,
                        (1..cell.rings).map { atHeight(curve, free + (top - free) * it / (cell.rings + 1)) })
                }
                else -> {
                    val g = gap(cell.col)
                    val firstTop = rowY[0] - PERSON
                    MapLine("me", cell.node.id,
                        listOf(bend(MapPos(centre, phoneY + PHONE), MapPos(g, firstTop), 0.627f)) +
                            route(MapPos(g, firstTop), MapPos(g, laneY), MapPos(x, laneY), MapPos(x, top)),
                        if (cell.hasSign) MapPos((g + x) / 2f, laneY) else null, ringsBelowLane)
                }
            }
        }
        if (cloudNode != null) for (cell in net) {
            val x = colX(cell.col)
            val start = MapPos(centre, cloudY - CLOUD_HALF_HEIGHT - 2f)
            val captions = netNearY + lineStart
            val hold = if (manyNet) 0.627f else 0.75f
            // Below the caption; +N has none, so its line goes on to the circle.
            val end = MapPos(x, (if (cell.row == 0) netNearY else netFarY) + if (cell.node.members.isEmpty()) lineStart else PERSON)
            lines += MapLine(cloudNode.id, cell.node.id, if (cell.row == 0) MapPos(x, captions).let { below ->
                listOf(bend(start, below, hold)) + route(below, end)
            } else {
                val g = gap(cell.col)
                val laneY = netFarY + lineStart + lane
                listOf(bend(start, MapPos(g, captions), hold)) +
                    route(MapPos(g, captions), MapPos(g, laneY), MapPos(x, laneY), end)
            })
        }

        fun heading(text: String, size: Float, y: Float) = MapLabel(16f, y,
            Box(16f, y - size * fs, min(widthDp, 16f + textWidth(text, size * fs)), y + 0.3f * size * fs))
        val cloudText = graph.cloud?.let { cloud ->
            val left = centre + CLOUD_HALF_WIDTH + 10f
            val height = 16f * fs * (rows(cloud.title, 13.5f, widthDp - 8f - left) + rows(cloud.sub, 12f, widthDp - 8f - left)).coerceAtMost(3)
            val top = cloudTextTop(cloudY, height)
            Box(left, top, widthDp - 8f, top + height)
        }
        val result = MapLayout(points, lines,
            internetLabel = heading(graph.texts.text(MapMsg.HALF_INTERNET), 13f, headingY + headingShift),
            nearLabel = heading(graph.texts.text(MapMsg.HALF_NEAR), 13f, phoneY + 45f),
            unknownLabel = if (graph.unknownCount > 0)
                heading(graph.texts.plural(MapPlural.UNKNOWN_DEVICES, graph.unknownCount), 12f, unknownY + shift) else null,
            cloudText = cloudText,
            emptyTitle = graph.emptyTitle?.let { Box(16f, emptyTitleY - 16f * fs + shift, widthDp - 16f, titleBottom + shift) },
            emptyBody = graph.emptyBody?.let {
                Box(centre - bodyWidth / 2f, titleBottom + 5f * fs + shift, centre + bodyWidth / 2f, emptyBottom + shift) },
            relayBox = graph.relaySentence?.let { Box(16f, relayTop + shift, widthDp - 16f, relayBottom + shift) },
            rtl = rtl, fontScale = fs)
        return if (rtl) result.map { MapPos(widthDp - it.x, it.y) } else result
    }

    /** Beside the cloud, in its middle; a long text grows downwards, because lines leave the cloud upwards. */
    fun cloudTextTop(cloudY: Float, height: Float) =
        if (height <= 2 * CLOUD_HALF_HEIGHT) cloudY - height / 2f else cloudY - CLOUD_HALF_HEIGHT + 2f

    /** A little more than the text really takes: this runs without a screen, so it cannot measure letters. */
    private fun textWidth(text: String, size: Float) = text.length * size * 0.56f

    /** +N for [members], with the messages waiting for all of them. */
    fun cluster(id: String, members: List<MapNode>, texts: MapTexts): MapNode {
        val first = members.first()
        return MapNode(id, texts.text(MapMsg.CLUSTER, members.size), texts.plural(MapPlural.GROUP, members.size),
            parent = first.parent.takeIf { id.startsWith("cluster:behind:") }, members = members,
            waitingCount = members.sumOf { it.waitingCount }, dashed = members.all { it.dashed },
            place = when {
                id == "cluster:internet" -> MapPlace.INTERNET
                id.startsWith("cluster:behind:") -> MapPlace.BEHIND
                else -> MapPlace.DIRECT
            })
    }

    private fun internetCells(people: List<MapNode>, cols: Int, most: Int, texts: MapTexts): List<Cell> {
        val places = min(2 * cols, most)
        val shown = if (people.size <= places) people
            else people.take(places - 1) + cluster("cluster:internet", people.drop(places - 1), texts)
        // The row next to the cloud first; only a full row leaves its gaps where the second one needs them.
        val first = min(shown.size, cols)
        return shown.mapIndexed { i, node ->
            if (i < cols) Cell(node, 0, (cols - first) / 2f + i) else Cell(node, 1, (i - cols).toFloat())
        }
    }

    /** The near people that fit into [most] circles, and +N for the others. Tries the roomiest arrangement first. */
    private fun nearCells(people: List<MapNode>, cols: Int, most: Int, texts: MapTexts): List<Cell> {
        val ids = people.filter { it.parent == null }.map { it.id }.toSet()
        val behind = people.filter { it.parent in ids }.groupBy { it.parent!! }
        val others = people.filter { it.parent !in ids }
        for (widest in 4 downTo 1) arrange(others, behind, cols, widest, true, texts).let { if (it.size <= most) return it }
        return arrange(others, behind, cols, 1, false, texts)
    }

    private fun arrange(people: List<MapNode>, behind: Map<String, List<MapNode>>, cols: Int, widest: Int,
        secondRow: Boolean, texts: MapTexts): List<Cell> {
        fun withBehind(nodes: List<MapNode>) = nodes + nodes.flatMap { behind[it.id].orEmpty() }
        var first = people.take(cols)
        var rest = people.drop(cols)
        // Below each person of the first row who leads to others, the cell is theirs.
        val free = first.indices.filter { first[it].id !in behind }
        if (rest.isNotEmpty() && (!secondRow || free.isEmpty())) {
            val last = first.lastOrNull { it.id !in behind } ?: first.last()
            first = first - last
            first = first + cluster("cluster:near", withBehind(listOf(last) + rest), texts)
            rest = emptyList()
        }
        val cells = first.mapIndexed { i, node -> Cell(node, 0, (cols - first.size) / 2f + i) }.toMutableList()

        // The rest of the people reached directly: as far as possible from people with others behind them, who
        // need the cells next to their own.
        val parents = first.indices.filter { first[it].id in behind }
        val columns = free.sortedByDescending { col -> parents.minOfOrNull { abs(it - col) } ?: 0 }.take(rest.size).sorted()
        val second = if (rest.size <= columns.size) rest else
            rest.take(columns.size - 1) + cluster("cluster:near", withBehind(rest.drop(columns.size - 1)), texts)
        val secondCells = second.mapIndexed { i, node -> Cell(node, 1, columns[i].toFloat()) }
        cells += secondCells
        cells += behindCells(cells.filter { it.row == 0 }, secondCells.map { it.col }, behind, 1, cols, widest, texts)
        cells += behindCells(secondCells, emptyList(), behind, 2, cols, widest, texts)
        return cells
    }

    /** People behind [parents], next to each other below their parent. [taken] cells of the row belong to others. */
    private fun behindCells(parents: List<Cell>, taken: List<Float>, behind: Map<String, List<MapNode>>, row: Int,
        cols: Int, widest: Int, texts: MapTexts): List<Cell> {
        class Group(val at: Float, val parent: Cell?, val kids: List<MapNode>) { var size = 1 }
        val groups = (parents.mapNotNull { p -> behind[p.node.id]?.let { Group(p.col, p, it) } } +
            taken.map { Group(it, null, emptyList()) }).sortedBy { it.at }
        /** The first cell of each group so that nobody overlaps and each group stands below its parent, or null. */
        fun starts(): List<Float>? {
            val latest = FloatArray(groups.size)
            var end = cols.toFloat()
            for (i in groups.indices.reversed()) {
                latest[i] = min(end - groups[i].size, groups[i].at)
                end = latest[i]
            }
            var next = 0f
            return groups.mapIndexed { i, g ->
                val earliest = max(next, g.at - g.size + 1)
                if (earliest > latest[i]) return null
                (g.at - (g.size - 1) / 2f).coerceIn(earliest, latest[i]).also { next = it + g.size }
            }
        }
        for (size in 2..widest) for (g in groups) if (g.kids.size >= size && g.size == size - 1) {
            g.size = size
            if (starts() == null) g.size = size - 1
        }
        val at = starts() ?: groups.map { it.at }
        return groups.flatMapIndexed { i, g ->
            val shown = if (g.kids.size <= g.size) g.kids else
                g.kids.take(g.size - 1) + cluster("cluster:behind:${g.parent!!.node.id}", g.kids.drop(g.size - 1), texts)
            shown.mapIndexed { k, node -> Cell(node, row, at[i] + k) }
        }
    }

    /** An S-curve that leaves and arrives upright. All curves with the same heights and [hold] never cross. */
    private fun bend(from: MapPos, to: MapPos, hold: Float): MapCubic {
        val h = to.y - from.y
        return MapCubic(from, MapPos(from.x, from.y + h * hold), MapPos(to.x, to.y - h * hold), to)
    }

    private fun atHeight(curve: MapCubic, y: Float): MapPos {
        var low = 0f
        var high = 1f
        repeat(20) { val mid = (low + high) / 2f; if (curve.point(mid).y < y) low = mid else high = mid }
        return curve.point(low)
    }

    /** Straight from corner to corner, with every corner rounded. */
    private fun route(vararg corners: MapPos): List<MapCubic> {
        val stops = corners.filterIndexed { i, p -> i == 0 || hypot(p.x - corners[i - 1].x, p.y - corners[i - 1].y) > 0.5f }
        val pieces = mutableListOf<MapCubic>()
        fun towards(a: MapPos, b: MapPos, d: Float): MapPos {
            val t = d / hypot(b.x - a.x, b.y - a.y)
            return MapPos(a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * t)
        }
        var at = stops.first()
        fun straight(to: MapPos) {
            val d = hypot(to.x - at.x, to.y - at.y)
            if (d > 0.01f) pieces += MapCubic(at, towards(at, to, d / 3f), towards(at, to, d * 2f / 3f), to)
            at = to
        }
        for (i in 1 until stops.lastIndex) {
            val (before, corner, after) = stops.subList(i - 1, i + 2)
            val turn = (corner.x - before.x) * (after.y - corner.y) - (corner.y - before.y) * (after.x - corner.x)
            if (abs(turn) < 0.01f) continue
            val r = minOf(CORNER, hypot(corner.x - before.x, corner.y - before.y) / if (i == 1) 1f else 2f,
                hypot(after.x - corner.x, after.y - corner.y) / if (i == stops.lastIndex - 1) 1f else 2f)
            straight(towards(corner, before, r))
            val out = towards(corner, after, r)
            // A quarter of a circle: the usual 0.55 of the radius for its handles.
            pieces += MapCubic(at, towards(at, corner, r * 0.55f), towards(out, corner, r * 0.55f), out)
            at = out
        }
        straight(stops.last())
        return pieces
    }

    /** The picture on its way from [previous] to [layout]: lines go with the circles at their ends. */
    fun between(layout: MapLayout, previous: Map<String, MapPoint>, progress: Float): MapLayout {
        if (progress >= 1f) return layout
        val now = layout.points.associateBy { it.node.id }
        fun offset(id: String): MapPos {
            val from = previous[id] ?: return MapPos(0f, 0f)
            val to = now[id] ?: return MapPos(0f, 0f)
            return MapPos((from.x - to.x) * (1f - progress), (from.y - to.y) * (1f - progress))
        }
        fun MapPos.by(o: MapPos) = MapPos(x + o.x, y + o.y)
        return layout.copy(
            points = layout.points.map { p ->
                val o = offset(p.node.id)
                p.copy(x = p.x + o.x, y = p.y + o.y,
                    label = p.label?.let { Box(it.left + o.x, it.top + o.y, it.right + o.x, it.bottom + o.y) })
            },
            lines = layout.lines.map { line ->
                val a = offset(line.fromId)
                val b = offset(line.toId)
                line.copy(pieces = line.pieces.mapIndexed { i, c ->
                    MapCubic(c.from.by(if (i == 0) a else b), c.c1.by(if (i == 0) a else b), c.c2.by(b), c.to.by(b))
                }, sign = line.sign?.by(b), rings = line.rings.map { it.by(b) })
            })
    }

    /** Where the picture is on the screen: larger or smaller around this phone, then moved. */
    fun onScreen(layout: MapLayout, zoom: Float, panX: Float, panY: Float): MapLayout {
        val phone = layout.points.firstOrNull() ?: return layout
        return layout.map { MapPos(phone.x + (it.x - phone.x) * zoom + panX, phone.y + (it.y - phone.y) * zoom + panY) }
    }

    /** Every circle and every text can be brought to the middle of the screen, and nothing further than that. */
    fun clampPan(layout: MapLayout, widthDp: Float, heightDp: Float, zoom: Float, panX: Float, panY: Float): MapPos {
        if (layout.points.isEmpty() || widthDp <= 0f || heightDp <= 0f) return MapPos(0f, 0f)
        val still = onScreen(layout, zoom, 0f, 0f)
        val xs = still.points.map { it.x } + still.texts.flatMap { listOf(it.left, it.right) }
        val ys = still.points.flatMap { listOf(it.y, it.label?.bottom ?: it.y) } + still.texts.flatMap { listOf(it.top, it.bottom) }
        return MapPos(
            panX.coerceIn(min(0f, widthDp / 2f - xs.max()), max(0f, widthDp / 2f - xs.min())),
            panY.coerceIn(min(0f, heightDp / 2f - ys.max()), max(0f, heightDp / 2f - ys.min())))
    }

    /** How far from its middle a circle can be touched: it grows with the picture and never gets too small. */
    fun touchRadius(zoom: Float) = 24f * max(1f, zoom)

    /** The nearest circle that can be touched there, in a layout that is [onScreen] at [zoom]. */
    fun hitTest(layout: MapLayout, xDp: Float, yDp: Float, zoom: Float): MapNode? =
        layout.points.map { it to hypot(it.x - xDp, it.y - yDp) }.filter { it.second <= touchRadius(zoom) }
            .minByOrNull { it.second }?.first?.node
}
