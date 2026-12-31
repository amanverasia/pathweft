package org.estudely.pathweft

import org.junit.Assert.*
import org.junit.Test
import java.io.Closeable

/**
 * E-129: Bluetooth tries again after a passing start failure, with the waiting times 2, 5, 15, 30 s
 * and then 60 s (a fifth either way), and a stable success puts the waiting time back to the start.
 * Fake clock, fake scheduler and fake radio, in the style of [BleCentralTest].
 */
class BleStartCoreTest {
    private class FakeClock(var now: Long = 0L)

    private class FakeScheduler(private val clock: FakeClock) : BleScheduler {
        private class Entry(val dueMs: Long, val delayMs: Long, val task: () -> Unit) {
            var active = true
        }

        private val entries = mutableListOf<Entry>()
        val delays = mutableListOf<Long>()
        var pending = 0
            private set
        var maxPending = 0
            private set

        @Synchronized
        override fun schedule(delayMs: Long, task: () -> Unit): Closeable {
            val entry = Entry(clock.now + maxOf(0L, delayMs), delayMs, task)
            entries.add(entry)
            delays.add(delayMs)
            pending++
            if (pending > maxPending) maxPending = pending
            return Closeable {
                synchronized(this) {
                    if (entry.active) {
                        entry.active = false
                        pending--
                    }
                }
            }
        }

        fun advanceTo(targetMs: Long) {
            var guard = 0
            while (true) {
                check(++guard < 100_000) { "Scheduler keeps waking itself" }
                val next = takeNext(targetMs) ?: break
                if (next.dueMs > clock.now) clock.now = next.dueMs
                next.task()
            }
            if (targetMs > clock.now) clock.now = targetMs
        }

        private fun takeNext(targetMs: Long): Entry? = synchronized(this) {
            val next = entries.filter { it.active && it.dueMs <= targetMs }.minByOrNull { it.dueMs }
                ?: return@synchronized null
            entries.remove(next)
            if (next.active) {
                next.active = false
                pending--
            }
            next
        }
    }

    private class FakeRadio : BleRadio {
        var enabled = true
        var openFailures = 0
        var openProblem: Exception? = null
        val opened = mutableListOf<FakeSession>()
        val active = mutableListOf<FakeSession>()
        var openCalls = 0
        var maxActive = 0

        override fun isEnabled(): Boolean = enabled

        override fun open(request: BleStart, generation: Long, events: BleRadioEvents): BleRadioSession {
            openCalls++
            if (openFailures > 0) {
                openFailures--
                throw openProblem ?: BleStartProblem.Retryable("Could not open Bluetooth service")
            }
            val session = FakeSession(generation, events, this)
            opened.add(session)
            active.add(session)
            if (active.size > maxActive) maxActive = active.size
            return session
        }

        fun sessionStopped(session: FakeSession) {
            active.remove(session)
        }

        override fun links(): List<BleLinkTable.LinkStatus> = emptyList()
        override fun centralStatus(): BleCentralStatus? = null
        override fun dialled(): Int = 0
        override fun limits(): BleLinkLimits = BleLinkLimits.SHIPPED
    }

    private class FakeSession(
        val generation: Long,
        val events: BleRadioEvents,
        val radio: FakeRadio,
    ) : BleRadioSession {
        override val psm = 128
        override val protectedMode = false
        var stopped = false
        var stopCalls = 0
        var startAdvertisingCalls = 0
        /** What the next advertisement attempt does; defaults to success. */
        var nextAdvertising: () -> Unit = { events.onAdvertisingStarted(generation) }

        override fun startAdvertising() {
            startAdvertisingCalls++
            nextAdvertising()
        }

        override fun stop() {
            stopCalls++
            if (!stopped) {
                stopped = true
                radio.sessionStopped(this)
            }
        }

        fun advertisingStarted() = events.onAdvertisingStarted(generation)
        fun advertisingFailed(code: Int) = events.onAdvertisingFailed(generation, code)
        fun serviceRegistrationFailed(status: Int) = events.onServiceRegistrationFailed(generation, status)
        fun listenerStopped() = events.onListenerStopped(generation, null)
    }

