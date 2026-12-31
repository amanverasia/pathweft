package org.estudely.pathweft

import org.junit.Assert.*
import org.junit.Test

class BleLinkSlotsTest {
    @Test fun everyLinkGetsItsOwnName() {
        val slots = BleLinkSlots(BleLinkSlots.MAX_CAPACITY)
        val leases = List(BleLinkSlots.MAX_CAPACITY) { slots.claim()!! }
        assertEquals(BleLinkSlots.MAX_CAPACITY, leases.map { it.port }.toSet().size)
        assertNull("the slots are used up", slots.claim())
        assertTrue(slots.release(leases[2]))
        assertEquals("a freed slot keeps its address", leases[2].port, slots.claim()!!.port)
    }

    @Test fun capacityMustFitTheNode() {
        assertEquals(16, BleLinkSlots.MAX_CAPACITY)
        assertNotNull(BleLinkSlots(1).claim())
        assertThrows(IllegalArgumentException::class.java) { BleLinkSlots(0) }
        assertThrows(IllegalArgumentException::class.java) { BleLinkSlots(17) }
    }
}
