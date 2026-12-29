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
        ceiling.failed("C", held)
    }

    @Test fun threeFailuresToThreeAdvertisersStopDiallingForAWhile() {
        ceiling.failed("A", 7)
        ceiling.failed("B", 7)
        assertNull(ceiling.links)
        ceiling.failed("C", 7)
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

    /** Review F3: each advertiser counts at most once, and real timeouts never count. */
    @Test fun eachAdvertiserCountsOnceAndTimeoutsNeverCount() {
        repeat(3) {
            ceiling.failed("A", 7)
            ceiling.failed("B", 7)
        }
        assertNull("two advertisers, however often repeated", ceiling.links)
        ceiling.failed("A", 7, timedOut = true)
        ceiling.failed("B", 7, timedOut = true)
        ceiling.failed("C", 7, timedOut = true)
        assertNull("timeouts prove nothing about this phone's stack", ceiling.links)
        ceiling.failed("C", 7)
        assertEquals(7, ceiling.links)
    }

    /** Review F1 (second review): the floor is four — below that nothing is learned or set. */
    @Test fun nothingIsLearnedBelowFourLinks() {
        for (held in listOf(2, 3)) {
            ceiling.failed("A", held)
            ceiling.failed("B", held)
            ceiling.failed("C", held)
            assertNull("three fast failures at $held links held", ceiling.links)
            ceiling.reset()
        }
        assertEquals(4, BleStackCeiling.FROM_LINKS)
        refuse(4)
        assertEquals("at the floor itself the ceiling is four", 4, ceiling.links)
        now += BleStackCeiling.HOLD_MS
        assertNull("and it expires", ceiling.until())
    }

    /** Review N1: dials that connect between failures reset the run, so no ceiling is set. */
    @Test fun connectingDialsBetweenFailuresResetTheRun() {
        ceiling.failed("A", 4)
        ceiling.worked(5) // A dialled link opened.
        ceiling.worked(6) // Another dialled link opened.
        ceiling.failed("B", 6)
        ceiling.failed("C", 6)
        assertNull("only two failures since the last success", ceiling.links)
        ceiling.failed("D", 6)
        assertEquals("three failures in a row, at the count of the first", 6, ceiling.links)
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