    private class Rig {
        val clock = FakeClock()
        val scheduler = FakeScheduler(clock)
        val radio = FakeRadio()
        val core = BleStartCore(
            radio = radio,
            scheduler = scheduler,
            clock = { clock.now },
            random = { minMs, maxMs -> if (maxMs <= minMs) minMs else (minMs + maxMs) / 2 },
        )
    }

    private val request = BleStart(BleLinkMode("adapter.sock"), central = false)

    private fun assertBusy(rig: Rig, listening: Boolean) {
        val status = rig.core.status()
        assertTrue("should be retrying", status.getBoolean("retrying"))
        assertEquals(listening, status.getBoolean("listening"))
        assertFalse(status.getBoolean("advertising"))
        assertTrue("while retrying there is no error text or number", status.isNull("error"))
    }

    @Test
    fun advertisingFailsTwiceThenWorksWithoutStoppingTheListener() {
        val rig = Rig()
        rig.core.listen(request)
        val session = rig.radio.opened.single()
        session.advertisingStarted()
        rig.scheduler.delays.clear()
        assertTrue(rig.core.status().getBoolean("advertising"))

        var failures = 1 // the first failure happened just above
        session.nextAdvertising = {
            if (failures < 2) {
                failures++
                session.advertisingFailed(9)
            } else {
                session.advertisingStarted()
            }
        }
        session.advertisingFailed(9)
        assertBusy(rig, listening = true)
        assertEquals(listOf(2000L), rig.scheduler.delays)

        rig.scheduler.advanceTo(2_000)
        assertEquals(1, session.startAdvertisingCalls)
        assertBusy(rig, listening = true)
        // The unanswered-start watchdog is armed for each advertising retry and cancelled by its reply.
        assertEquals(listOf(2000L, BleStartCore.SILENT_START_MS, 5000L), rig.scheduler.delays)

        rig.scheduler.advanceTo(7_000)
        assertEquals(2, session.startAdvertisingCalls)
        val status = rig.core.status()
        assertFalse(status.getBoolean("retrying"))
        assertTrue(status.getBoolean("advertising"))
        assertTrue(status.getBoolean("listening"))
        assertTrue(status.isNull("error"))
        assertEquals("listener, scanner and dialling kept running", 0, session.stopCalls)
        assertEquals(1, rig.radio.openCalls)
    }

    @Test
    fun aStartThatFailsTwiceAtOpeningThenWorks() {
        val rig = Rig()
        rig.radio.openFailures = 2
        rig.core.listen(request)
        assertTrue(rig.core.wanted())
        assertBusy(rig, listening = false)
        assertEquals(1, rig.radio.openCalls)

        rig.scheduler.advanceTo(2_000)
        assertEquals(2, rig.radio.openCalls)
        assertBusy(rig, listening = false)
        assertEquals(listOf(2000L, 5000L), rig.scheduler.delays)

        rig.scheduler.advanceTo(7_000)
        assertEquals(3, rig.radio.openCalls)
        val status = rig.core.status()
        assertFalse(status.getBoolean("retrying"))
        assertTrue(status.getBoolean("listening"))
        assertFalse(status.getBoolean("advertising"))
        val session = rig.radio.opened.single()
        session.advertisingStarted()
        assertTrue(rig.core.status().getBoolean("advertising"))
        assertTrue(rig.core.status().isNull("error"))
        assertEquals(1, rig.radio.active.size)
    }

    @Test
    fun aStartThatKeepsFailingForAnHourIsBoundedAndLeaksNothing() {
        val rig = Rig()
        rig.radio.openFailures = 10_000
        rig.core.listen(request)
        rig.scheduler.advanceTo(3_600_000)
        val tries = rig.radio.openCalls
        assertTrue("tries in an hour: $tries", tries in 60..70)
        assertTrue("no sessions left open", rig.radio.active.isEmpty())
        assertTrue("one timer at most: ${rig.scheduler.maxPending}", rig.scheduler.maxPending <= 1)
        assertTrue(rig.scheduler.pending <= 1)
        assertBusy(rig, listening = false)
        assertTrue(rig.core.wanted())
    }

