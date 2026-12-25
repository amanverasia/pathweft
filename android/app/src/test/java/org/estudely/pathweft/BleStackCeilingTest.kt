package org.estudely.pathweft

import org.junit.Assert.*
import org.junit.Test

/** E-100: the phone's own Bluetooth takes no more links. */
class BleStackCeilingTest {
    private var now = 0L
    private val ceiling = BleStackCeiling { now }

    private fun refuse(held: Int) {
        ceiling.failed("A", held)
        ceiling.failed("B", held)
        ceiling.failed("A", held)
    }

    @Test fun threeFailuresToTwoAdvertisersStopDiallingForAWhile() {
        ceiling.failed("A", 7)
        ceiling.failed("B", 7)
        assertNull(ceiling.links)
        ceiling.failed("B", 7)
        assertEquals(7, ceiling.links)
        now = BleStackCeiling.HOLD_MS - 1
        assertEquals(BleStackCeiling.HOLD_MS, ceiling.until())
        now = BleStackCeiling.HOLD_MS
        assertNull(ceiling.until())
        assertNull(ceiling.links)
    }

    @Test fun oneNeighbourThatKeepsFailingProvesNothing() {
        repeat(10) { ceiling.failed("A", 7) }
        assertNull(ceiling.links)
    }

    @Test fun aPhoneWithFewLinksIsNeverHeldBack() {
        repeat(3) { refuse(BleStackCeiling.FROM_LINKS - 1) }
        assertNull(ceiling.links)
    }

    @Test fun failuresFarApartOrAGoodLinkBetweenThemDoNotCount() {
        ceiling.failed("A", 6)
        ceiling.failed("B", 6)
        now += BleStackCeiling.WINDOW_MS
        ceiling.failed("C", 6)
        assertNull(ceiling.links)
        ceiling.failed("A", 6)
        ceiling.worked(6)
        ceiling.failed("B", 6)
        ceiling.failed("C", 6)
        assertNull(ceiling.links)
    }

    @Test fun thePauseDoublesAndEndsWhenALinkShowsThereIsRoom() {
        refuse(6)
        now += BleStackCeiling.HOLD_MS
        assertNull(ceiling.until())
        refuse(6)
        assertEquals(now + 2 * BleStackCeiling.HOLD_MS, ceiling.until())
        ceiling.worked(6)
        assertEquals("as many as before says nothing", 6, ceiling.links)
        ceiling.worked(7)
        assertNull(ceiling.links)
        refuse(7)
        assertEquals(now + BleStackCeiling.HOLD_MS, ceiling.until())
    }
}
