package org.estudely.pathweft

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** E-133: the Play update decision without Android or Google Play. */
class AppUpdateTest {
    private val sixHours = 6L * 60 * 60 * 1000

    private class MemoryPrefs : UpdatePrefs {
        override var lastCheckMs: Long = 0L
        override var flexibleOfferedVersion: Int = 0
        override var flexibleVersion: Int = 0
        override var readyVersion: Int = 0
        override var immediateInProgress: Boolean = false
    }

    private class FakeSource(var info: UpdateInfo? = null) : UpdateSource {
        var reads = 0
        var immediate = 0
        var flexible = 0
        var completes = 0
        var immediateResult = false
        var flexibleResult = true
        var completeResult = true
        var listener: ((UpdateInstall) -> Unit)? = null
        var deferred = false
        var pendingRead: ((UpdateInfo?) -> Unit)? = null

        override fun read(onResult: (UpdateInfo?) -> Unit) {
            reads++
            if (deferred) {
                pendingRead = onResult
                return
            }
            onResult(info)
        }
        override fun startImmediate(info: UpdateInfo, onResult: (Boolean) -> Unit) {
            immediate++
            onResult(immediateResult)
        }
        override fun startFlexible(info: UpdateInfo, onResult: (Boolean) -> Unit) {
            flexible++
            onResult(flexibleResult)
        }
        override fun completeUpdate(onResult: (Boolean) -> Unit) {
            completes++
            onResult(completeResult)
        }
        override fun listen(onState: (UpdateInstall) -> Unit) { listener = onState }
        override fun stopListening() { listener = null }
    }

    private fun update(
        version: Int = 31,
        availability: UpdateAvailability = UpdateAvailability.AVAILABLE,
        install: UpdateInstall = UpdateInstall.NONE,
        priority: Int = 0,
        immediateAllowed: Boolean = true,
        flexibleAllowed: Boolean = true,
    ) = UpdateInfo(version, availability, install, priority, immediateAllowed, flexibleAllowed)

    private class Fixture(info: UpdateInfo? = null) {
        val prefs = MemoryPrefs()
        val source = FakeSource(info)
        val logs = mutableListOf<String>()
        var now = 1_000_000L
        var busy = false
        var row: Boolean? = null
        var installed = 30
        val prompt = UpdatePrompt(source, prefs, { now }, { busy }, { installed }, { logs += it }) { row = it }
        fun later(ms: Long) {
            now += ms
            prompt.onMainResumed()
        }
    }

    @Test fun notFromPlayDoesNothingButLogOneLineWithoutIdentifiers() {
        val f = Fixture(null)
        f.prompt.onMainResumed()
        assertEquals(1, f.source.reads)
        assertEquals(0, f.source.immediate)
        assertEquals(0, f.source.flexible)
        assertEquals(listOf("App update check unavailable"), f.logs)
        assertFalse(f.logs.single().contains("com.pathweft") || f.logs.single().contains("31"))
        assertEquals(null, f.row)
    }

    @Test fun noUpdateStartsNothing() {
        val f = Fixture(update(availability = UpdateAvailability.NONE))
        f.prompt.onMainResumed()
        assertEquals(1, f.source.reads)
        assertEquals(0, f.source.immediate)
        assertEquals(0, f.source.flexible)
        assertEquals(0, f.source.completes)
    }

    @Test fun lowPriorityOffersFlexibleOnlyOncePerVersion() {
        val f = Fixture(update(version = 31, priority = 3))
        f.prompt.onMainResumed()
        assertEquals(1, f.source.flexible)
        assertEquals(0, f.source.immediate)
        assertEquals(31, f.prefs.flexibleOfferedVersion)

        // Same version again after six hours: no second offer.
        f.later(sixHours)
        assertEquals(2, f.source.reads)
        assertEquals(1, f.source.flexible)

        // A new version is offered once more.
        f.source.info = update(version = 32, priority = 0)
        f.later(sixHours)
        assertEquals(3, f.source.reads)
        assertEquals(2, f.source.flexible)
        assertEquals(32, f.prefs.flexibleOfferedVersion)
    }

    @Test fun priorityFourAndFiveStartImmediateNotFlexible() {
        for (priority in listOf(4, 5)) {
            val f = Fixture(update(priority = priority))
            f.prompt.onMainResumed()
            assertEquals("priority $priority", 1, f.source.immediate)
            assertEquals("priority $priority", 0, f.source.flexible)
        }
    }

    @Test fun highPriorityWithoutImmediateAllowedFallsBackToFlexible() {
        val f = Fixture(update(priority = 5, immediateAllowed = false))
        f.prompt.onMainResumed()
        assertEquals(0, f.source.immediate)
        assertEquals(1, f.source.flexible)
    }

    @Test fun askedTooRecentlySkipsPlayUntilSixHoursHavePassed() {
        val f = Fixture(update())
        f.prompt.onMainResumed()
        assertEquals(1, f.source.reads)

        f.busy = false
        f.later(sixHours - 1)
        assertEquals(1, f.source.reads)
        f.later(1)
        assertEquals(2, f.source.reads)
    }

    @Test fun cancelledImmediateDoesNotBlockTheAppAndAsksAgainAfterSixHours() {
        val f = Fixture(update(priority = 5))
        f.source.immediateResult = false
        f.prompt.onMainResumed()
        assertEquals(1, f.source.immediate)
        assertFalse(f.prefs.immediateInProgress)
        assertEquals(null, f.row)
        assertFalse(f.logs.isEmpty()) // only a log line, no dialog

        f.later(60 * 60 * 1000)
        assertEquals(1, f.source.reads)
        f.later(sixHours)
        assertEquals(2, f.source.reads)
        assertEquals(2, f.source.immediate)
    }