    @Test
    fun advertisingFailureForAnHourKeepsOneSessionAndOneTimer() {
        val rig = Rig()
        rig.core.listen(request)
        val session = rig.radio.opened.single()
        session.nextAdvertising = { session.advertisingFailed(9) }
        session.advertisingFailed(9)
        rig.scheduler.advanceTo(3_600_000)
        assertTrue("advertising tries in an hour: ${session.startAdvertisingCalls}",
            session.startAdvertisingCalls in 60..70)
        assertEquals(1, rig.radio.openCalls)
        assertEquals(0, session.stopCalls)
        assertEquals(1, rig.radio.maxActive)
        assertTrue("one timer at most: ${rig.scheduler.maxPending}", rig.scheduler.maxPending <= 1)
        assertBusy(rig, listening = true)
    }

    @Test
    fun stopDuringTheWaitEndsTheTimer() {
        val rig = Rig()
        rig.radio.openFailures = 10
        rig.core.listen(request)
        assertEquals(1, rig.scheduler.pending)
        rig.core.stop()
        assertEquals(0, rig.scheduler.pending)
        assertFalse(rig.core.wanted())
        assertFalse(rig.core.status().getBoolean("retrying"))
        assertTrue(rig.core.status().isNull("error"))
        rig.scheduler.advanceTo(3_600_000)
        assertEquals(1, rig.radio.openCalls)
    }

    @Test
    fun stopDuringAnAdvertisingWaitClosesTheListener() {
        val rig = Rig()
        rig.core.listen(request)
        val session = rig.radio.opened.single()
        session.advertisingFailed(9)
        assertEquals(1, rig.scheduler.pending)
        rig.core.stop()
        assertTrue(session.stopped)
        assertEquals(1, session.stopCalls)
        assertEquals(0, rig.scheduler.pending)
        val status = rig.core.status()
        assertFalse(status.getBoolean("listening"))
        assertFalse(status.getBoolean("advertising"))
        assertFalse(status.getBoolean("retrying"))
        assertTrue(status.isNull("error"))
        rig.scheduler.advanceTo(3_600_000)
        assertEquals(0, session.startAdvertisingCalls)
        assertEquals(1, rig.radio.openCalls)
    }

    @Test
    fun bluetoothOffDuringTheWaitStopsTheTimerAndOnStartsAgain() {
        val rig = Rig()
        rig.radio.openFailures = 1
        rig.core.listen(request)
        assertEquals(1, rig.radio.openCalls)
        assertEquals(1, rig.scheduler.pending)

        rig.radio.enabled = false
        rig.core.bluetoothOff()
        assertEquals(0, rig.scheduler.pending)
        assertFalse(rig.core.status().getBoolean("retrying"))
        assertTrue(rig.core.wanted())
        assertEquals(BleWish.OFF, rig.core.status().getString("error"))
        rig.scheduler.advanceTo(3_600_000)
        assertEquals("old timer must not run while Bluetooth is off", 1, rig.radio.openCalls)

        rig.radio.enabled = true
        rig.core.bluetoothOn()
        assertEquals(2, rig.radio.openCalls)
        val status = rig.core.status()
        assertTrue(status.getBoolean("listening"))
        assertFalse(status.getBoolean("retrying"))
        assertTrue(status.isNull("error"))
        val session = rig.radio.opened.single()
        session.advertisingStarted()
        assertTrue(rig.core.status().getBoolean("advertising"))
    }

