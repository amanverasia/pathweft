package org.estudely.pathweft

/**
 * Separate seat budgets for links the phone accepts and links it dials (design E-40 section 2).
 * A phone full of accepted links can still dial, and the reverse. A seat is a [Ticket]; releasing
 * a ticket twice frees it once. Pure Kotlin; safe to call from several threads.
 */
internal class BleLinkBudgets(
    val acceptedLimit: Int = DEFAULT_ACCEPTED,
    val dialledLimit: Int = DEFAULT_DIALLED,
) {
    companion object {
        const val DEFAULT_ACCEPTED = 2
        const val DEFAULT_DIALLED = 2
    }

    enum class Origin { ACCEPTED, DIALLED }

    /** One held seat. Compared by identity, so a late second release cannot free another seat. */
    class Ticket internal constructor(val origin: Origin)

    private val held = mutableListOf<Ticket>()

    init {
        require(acceptedLimit >= 0 && dialledLimit >= 0)
        require(acceptedLimit + dialledLimit in 1..BleLinkSlots.MAX_CAPACITY) {
            "seat budgets must fit in the slot pool of ${BleLinkSlots.MAX_CAPACITY}"
        }
    }

    private fun limit(origin: Origin): Int = if (origin == Origin.ACCEPTED) acceptedLimit else dialledLimit

    /** A seat of this kind, or null if that kind's budget is full. */
    @Synchronized fun claim(origin: Origin): Ticket? {
        if (held.count { it.origin == origin } >= limit(origin)) return null
        return Ticket(origin).also { held.add(it) }
    }

    /** Returns true only if this ticket was still held. */
    @Synchronized fun release(ticket: Ticket): Boolean = held.removeAll { it === ticket }

    @Synchronized fun used(origin: Origin): Int = held.count { it.origin == origin }

    @Synchronized fun free(origin: Origin): Int = limit(origin) - used(origin)

    @Synchronized fun total(): Int = held.size
}
