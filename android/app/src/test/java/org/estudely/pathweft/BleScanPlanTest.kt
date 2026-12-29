package org.estudely.pathweft

import org.junit.Assert.*
import org.junit.Test

/** The scan planner of design E-40 section 3, driven with a fake clock and a recording scanner. */
class BleScanPlanTest {
    private val dialled = BleLinkBudgets.Origin.DIALLED
    private val accepted = BleLinkBudgets.Origin.ACCEPTED

    private class FakeScanner(private val clock: () -> Long) : BleScanControl {
        val calls = mutableListOf<String>()
        val startTimes = mutableListOf<Long>()
        var failNextStart = false

        override fun start(mode: BleScanMode) {
            if (failNextStart) {
                failNextStart = false
                throw IllegalStateException("scan failed")
            }
            calls.add("start $mode")
            startTimes.add(clock())
        }

        override fun stop() {
            calls.add("stop")
        }
    }

    private class Rig {
        var now = 0L
        val budgets = BleLinkBudgets()
        val scanner = FakeScanner { now }
        val plan = BleScanPlan(budgets, scanner) { now }

        /** Runs the plan's own wake-ups up to and including `endMs`, then leaves the clock there. */
        fun runUntil(endMs: Long) {
            var next = plan.tick()
            var guard = 0
            while (next != null && next <= endMs) {
                check(++guard < 10_000) { "the plan keeps waking itself" }
                now = next
                next = plan.tick()
            }
            now = endMs
        }
    }

    @Test fun huntingScansInBalancedMode() {
        val rig = Rig()
        val wake = rig.plan.begin()
        assertEquals(listOf("start BALANCED"), rig.scanner.calls)
        assertTrue(rig.plan.isScanning())
        assertEquals(BleScanMode.BALANCED, rig.plan.currentMode())
        assertEquals("hunting ends after two minutes", 120_000L, wake)
    }

    @Test fun afterTwoMinutesTheScanSwitchesToLowPower() {
        val rig = Rig()
        rig.plan.begin()
        rig.runUntil(119_999)
        assertEquals(listOf("start BALANCED"), rig.scanner.calls)
        rig.runUntil(120_000)
        assertEquals(listOf("start BALANCED", "stop", "start LOW_POWER"), rig.scanner.calls)
        assertEquals(BleScanMode.LOW_POWER, rig.plan.currentMode())
    }

    @Test fun theScanStopsWhenEveryDialSeatIsTakenAndStartsWhenOneIsFree() {
        val rig = Rig()
        rig.plan.begin()
        val first = rig.budgets.claim(dialled)!!
        repeat(rig.budgets.dialledLimit - 1) { rig.budgets.claim(dialled) }
        rig.now = 5_000
        assertNull(rig.plan.tick())
        assertEquals(listOf("start BALANCED", "stop"), rig.scanner.calls)
        assertFalse(rig.plan.isScanning())
        assertNull(rig.plan.currentMode())
        rig.now = 6_000
        assertNull("still full: nothing changes", rig.plan.tick())
        assertEquals(2, rig.scanner.calls.size)
        rig.budgets.release(first)
        rig.now = 7_000
        rig.plan.tick()
        assertEquals(listOf("start BALANCED", "stop", "start BALANCED"), rig.scanner.calls)
        assertTrue(rig.plan.isScanning())
    }

    @Test fun fullAcceptedSeatsDoNotStopTheScan() {
        val rig = Rig()
        rig.plan.begin()
        repeat(rig.budgets.acceptedLimit) { rig.budgets.claim(accepted) }
        rig.now = 5_000
        rig.plan.tick()
        assertEquals(listOf("start BALANCED"), rig.scanner.calls)
        assertTrue(rig.plan.isScanning())
    }

    @Test fun losingALinkStartsHuntingAgainInBalancedMode() {
        val rig = Rig()
        rig.plan.begin()
        rig.runUntil(200_000) // Hunting is over: LOW_POWER since t = 120 s.
        assertEquals(BleScanMode.LOW_POWER, rig.plan.currentMode())
        val link = rig.budgets.claim(accepted)!!
        rig.now = 400_000
        rig.plan.tick()
        assertEquals(BleScanMode.LOW_POWER, rig.plan.currentMode())
        rig.budgets.release(link) // The link is lost.
        rig.now = 401_000
        rig.plan.tick()
        assertEquals(BleScanMode.BALANCED, rig.plan.currentMode())
        rig.runUntil(401_000 + 119_999)
        assertEquals(BleScanMode.BALANCED, rig.plan.currentMode())
        rig.runUntil(401_000 + 120_000)
        assertEquals(BleScanMode.LOW_POWER, rig.plan.currentMode())
    }