    @Test
    fun bluetoothOffDuringAnAdvertisingWaitStopsListeningAndOnStartsAgain() {
        val rig = Rig()
        rig.core.listen(request)
        val first = rig.radio.opened.single()
        first.advertisingFailed(9)
        assertEquals(1, rig.scheduler.pending)

        rig.radio.enabled = false
        rig.core.bluetoothOff()
        assertEquals(0, rig.scheduler.pending)
        assertTrue(first.stopped)
        assertFalse(rig.core.status().getBoolean("listening"))
        assertEquals(BleWish.OFF, rig.core.status().getString("error"))
        rig.scheduler.advanceTo(3_600_000)
        assertEquals(0, first.startAdvertisingCalls)

        rig.radio.enabled = true
        rig.core.bluetoothOn()
        assertEquals(2, rig.radio.openCalls)
        val second = rig.radio.opened.last()
        assertNotSame(first, second)
        val status = rig.core.status()
        assertTrue(status.getBoolean("listening"))
        assertFalse(status.getBoolean("retrying"))
        assertTrue(status.isNull("error"))
    }

    @Test
    fun callbacksFromAnOldGenerationAreIgnored() {
        val rig = Rig()
        rig.core.listen(request)
        val first = rig.radio.opened.single()
        first.advertisingStarted()
        rig.core.stop()
        rig.core.listen(request)
        val second = rig.radio.opened.last()
        assertNotSame(first, second)

        first.advertisingFailed(9)
        first.advertisingStarted()
        first.serviceRegistrationFailed(-129)
        first.listenerStopped()

        assertEquals("only the new start's watchdog is waiting", 1, rig.scheduler.pending)
        assertFalse(second.stopped)
        var status = rig.core.status()
        assertTrue(status.getBoolean("listening"))
        assertFalse(status.getBoolean("advertising"))
        assertFalse(status.getBoolean("retrying"))
        assertTrue(status.isNull("error"))

        second.advertisingStarted()
        assertEquals(0, rig.scheduler.pending)
        status = rig.core.status()
        assertTrue(status.getBoolean("advertising"))
    }

    @Test
    fun aStableSuccessResetsTheWaitingTime() {
        val rig = Rig()
        rig.core.listen(request)
        val session = rig.radio.opened.single()
        rig.scheduler.delays.clear()
        session.nextAdvertising = { session.advertisingFailed(9) }
        session.advertisingFailed(9)
        rig.scheduler.advanceTo(2_000) // second failure, next wait 5 s
        assertEquals(listOf(2000L, BleStartCore.SILENT_START_MS, 5000L), rig.scheduler.delays)

        session.nextAdvertising = { session.advertisingStarted() }
        rig.scheduler.advanceTo(7_000)
        assertTrue(rig.core.status().getBoolean("advertising"))
        rig.scheduler.advanceTo(7_000 + BleStartCore.STABLE_MS)

        session.advertisingFailed(9)
        assertEquals("back to the first wait", 2_000L, rig.scheduler.delays.last())
        assertTrue(rig.core.status().getBoolean("retrying"))
    }

    @Test
    fun aBriefSuccessDoesNotResetTheWaitingTime() {
        val rig = Rig()
        rig.core.listen(request)
        val session = rig.radio.opened.single()
        session.nextAdvertising = { session.advertisingFailed(9) }
        session.advertisingFailed(9)
        rig.scheduler.advanceTo(2_000)
        session.nextAdvertising = { session.advertisingStarted() }
        rig.scheduler.advanceTo(7_000)
        rig.scheduler.advanceTo(7_000 + BleStartCore.STABLE_MS / 2)

        session.advertisingFailed(9)
        assertEquals("the next wait was due", 15_000L, rig.scheduler.delays.last())
    }

    @Test
    fun unsupportedAdvertisingDoesNotRetryAndShowsNoNumber() {
        val rig = Rig()
        rig.core.listen(request)
        val session = rig.radio.opened.single()
        rig.scheduler.delays.clear()
        session.advertisingFailed(BleStartCore.ADVERTISE_FAILED_FEATURE_UNSUPPORTED)

        assertEquals(0, rig.scheduler.pending)
        assertTrue(rig.scheduler.delays.isEmpty())
        assertFalse("listening and dialling stay up", session.stopped)
        val status = rig.core.status()
        assertTrue(status.getBoolean("listening"))
        assertFalse(status.getBoolean("advertising"))
        assertFalse(status.getBoolean("retrying"))
        assertEquals("Bluetooth advertising is unavailable", status.getString("error"))
        assertFalse(status.getString("error").contains("4"))
        rig.scheduler.advanceTo(3_600_000)
        assertEquals(0, session.startAdvertisingCalls)
        assertEquals(1, rig.radio.openCalls)
    }

