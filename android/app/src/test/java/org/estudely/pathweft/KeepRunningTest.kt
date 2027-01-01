package org.estudely.pathweft

import android.content.ActivityNotFoundException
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

    @Test fun theSettingsRowStillOpensAndroidPagesAndNeverTheOneTapQuestion() {
        assertEquals("android.settings.APPLICATION_DETAILS_SETTINGS", KeepRunning.ACTION_DETAILS)
        assertEquals("android.settings.IGNORE_BATTERY_OPTIMIZATION_SETTINGS", KeepRunning.ACTION_BATTERY_LIST)
        // E-147: the one-tap question is its own action, never part of the Settings row's fallback list.
        assertEquals("android.settings.REQUEST_IGNORE_BATTERY_OPTIMIZATIONS", KeepRunningAsk.ACTION_REQUEST)
        assertFalse(KeepRunning.ACTION_DETAILS.contains("REQUEST"))
        assertFalse(KeepRunning.ACTION_BATTERY_LIST.contains("REQUEST"))
        // openSettings tries exactly this list, in this order.
        assertEquals(listOf(
            "android.settings.APPLICATION_DETAILS_SETTINGS",
            "android.settings.IGNORE_BATTERY_OPTIMIZATION_SETTINGS",
        ), KeepRunning.SETTINGS_ACTIONS)
        assertFalse(KeepRunningAsk.ACTION_REQUEST in KeepRunning.SETTINGS_ACTIONS)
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

    // E-147 (D-149): one tap, once, only when the rules allow it.

    private fun conditions(
        contacts: Int = 1,
        state: KeepRunningState = KeepRunningState.MAY_PAUSE,
        askedBefore: Boolean = false,
        networkOn: Boolean = true,
        appInFront: Boolean = true,
        screen: KeepRunningAsk.Screen = KeepRunningAsk.Screen.MAIN,
        dialogInFront: Boolean = false,
        addingPerson: Boolean = false,
    ) = KeepRunningAsk.Conditions(
        contacts = contacts,
        state = state,
        askedBefore = askedBefore,
        networkOn = networkOn,
        appInFront = appInFront,
        screen = screen,
        dialogInFront = dialogInFront,
        addingPerson = addingPerson,
    )

    @Test fun asksOnTheMainScreenAndInANewPersonalChat() {
        // The two ask cases: after an update at the next main screen, and when adding a person ends in the
        // new chat. Everything else is unchanged from the allowed starting state.
        assertTrue(KeepRunningAsk.shouldAsk(conditions(screen = KeepRunningAsk.Screen.MAIN)))
        assertTrue(KeepRunningAsk.shouldAsk(conditions(screen = KeepRunningAsk.Screen.CHAT)))
    }

    @Test fun neverAsksWithoutAContact() {
        assertFalse(KeepRunningAsk.shouldAsk(conditions(contacts = 0)))
        assertTrue(KeepRunningAsk.shouldAsk(conditions(contacts = 1)))
        assertTrue(KeepRunningAsk.shouldAsk(conditions(contacts = 3)))
    }

    @Test fun neverAsksWhenAndroidAlreadyAllowsIsUnknownOrRestricted() {
        // BACKGROUND_RESTRICTED: the one-tap question does not lift that; the Settings row stays the way there.
        for (state in listOf(KeepRunningState.ALLOWED, KeepRunningState.UNKNOWN, KeepRunningState.BACKGROUND_RESTRICTED)) {
            assertFalse(state.name, KeepRunningAsk.shouldAsk(conditions(state = state)))
        }
        assertTrue(KeepRunningAsk.shouldAsk(conditions(state = KeepRunningState.MAY_PAUSE)))
    }

    @Test fun neverAsksTwiceWhateverTheAnswerWas() {
        assertFalse(KeepRunningAsk.shouldAsk(conditions(askedBefore = true)))
        assertTrue(KeepRunningAsk.shouldAsk(conditions(askedBefore = false)))
    }

    @Test fun neverAsksWhileTheNetworkSwitchIsOff() {
        assertFalse(KeepRunningAsk.shouldAsk(conditions(networkOn = false)))
        assertTrue(KeepRunningAsk.shouldAsk(conditions(networkOn = true)))
    }

    @Test fun neverAsksWhenTheAppIsNotInFront() {
        assertFalse(KeepRunningAsk.shouldAsk(conditions(appInFront = false)))
        assertTrue(KeepRunningAsk.shouldAsk(conditions(appInFront = true)))
    }

    @Test fun neverAsksOnPairingInviteScanPhotoBeforeYouStartOrAnotherPage() {
        for (screen in listOf(
            KeepRunningAsk.Screen.ADD_PERSON,
            KeepRunningAsk.Screen.INVITE,
            KeepRunningAsk.Screen.SCAN,
            KeepRunningAsk.Screen.PHOTO,
            KeepRunningAsk.Screen.BEFORE_YOU_START,
            KeepRunningAsk.Screen.OTHER,
        )) {
            assertFalse(screen.name, KeepRunningAsk.shouldAsk(conditions(screen = screen)))
        }
    }

    @Test fun addingAPersonIsNeverInterrupted() {
        assertFalse(KeepRunningAsk.shouldAsk(conditions(addingPerson = true)))
        // Even if the screen already says main, the Add a person flow still wins.
        assertFalse(KeepRunningAsk.shouldAsk(conditions(screen = KeepRunningAsk.Screen.MAIN, addingPerson = true)))
        assertTrue(KeepRunningAsk.shouldAsk(conditions(addingPerson = false)))
    }

    @Test fun neverAsksWhileAnotherDialogIsInFront() {
        assertFalse(KeepRunningAsk.shouldAsk(conditions(dialogInFront = true)))
        assertTrue(KeepRunningAsk.shouldAsk(conditions(dialogInFront = false)))
    }

    @Test fun theAskedFlagIsAnOrdinaryPreference() {
        val prefs = FakePrefs()
        assertEquals("keep_running", KeepRunningAsk.PREF)
        assertEquals("asked", KeepRunningAsk.ASKED)
        assertFalse(KeepRunningAsk.asked(prefs))
        KeepRunningAsk.markAsked(prefs)
        assertTrue(KeepRunningAsk.asked(prefs))
        // Marking again changes nothing; the answer itself is not kept.
        KeepRunningAsk.markAsked(prefs)
        assertTrue(KeepRunningAsk.asked(prefs))
        assertEquals(setOf("asked"), prefs.map.keys)
    }

    @Test fun nothingIsStartedOrMarkedWhenTheRulesSayNo() {
        var starts = 0
        var marks = 0
        assertFalse(KeepRunningAsk.askOnce(conditions(contacts = 0), { starts++ }, { marks++ }))
        assertFalse(KeepRunningAsk.askOnce(conditions(state = KeepRunningState.ALLOWED), { starts++ }, { marks++ }))
        assertFalse(KeepRunningAsk.askOnce(conditions(askedBefore = true), { starts++ }, { marks++ }))
        assertFalse(KeepRunningAsk.askOnce(conditions(dialogInFront = true), { starts++ }, { marks++ }))
        assertEquals(0, starts)
        assertEquals(0, marks)
    }

    @Test fun aStartedQuestionIsMarkedAsked() {
        var starts = 0
        var marks = 0
        assertTrue(KeepRunningAsk.askOnce(conditions(), { starts++ }, { marks++ }))
        assertEquals(1, starts)
        assertEquals(1, marks)
    }

    @Test fun noPageForTheQuestionOrARefusalMarksAskedAndNeverCrashes() {
        var marks = 0
        // ActivityNotFoundException and SecurityException are both caught: mark once, nothing else, no crash.
        assertFalse(KeepRunningAsk.attempt({ throw ActivityNotFoundException("no activity") }, { marks++ }))
        assertEquals(1, marks)
        assertFalse(KeepRunningAsk.attempt({ throw SecurityException("refused") }, { marks++ }))
        assertEquals(2, marks)
        // Any other failure also never crashes and still counts as asked, so it cannot loop.
        assertFalse(KeepRunningAsk.attempt({ throw RuntimeException("no handler") }, { marks++ }))
        assertEquals(3, marks)
        // askOnce marks after its own failed attempt too.
        assertFalse(KeepRunningAsk.askOnce(conditions(), { throw ActivityNotFoundException("no activity") }, { marks++ }))
        assertEquals(4, marks)
    }
}
