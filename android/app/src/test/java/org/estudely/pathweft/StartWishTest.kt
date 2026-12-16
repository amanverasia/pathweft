package org.estudely.pathweft

import org.junit.Assert.*
import org.junit.Test

/** E-54: what the owner switched on comes back after the process ended, until the owner stops it. */
class StartWishTest {
    private var disk = Wanted()
    private var writes = 0
    private var diskWorks = true

    /** A new process: it knows only what was saved. */
    private fun process() = StartWish(disk) { next -> writes++; if (diskWorks) disk = next; diskWorks }
    private val both = Wanted(network = true, bluetooth = true)

    private fun started(): StartWish = process().apply { networkStarted(asked()); bluetoothStarted(asked()) }

    @Test fun nothingIsWantedBeforeTheOwnerStartsSomething() {
        assertFalse(process().bluetoothToBringBack(waiting = false))
        assertEquals(0, writes)
    }

    @Test fun whatTheOwnerStartedComesBack() {
        process().run { networkStarted(asked()) }
        assertEquals(Wanted(network = true), disk)
        assertFalse(process().bluetoothToBringBack(waiting = false))
        process().run { bluetoothStarted(asked()) }
        assertEquals(both, disk)
        assertTrue(process().bluetoothToBringBack(waiting = false))
        assertFalse("it already waits for the adapter", process().bluetoothToBringBack(waiting = true))
    }

    @Test fun theSameStartAgainWritesNothing() {
        val wish = started()
        val before = writes
        wish.networkStarted(wish.asked())
        assertEquals(before, writes)
        assertEquals(both, disk)
    }

    @Test fun stoppingTheNetworkForgetsEverything() {
        started().networkStopped()
        assertEquals(Wanted(), disk)
        assertFalse(process().bluetoothToBringBack(waiting = false))
    }

    @Test fun stoppingBluetoothKeepsTheNetwork() {
        started().bluetoothStopped()
        assertEquals(Wanted(network = true), disk)
        assertFalse(process().bluetoothToBringBack(waiting = false))
    }

    /** The start was asked for first and worked last, because the worker was busy. */
    @Test fun aStopWhileAStartStillWaitsWins() {
        val wish = process()
        val network = wish.asked()
        assertTrue(wish.networkCounts(network))
        wish.networkStopped()
        assertFalse("it must not run any more", wish.networkCounts(network))
        wish.networkStarted(network)
        assertEquals(Wanted(), disk)

        wish.networkStarted(wish.asked())
        val bluetooth = wish.asked()
        assertTrue(wish.bluetoothCounts(bluetooth))
        wish.bluetoothStopped()
        assertFalse(wish.bluetoothCounts(bluetooth))
        wish.bluetoothStarted(bluetooth)
        assertEquals(Wanted(network = true), disk)

        val again = wish.asked()
        wish.networkStopped()
        wish.bluetoothStarted(again)
        assertEquals(Wanted(), disk)
    }

    @Test fun aStartAfterTheStopCountsAgain() {
        val wish = started()
        wish.networkStopped()
        wish.networkStarted(wish.asked())
        wish.bluetoothStarted(wish.asked())
        assertEquals(both, disk)
    }

    @Test fun stoppingOnlyBluetoothDoesNotUndoAWaitingStartOfTheNetwork() {
        val wish = process()
        val network = wish.asked()
        wish.bluetoothStopped()
        assertTrue(wish.networkCounts(network))
        wish.networkStarted(network)
        assertEquals(Wanted(network = true), disk)
    }

    @Test fun aSaveThatFailedIsTriedAgainWithTheNextChange() {
        val wish = started()
        diskWorks = false
        wish.networkStopped()
        assertEquals("the disk still has the old wish", both, disk)
        diskWorks = true
        wish.networkStopped() // The owner taps again.
        assertEquals(Wanted(), disk)
    }
}