    @Test
    fun serviceRegistrationFailureAndAStoppedListenerStartAgain() {
        val rig = Rig()
        rig.core.listen(request)
        val first = rig.radio.opened.single()
        rig.scheduler.delays.clear()
        first.serviceRegistrationFailed(-129)
        assertTrue(first.stopped)
        assertBusy(rig, listening = false)
        assertEquals(listOf(2000L), rig.scheduler.delays)

        rig.scheduler.advanceTo(2_000)
        assertEquals(2, rig.radio.openCalls)
        val second = rig.radio.opened.last()
        assertNotSame(first, second)
        assertEquals(1, rig.radio.active.size)
        second.listenerStopped()
        assertTrue(second.stopped)
        assertBusy(rig, listening = false)
        assertEquals(5000L, rig.scheduler.delays.last())

        rig.scheduler.advanceTo(7_000)
        assertEquals(3, rig.radio.openCalls)
        val status = rig.core.status()
        assertTrue(status.getBoolean("listening"))
        assertFalse(status.getBoolean("retrying"))
    }

    @Test
    fun aSilentStartIsRetriedAfterThirtySeconds() {
        val rig = Rig()
        rig.core.listen(request)
        val first = rig.radio.opened.single()
        assertEquals(1, rig.scheduler.pending)
        // Android never answers onServiceAdded or the advertising start.
        rig.scheduler.advanceTo(BleStartCore.SILENT_START_MS - 1)
        assertEquals(1, rig.radio.openCalls)
        assertFalse(first.stopped)

        rig.scheduler.advanceTo(BleStartCore.SILENT_START_MS)
        assertTrue("stuck session closed", first.stopped)
        assertEquals("tried again", 2, rig.radio.openCalls)
        val second = rig.radio.opened.last()
        assertNotSame(first, second)
        second.advertisingStarted()
        val status = rig.core.status()
        assertTrue(status.getBoolean("listening"))
        assertTrue(status.getBoolean("advertising"))
        assertFalse(status.getBoolean("retrying"))
        assertTrue(status.isNull("error"))
        assertEquals(1, rig.radio.active.size)
    }

    @Test
    fun aSilentAdvertisingRetryIsRestartedAfterThirtySeconds() {
        val rig = Rig()
        rig.core.listen(request)
        val first = rig.radio.opened.single()
        first.advertisingStarted()
        first.advertisingFailed(9)
        first.nextAdvertising = {} // Android never answers this advertising start
        rig.scheduler.advanceTo(2_000)
        assertEquals(1, first.startAdvertisingCalls)
        assertEquals(1, rig.radio.openCalls)
        assertFalse(first.stopped)

        rig.scheduler.advanceTo(2_000 + BleStartCore.SILENT_START_MS)
        assertTrue("stuck session closed", first.stopped)
        assertEquals(2, rig.radio.openCalls)
        val second = rig.radio.opened.last()
        assertNotSame(first, second)
        second.advertisingStarted()
        assertTrue(rig.core.status().getBoolean("advertising"))
    }

    @Test
    fun aMissingAdvertiserIsRetriedWhileBluetoothIsOn() {
        val rig = Rig()
        rig.radio.openProblem = BleStartCore.advertiserUnavailable()
        rig.radio.openFailures = 1
        rig.core.listen(request)
        assertBusy(rig, listening = false)
        assertEquals(1, rig.radio.openCalls)
        rig.scheduler.advanceTo(2_000)
        assertEquals(2, rig.radio.openCalls)
        val session = rig.radio.opened.single()
        session.advertisingStarted()
        assertTrue(rig.core.status().getBoolean("advertising"))
        assertTrue(rig.core.status().isNull("error"))
    }
}
