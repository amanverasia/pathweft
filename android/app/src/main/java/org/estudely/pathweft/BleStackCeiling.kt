package org.estudely.pathweft

/**
 * Learns that the phone's own Bluetooth takes no more links (E-100). Android gives no reason when a connection fails,
 * so this goes by the pattern: with [FROM_LINKS] links or more held, [FAILURES] dials that never connect in a row,
 * each from a different advertiser (an advertiser counts at most once) and none of them a real timeout, with no
 * link opening in between. Then nothing is dialled beyond the number of links held at the first of those failures
 * (never below [FROM_LINKS]), for [HOLD_MS], twice as long each time it happens again, up to [MAX_HOLD_MS]; the
 * ceiling then expires. A link that arrives beyond that number, or one that lasts, shows there is room after all.
 * Only a dial that never connects counts: a link that opened and was closed at once was refused by the neighbour,
 * not by this phone (review F3), and a dial that timed out proves nothing about this phone's stack either
 * (review F3). Pure Kotlin; the caller keeps it behind its lock.
 */
internal class BleStackCeiling(private val clock: () -> Long) {
    companion object {
        /** Below this many links a failure never counts against the phone itself (second review). */
        const val FROM_LINKS = 4
        /** Distinct advertisers that must each fail once before the ceiling is believed. */
        const val FAILURES = 3
        const val WINDOW_MS = 5 * 60_000L
        const val HOLD_MS = 5 * 60_000L
        const val MAX_HOLD_MS = 30 * 60_000L
    }

    /** The most links to dial up to, or null when nothing is known. */
    var links: Int? = null
        private set
    private var untilMs = 0L
    private var holdMs = HOLD_MS
    private var firstHeld: Int? = null
    private val failures = ArrayList<Pair<Long, Any>>()

    /** A dial to [advertiser] never connected while [held] other links were up. Timeouts never count. */
    fun failed(advertiser: Any, held: Int, timedOut: Boolean = false) {
        if (timedOut) return
        val now = clock()
        if (held < FROM_LINKS) {
            failures.clear()
            firstHeld = null
            return
        }
        failures.removeAll { now - it.first >= WINDOW_MS }
        if (failures.none { it.second == advertiser }) {
            if (failures.isEmpty()) firstHeld = held
            failures.add(now to advertiser)
        } else {
            failures.removeAll { it.second == advertiser }
            failures.add(now to advertiser)
        }
        if (failures.size < FAILURES) return
        links = maxOf(firstHeld ?: held, FROM_LINKS)
        untilMs = now + holdMs
        holdMs = minOf(holdMs * 2, MAX_HOLD_MS)
        failures.clear()
        firstHeld = null
    }

    /** A link opened from the other side, or a dialled one lasted; [held] links are up now. */
    fun worked(held: Int) {
        failures.clear()
        firstHeld = null
        val ceiling = links ?: return
        if (held > ceiling) {
            links = null
            holdMs = HOLD_MS
        }
    }

    /** When the pause ends, or null. Ends it if its time has passed. */
    fun until(): Long? {
        if (links != null && clock() >= untilMs) links = null
        return if (links == null) null else untilMs
    }

    fun reset() {
        links = null
        holdMs = HOLD_MS
        failures.clear()
        firstHeld = null
    }
}