    @Test fun cancelledFlexibleIsNotOfferedAgainForTheSameVersion() {
        val f = Fixture(update(version = 31))
        f.prompt.onMainResumed()
        assertEquals(1, f.source.flexible)
        f.source.listener?.invoke(UpdateInstall.CANCELED)
        assertEquals(0, f.prefs.flexibleVersion)
        assertEquals(0, f.prefs.readyVersion)
        assertEquals(null, f.row)

        f.later(sixHours)
        assertEquals(1, f.source.flexible)
    }

    @Test fun downloadReadyShowsQuietRestartRowAndBusyBlocksInstall() {
        val f = Fixture(update(version = 31))
        f.prompt.onMainResumed()
        assertEquals(1, f.source.flexible)
        f.source.listener?.invoke(UpdateInstall.DOWNLOADED)
        assertEquals(31, f.prefs.readyVersion)
        assertEquals(true, f.row)

        // Reopening the app shows the row without asking Play again.
        f.row = null
        val reads = f.source.reads
        f.later(60 * 1000)
        assertEquals(reads, f.source.reads)
        assertEquals(true, f.row)

        // Writing a message or adding a person: no restart.
        f.busy = true
        f.prompt.restartTapped()
        assertEquals(0, f.source.completes)
        f.busy = false
        f.prompt.restartTapped()
        assertEquals(1, f.source.completes)
    }

    @Test fun downloadedStateFoundOnResumeShowsRowWithoutStartingDownload() {
        val f = Fixture(update(version = 31, install = UpdateInstall.DOWNLOADED))
        f.prompt.onMainResumed()
        assertEquals(1, f.source.reads)
        assertEquals(0, f.source.flexible)
        assertEquals(true, f.row)
    }

    @Test fun writingAMessageSkipsCheckingAndInstalling() {
        val f = Fixture(update(priority = 5))
        f.busy = true
        f.prompt.onMainResumed()
        assertEquals(0, f.source.reads)
        assertEquals(0, f.source.immediate)
        assertEquals(0, f.source.flexible)
        f.prefs.readyVersion = 31
        f.prompt.restartTapped()
        assertEquals(0, f.source.completes)
    }

    @Test fun stalledImmediateUpdateResumesEvenInsideSixHours() {
        val f = Fixture(update(availability = UpdateAvailability.IN_PROGRESS))
        f.prefs.immediateInProgress = true
        f.prefs.lastCheckMs = f.now
        f.prompt.onMainResumed()
        assertEquals(1, f.source.reads)
        assertEquals(1, f.source.immediate)
        assertFalse(f.prefs.immediateInProgress)
    }

    @Test fun afterTheUpdateIsInstalledTheReadyRowClearsAndALaterUpdateIsOffered() {
        for (installed in listOf(31, 32)) {
            val f = Fixture(update(availability = UpdateAvailability.NONE))
            f.prefs.readyVersion = 31
            f.prefs.flexibleVersion = 31
            f.installed = installed
            f.prompt.onMainResumed()
            assertEquals("installed $installed clears ready", 0, f.prefs.readyVersion)
            assertEquals("installed $installed clears flexible", 0, f.prefs.flexibleVersion)
            assertEquals("installed $installed hides the row", false, f.row)
            assertEquals("installed $installed asks Play again", 1, f.source.reads)

            f.source.info = update(version = 32)
            f.now += sixHours
            f.prompt.onMainResumed()
            assertEquals(2, f.source.reads)
            assertEquals(1, f.source.flexible)
            assertEquals(32, f.prefs.flexibleVersion)
        }
    }

    @Test fun nothingInProgressAndNothingAvailableClearsTheImmediateFlag() {
        val f = Fixture(update(availability = UpdateAvailability.NONE, install = UpdateInstall.NONE))
        f.prefs.immediateInProgress = true
        f.prefs.lastCheckMs = f.now
        f.prompt.onMainResumed()
        assertEquals(1, f.source.reads)
        assertFalse(f.prefs.immediateInProgress)
        assertEquals(null, f.row)
    }

    @Test fun aReadyRowClearsWhenPlayNoLongerReportsTheDownloadReady() {
        val f = Fixture(update(availability = UpdateAvailability.NONE))
        f.source.deferred = true
        f.prompt.onMainResumed()
        f.prefs.readyVersion = 31
        f.prefs.flexibleVersion = 31
        f.source.pendingRead?.invoke(update(version = 31, availability = UpdateAvailability.NONE))
        assertEquals(0, f.prefs.readyVersion)
        assertEquals(0, f.prefs.flexibleVersion)
        assertEquals(false, f.row)
    }

    @Test fun addingAPersonOrWritingMessageBothCountAsBusy() {
        try {
            AppUpdateWork.addingPerson = true
            assertTrue(AppUpdateWork.busy)
            AppUpdateWork.addingPerson = false
            AppUpdateWork.writingMessage = true
            assertTrue(AppUpdateWork.busy)
            AppUpdateWork.writingMessage = false
            assertFalse(AppUpdateWork.busy)
        } finally {
            AppUpdateWork.addingPerson = false
            AppUpdateWork.writingMessage = false
        }
    }
}
