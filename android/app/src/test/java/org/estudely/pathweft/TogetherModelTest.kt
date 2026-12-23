package org.estudely.pathweft

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** The Add sheet's internet switch (design 4.5, D-95): every on/off/cancel case. */
class TogetherModelTest {
    @Test fun internetOnHereStartsOnAndLeavingItOnNeedsNothing() {
        val sheet = AddInternetSwitch(internetOn = true)
        assertTrue(sheet.on)
        assertEquals(AddInternetSwitch.TextKind.ON, sheet.textKind)
        assertEquals(AddInternetSwitch.AfterAdd.NOTHING, sheet.afterAdd())
    }

    @Test fun internetOnHereTurningOffStopsThisPersonAfterAdding() {
        val sheet = AddInternetSwitch(internetOn = true)
        assertEquals(AddInternetSwitch.Toggle.APPLIED, sheet.toggle(false))
        assertFalse(sheet.on)
        assertEquals(AddInternetSwitch.AfterAdd.REVOKE_AFTER_ADD, sheet.afterAdd())
        // Off and back on again before adding: nothing to stop.
        assertEquals(AddInternetSwitch.Toggle.APPLIED, sheet.toggle(true))
        assertEquals(AddInternetSwitch.AfterAdd.NOTHING, sheet.afterAdd())
    }

    @Test fun internetOffHereStartsOffAndTurningOnWaitsForTheSheet() {
        val sheet = AddInternetSwitch(internetOn = false)
        assertFalse(sheet.on)
        assertEquals(AddInternetSwitch.TextKind.OFF, sheet.textKind)
        assertEquals(AddInternetSwitch.Toggle.NEEDS_TURN_ON_SHEET, sheet.toggle(true))
        // Until the sheet's own Turn on tap answers, nothing has changed: cancelling leaves it off.
        assertFalse(sheet.on)
        assertFalse(sheet.internetOnNow)
        assertEquals(AddInternetSwitch.AfterAdd.NOTHING, sheet.afterAdd())
    }

    @Test fun internetOffHereSheetTurningOnSwitchesOnWithoutMoreAction() {
        val sheet = AddInternetSwitch(internetOn = false)
        sheet.toggle(true)
        sheet.sheetTurnedOn()
        assertTrue(sheet.internetOnNow)
        assertTrue(sheet.on)
        assertEquals(AddInternetSwitch.TextKind.ON, sheet.textKind)
        assertEquals(AddInternetSwitch.AfterAdd.NOTHING, sheet.afterAdd())
        // Turning it off again after the sheet turned internet chat on stops only this person.
        assertEquals(AddInternetSwitch.Toggle.APPLIED, sheet.toggle(false))
        assertEquals(AddInternetSwitch.AfterAdd.REVOKE_AFTER_ADD, sheet.afterAdd())
    }

    @Test fun internetOffHereLeavingTheSwitchOffStopsNothing() {
        val sheet = AddInternetSwitch(internetOn = false)
        assertEquals(AddInternetSwitch.Toggle.APPLIED, sheet.toggle(false))
        assertEquals(AddInternetSwitch.AfterAdd.NOTHING, sheet.afterAdd())
    }
}
