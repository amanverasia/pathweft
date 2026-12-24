package org.estudely.pathweft

import kotlin.math.hypot

/** A dot on the map, in dp. */
internal data class MapDot(val at: MapPos, val internet: Boolean)

/**
 * The dots of messages and confirmations: one after the other, each once along the drawn line, about 0.8 seconds.
 * Times are in milliseconds of any clock that never goes back.
 */
internal class MapDots {
    private val waiting = ArrayDeque<NetworkMove>()
    /** When the first of [waiting] began to run. */
    private var sinceMs: Long? = null
    /** What a new arrangement moved the running dot by. It gets smaller until the dot arrives. */
    private var off = MapPos(0f, 0f)
    private var offFrom = 0f

    val running get() = waiting.isNotEmpty()

    fun add(moves: List<NetworkMove>) {
        waiting.addAll(moves)
    }

    fun clear() {
        waiting.clear()
        begin(null)
    }

    private fun begin(ms: Long?) {
        sinceMs = ms
        off = MapPos(0f, 0f)
        offFrom = 0f
    }

    /** The dot to draw now, or null. A dot whose line is not in the picture ends without a word. */
    fun at(layout: MapLayout, nowMs: Long): MapDot? {
        while (true) {
            val move = waiting.firstOrNull() ?: return null
            val since = sinceMs ?: nowMs.also(::begin)
            val part = (nowMs - since).toFloat() / RUN_MS
            val place = if (part < 1f) place(layout, move, part) else null
            if (place != null) {
                val left = (1f - part) / (1f - offFrom)
                return place.copy(at = MapPos(place.at.x + off.x * left, place.at.y + off.y * left))
            }
            waiting.removeFirst()
            begin(null)
        }
    }

    /** The picture changes from [before] to [after]: a running dot goes on from where it is, to its new end. */
    fun rearrange(before: MapLayout, after: MapLayout, nowMs: Long) {
        val since = sinceMs ?: return
        val was = at(before, nowMs)
        // Another dot, or none: the old one had just arrived.
        if (sinceMs != since || was == null) return
        val part = (nowMs - since).toFloat() / RUN_MS
        val now = place(after, waiting.first(), part)
        if (now == null) {
            waiting.removeFirst()
            begin(null)
            return
        }
        off = MapPos(was.at.x - now.at.x, was.at.y - now.at.y)
        offFrom = part
    }

    companion object {
        const val RUN_MS = 800L

        /** Where the dot of [move] is after [part] (0 to 1) of its run; null when the picture has no line for it. */
        fun place(layout: MapLayout, move: NetworkMove, part: Float): MapDot? {
            val way = way(layout, move) ?: return null
            val time = part.coerceIn(0f, 1f)
            // It starts and ends gently.
            return MapDot(along(way, time * time * (3f - 2f * time)), move.over == MoveOver.INTERNET)
        }

        /**
         * The points of the drawn line that [move] runs along, in its direction. Never more than this phone knows:
         * by internet only between it and the cloud; near only the first line, to the person or to whoever stands in
         * between, and only if that is certain and the message took the way the line shows. Otherwise null: only words.
         */
        fun way(layout: MapLayout, move: NetworkMove): List<MapPos>? {
            val over = move.over?.takeIf { it !in MoveTracker.WORDS_ONLY } ?: return null
            val nodes = layout.points.map { it.node }
            /** The circle of a person, or the +N that holds them. */
            fun circle(id: String) = nodes.find { it.id == id } ?: nodes.find { node -> node.members.any { it.id == id } }
            val place = circle(move.contact) ?: return null
            if (over == MoveOver.INTERNET) {
                // The line is drawn from the cloud down.
                val line = layout.lines.find { it.fromId == ConnectionLink.INTERNET.key && it.toId == "me" } ?: return null
                return points(line).let { if (move.dir == MoveDir.IN) it else it.asReversed() }
            }
            val person = place.members.find { it.id == move.contact } ?: place
            // Nobody knows which way a confirmation took on the other side of the person in between.
            if (move.dir == MoveDir.IN && person.place != MapPlace.DIRECT) return null
            val end = person.parent?.let { circle(it) ?: return null } ?: place
            // A +N has no way of its own.
            val step = if (end.members.isEmpty()) end else person
            if (step.dashed || (step.parent == null && step.rings > 0) || !shows(step.sector, over)) return null
            val line = layout.lines.find { it.fromId == "me" && it.toId == end.id } ?: return null
            return points(line).let { if (move.dir == MoveDir.OUT) it else it.asReversed() }
        }

        /** Whether the way drawn as [drawn] is the one a message took. */
        private fun shows(drawn: ConnectionLink?, over: MoveOver) = when (over) {
            MoveOver.BLUETOOTH -> drawn == ConnectionLink.BLUETOOTH
            MoveOver.LAN -> drawn == ConnectionLink.SAME_WIFI
            MoveOver.DIRECT_WIFI -> drawn == ConnectionLink.WIFI_AWARE || drawn == ConnectionLink.WIFI_DIRECT ||
                drawn == ConnectionLink.DIRECT_WIFI
            MoveOver.OTHER -> drawn == ConnectionLink.OTHER
            MoveOver.INTERNET, MoveOver.FIXED, MoveOver.MAILBOX -> false
        }

        private fun points(line: MapLine) = line.pieces.flatMap { piece -> (0..STEPS).map { piece.point(it / STEPS.toFloat()) } }

        /** The point after [part] of the length of [way]. */
        private fun along(way: List<MapPos>, part: Float): MapPos {
            val lengths = way.zipWithNext { a, b -> hypot(b.x - a.x, b.y - a.y) }
            var left = lengths.sum() * part
            lengths.forEachIndexed { i, length ->
                if (left <= length && length > 0f) {
                    val t = left / length
                    return MapPos(way[i].x + (way[i + 1].x - way[i].x) * t, way[i].y + (way[i + 1].y - way[i].y) * t)
                }
                left -= length
            }
            return way.last()
        }

        private const val STEPS = 16
    }
}
