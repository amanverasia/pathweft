package org.estudely.pathweft

/**
 * Seats for links the phone accepts and links it dials (design E-40 section 2, E-100). They share
 * [BleLinkLimits.total], and some are kept for each direction, so neither can take all. A seat is a
 * [Ticket]; releasing a ticket twice frees it once. Pure Kotlin; safe to call from several threads.
 */
internal class BleLinkBudgets(val limits: BleLinkLimits = BleLinkLimits.SHIPPED) {
    enum class Origin { ACCEPTED, DIALLED }

    /** One held seat. Compared by identity, so a late second release cannot free another seat. */
    class Ticket internal constructor(val origin: Origin)

    private val held = mutableListOf<Ticket>()

    /** While set, no dial beyond this many links in all: the phone's own Bluetooth refused more ([BleStackCeiling]). */
    private var dialCeiling: Int? = null

    val acceptedLimit: Int get() = limits.maxAccepted
    val dialledLimit: Int get() = limits.maxDialled

    @Synchronized fun setDialCeiling(links: Int?) { dialCeiling = links }

    /** A seat of this kind, or null if there is none. */
    @Synchronized fun claim(origin: Origin): Ticket? {
        if (free(origin) <= 0) return null
        return Ticket(origin).also { held.add(it) }
    }

    /** Returns true only if this ticket was still held. */
    @Synchronized fun release(ticket: Ticket): Boolean = held.removeAll { it === ticket }

    @Synchronized fun used(origin: Origin): Int = held.count { it.origin == origin }

    /** How many more links of this kind fit. The dial ceiling never turns an accepted link away. */
    @Synchronized fun free(origin: Origin): Int {
        val limit = if (origin == Origin.ACCEPTED) limits.maxAccepted else limits.maxDialled
        var room = minOf(limit - used(origin), limits.total - held.size)
        val ceiling = dialCeiling
        if (origin == Origin.DIALLED && ceiling != null) room = minOf(room, ceiling - held.size)
        return maxOf(0, room)
    }

    @Synchronized fun total(): Int = held.size
}
