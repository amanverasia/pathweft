package org.estudely.pathweft

/**
 * Learns that the phone's own Bluetooth takes no more links (E-100). Android gives no reason when a connection fails,
 * so this goes by the pattern: with [FROM_LINKS] links or more, [FAILURES] failures in a row, to [ADVERTISERS] or more
 * different advertisers, with no good link in between. Then nothing is dialled beyond the links held now, for
 * [HOLD_MS], twice as long each time it happens again, up to [MAX_HOLD_MS]. A link that arrives beyond that number, or
 * one that lasts, shows there is room after all. A phone at the shipped four links is full anyway, so nothing changes
 * for it. Pure Kotlin; the caller keeps it behind its lock.
 */
internal class BleStackCeiling(private val clock: () -> Long) {
    companion object {
        /** Below this many links a failure never counts against the phone itself. */
        const val FROM_LINKS = 4
        const val FAILURES = 3
        const val ADVERTISERS = 2
        const val WINDOW_MS = 5 * 60_000L
        const val HOLD_MS = 5 * 60_000L
        const val MAX_HOLD_MS = 30 * 60_000L
    }

    /** The most links to dial up to, or null when nothing is known. */
    var links: Int? = null
        private set
    private var untilMs = 0L
    private var holdMs = HOLD_MS
    private val failures = ArrayList<Pair<Long, Any>>()

    /** A dial to [advertiser] failed, or its link was gone at once, while [held] other links were up. */
    fun failed(advertiser: Any, held: Int) {
        val now = clock()
        if (held < FROM_LINKS) {
            failures.clear()
            return
        }
        failures.removeAll { now - it.first >= WINDOW_MS }
        failures.add(now to advertiser)
        if (failures.size < FAILURES || failures.map { it.second }.distinct().size < ADVERTISERS) return
        links = held
        untilMs = now + holdMs
        holdMs = minOf(holdMs * 2, MAX_HOLD_MS)
        failures.clear()
    }

    /** A link opened from the other side, or a dialled one lasted; [held] links are up now. */
    fun worked(held: Int) {
        failures.clear()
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
    }
}