    @Test fun theModeChangesAtMostOncePerMinute() {
        val rig = Rig()
        rig.plan.begin()
        rig.runUntil(120_000) // BALANCED -> LOW_POWER: the mode changed at t = 120 s.
        assertEquals(3, rig.scanner.calls.size)
        rig.now = 125_000
        val link = rig.budgets.claim(accepted)!!
        rig.plan.tick()
        rig.now = 130_000
        rig.budgets.release(link) // A link is lost 10 s after the change: hunting again.
        val wake = rig.plan.tick()
        assertEquals("still LOW_POWER: too soon to change", BleScanMode.LOW_POWER, rig.plan.currentMode())
        assertEquals(3, rig.scanner.calls.size)
        assertEquals("look again when the minute is over", 180_000L, wake)
        rig.runUntil(179_999)
        assertEquals(3, rig.scanner.calls.size)
        rig.runUntil(180_000)
        assertEquals(BleScanMode.BALANCED, rig.plan.currentMode())
        assertEquals(listOf("start BALANCED", "stop", "start LOW_POWER", "stop", "start BALANCED"), rig.scanner.calls)
    }

    @Test fun aStartWhileTheModeChangeIsBlockedUsesThePreviousMode() {
        val rig = Rig()
        rig.plan.begin()
        rig.runUntil(120_000) // LOW_POWER since t = 120 s.
        rig.now = 130_000
        val first = rig.budgets.claim(dialled)!!
        repeat(rig.budgets.dialledLimit - 1) { rig.budgets.claim(dialled) }
        rig.plan.tick() // Every seat taken: the scan stops.
        assertFalse(rig.plan.isScanning())
        rig.now = 135_000
        rig.budgets.release(first)
        rig.plan.tick() // A link was lost, hunting wants BALANCED, but the mode changed 15 s ago.
        assertEquals("start LOW_POWER", rig.scanner.calls.last())
        assertEquals(BleScanMode.LOW_POWER, rig.plan.currentMode())
        rig.runUntil(180_000)
        assertEquals(BleScanMode.BALANCED, rig.plan.currentMode())
    }

    @Test fun neverMoreThanThreeStartsInAnyThirtySeconds() {
        val rig = Rig()
        rig.plan.begin()
        val held = mutableListOf<BleLinkBudgets.Ticket>()
        for (second in 1..90) {
            rig.now = second * 1_000L
            if (second % 2 == 0) {
                // Every dial seat taken: the scan stops.
                repeat(rig.budgets.dialledLimit) { rig.budgets.claim(dialled)?.let { held.add(it) } }
            } else {
                // A seat frees: the plan wants to start again.
                held.forEach { rig.budgets.release(it) }
                held.clear()
            }
            rig.plan.tick()
        }
        val starts = rig.scanner.startTimes
        for (first in starts) {
            val inWindow = starts.count { it >= first && it < first + BleScanPlan.START_WINDOW_MS }
            assertTrue("$inWindow starts within 30 s of $first", inWindow <= BleScanPlan.MAX_STARTS_IN_WINDOW)
        }
        assertTrue("the limit held some starts back: $starts", starts.size < 46)
        // Once the window has passed the scan comes back by itself.
        held.forEach { rig.budgets.release(it) }
        held.clear()
        rig.runUntil(rig.now + 31_000)
        assertTrue(rig.plan.isScanning())
    }

    @Test fun theScanRestartsEveryTwentyMinutes() {
        val rig = Rig()
        rig.plan.begin()
        rig.runUntil(120_000)
        assertEquals(3, rig.scanner.calls.size) // start BALANCED, stop, start LOW_POWER.
        val restartAt = 120_000L + BleScanPlan.RESTART_MS
        rig.runUntil(restartAt - 1)
        assertEquals(3, rig.scanner.calls.size)
        rig.runUntil(restartAt)
        assertEquals(listOf("stop", "start LOW_POWER"), rig.scanner.calls.takeLast(2))
        assertEquals(5, rig.scanner.calls.size)
        rig.runUntil(restartAt + BleScanPlan.RESTART_MS)
        assertEquals(7, rig.scanner.calls.size)
        assertEquals(BleScanMode.LOW_POWER, rig.plan.currentMode())
    }

    @Test fun endStopsTheScanAndTheNextBeginHuntsAgain() {
        val rig = Rig()
        rig.plan.begin()
        rig.now = 10_000
        rig.plan.end()
        assertEquals(listOf("start BALANCED", "stop"), rig.scanner.calls)
        assertFalse(rig.plan.isScanning())
        rig.now = 20_000
        assertNull(rig.plan.tick())
        assertEquals(2, rig.scanner.calls.size)
        rig.now = 30_000
        rig.plan.begin()
        assertEquals(listOf("start BALANCED", "stop", "start BALANCED"), rig.scanner.calls)
    }

    @Test fun aFailedStartCountsAsAnAttemptAndLeavesTheScanOff() {
        val rig = Rig()
        rig.scanner.failNextStart = true
        assertThrows(IllegalStateException::class.java) { rig.plan.begin() }
        assertFalse(rig.plan.isScanning())
        assertEquals(1, rig.plan.recentStarts())
        rig.now = 1_000
        rig.plan.tick() // The caller tries again.
        assertTrue(rig.plan.isScanning())
        assertEquals(2, rig.plan.recentStarts())
    }

    @Test fun nothingHappensBeforeBegin() {
        val rig = Rig()
        assertNull(rig.plan.tick())
        assertTrue(rig.scanner.calls.isEmpty())
    }
}
