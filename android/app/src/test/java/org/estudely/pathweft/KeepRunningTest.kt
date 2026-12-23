package org.estudely.pathweft

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** The choice of the background state and the fallback between Android's settings pages, without Android. */
class KeepRunningTest {
    @Test fun theStateFollowsWhatAndroidSays() {
        // Stopped in the background wins over the battery list, whichever that says.
        assertEquals(KeepRunningState.BACKGROUND_RESTRICTED, KeepRunning.choose(true, true))
        assertEquals(KeepRunningState.BACKGROUND_RESTRICTED, KeepRunning.choose(true, false))
        assertEquals(KeepRunningState.MAY_PAUSE, KeepRunning.choose(false, false))
        assertEquals(KeepRunningState.ALLOWED, KeepRunning.choose(false, true))
    }

    @Test fun aKnownRestrictedAnswerWinsWithoutReadingTheBatteryList() {
        // The second read is not even attempted once the first answer is known.
        var secondReads = 0
        assertEquals(KeepRunningState.BACKGROUND_RESTRICTED, KeepRunning.readState({ true }, { secondReads++; throw SecurityException("refused") }))
        assertEquals(0, secondReads)
        assertEquals(KeepRunningState.BACKGROUND_RESTRICTED, KeepRunning.readState({ true }, { throw RuntimeException("x") }))
    }

    @Test fun theSheetWordingFollowsTheAndroidVersion() {
        // "Unrestricted" exists since Android 12 (API 31); below it Android says "Don't optimize".
        assertEquals(SettingsMsg.KEEP_RUNNING_DIALOG, KeepRunning.dialogMessage(31, allowed = false))
        assertEquals(SettingsMsg.KEEP_RUNNING_DIALOG, KeepRunning.dialogMessage(37, allowed = false))
        assertEquals(SettingsMsg.KEEP_RUNNING_DIALOG_LEGACY, KeepRunning.dialogMessage(30, allowed = false))
        assertEquals(SettingsMsg.KEEP_RUNNING_DIALOG_LEGACY, KeepRunning.dialogMessage(26, allowed = false))
        assertEquals(SettingsMsg.KEEP_RUNNING_DIALOG_ALLOWED, KeepRunning.dialogMessage(30, allowed = true))
        assertEquals(SettingsMsg.KEEP_RUNNING_DIALOG_ALLOWED, KeepRunning.dialogMessage(37, allowed = true))
    }

    @Test fun unreadableAndroidIsUnknownNeverAllowed() {
        assertEquals(KeepRunningState.UNKNOWN, KeepRunning.readState({ throw IllegalStateException("no manager") }, { true }))
        assertEquals(KeepRunningState.UNKNOWN, KeepRunning.readState({ false }, { throw SecurityException("refused") }))
        assertEquals(KeepRunningState.UNKNOWN, KeepRunning.readState({ throw RuntimeException("x") }, { throw RuntimeException("y") }))
        assertEquals(KeepRunningState.ALLOWED, KeepRunning.readState({ false }, { true }))
        assertEquals(KeepRunningState.MAY_PAUSE, KeepRunning.readState({ false }, { false }))
        assertEquals(KeepRunningState.BACKGROUND_RESTRICTED, KeepRunning.readState({ true }, { true }))
    }

    @Test fun theDetailsPageComesFirstAndTheRequestPageNeverDoes() {
        assertEquals("android.settings.APPLICATION_DETAILS_SETTINGS", KeepRunning.ACTION_DETAILS)
        assertEquals("android.settings.IGNORE_BATTERY_OPTIMIZATION_SETTINGS", KeepRunning.ACTION_BATTERY_LIST)
        // Google Play: no page that asks for the battery optimisation exemption itself, and no such permission.
        assertFalse(KeepRunning.ACTION_DETAILS.contains("REQUEST"))
        assertFalse(KeepRunning.ACTION_BATTERY_LIST.contains("REQUEST"))
        // openSettings tries exactly this list, in this order.
        assertEquals(listOf(
            "android.settings.APPLICATION_DETAILS_SETTINGS",
            "android.settings.IGNORE_BATTERY_OPTIMIZATION_SETTINGS",
        ), KeepRunning.SETTINGS_ACTIONS)
    }

    @Test fun theSecondPageIsTriedWhenTheFirstOpensNothing() {
        val tried = mutableListOf<String>()
        assertTrue(KeepRunning.openFirst(listOf("first", "second")) { action ->
            tried += action
            if (action == "first") throw RuntimeException("no activity")
        })
        assertEquals(listOf("first", "second"), tried)
    }

    @Test fun theFirstPageIsEnoughWhenItOpens() {
        val tried = mutableListOf<String>()
        assertTrue(KeepRunning.openFirst(listOf("first", "second")) { tried += it })
        assertEquals(listOf("first"), tried)
    }

    @Test fun noPageAnywhereStillReportsFailureInsteadOfCrashing() {
        var calls = 0
        assertFalse(KeepRunning.openFirst(listOf("first", "second")) { calls++; throw RuntimeException("no activity") })
        assertEquals(2, calls)
        assertFalse(KeepRunning.openFirst(emptyList()) { })
    }
}
