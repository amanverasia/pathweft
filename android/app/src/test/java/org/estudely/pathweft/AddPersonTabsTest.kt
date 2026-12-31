package org.estudely.pathweft

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class AddPersonTabsTest {
    private fun openMyCode() = AddPersonTabs.resume(AddPersonTabsState())

    @Test fun myCodeOpensFirstAndNeverAsksForTheCamera() {
        val state = openMyCode()
        assertEquals(AddPersonTab.MY_CODE, state.tab)
        assertFalse(state.shouldAskNow)
        assertFalse(state.cameraLive)
        assertEquals(AddPersonCameraState.OFF, state.cameraState)
        // Even with the permission already granted, the camera stays off until Scan is chosen.
        val granted = state.copy(permission = CameraPermission.GRANTED, asked = true)
        assertFalse(granted.cameraLive)
        assertEquals(AddPersonCameraState.OFF, granted.cameraState)
    }

    @Test fun firstVisitToScanAsksThePermissionAndShowsNoCameraYet() {
        val state = AddPersonTabs.select(openMyCode(), AddPersonTab.SCAN)
        assertEquals(AddPersonTab.SCAN, state.tab)
        assertTrue(state.shouldAskNow)
        assertFalse(state.cameraLive)
        assertEquals(AddPersonCameraState.NEED_PERMISSION, state.cameraState)
        val asked = AddPersonTabs.markAsked(state)
        assertFalse("asked once, not on every frame", asked.shouldAskNow)
        assertFalse(asked.cameraLive)
    }

    @Test fun onlyOneTapChangesSidesAndTheCameraFollows() {
        val scan = AddPersonTabs.select(openMyCode().copy(permission = CameraPermission.GRANTED, asked = true), AddPersonTab.SCAN)
        assertTrue(scan.cameraLive)
        assertEquals(AddPersonCameraState.LIVE, scan.cameraState)
        val back = AddPersonTabs.select(scan, AddPersonTab.MY_CODE)
        assertEquals(AddPersonTab.MY_CODE, back.tab)
        assertFalse(back.cameraLive)
        assertEquals(AddPersonCameraState.OFF, back.cameraState)
        assertEquals("the grant stays", CameraPermission.GRANTED, back.permission)
        val again = AddPersonTabs.select(back, AddPersonTab.SCAN)
        assertTrue(again.cameraLive)
        assertFalse(again.shouldAskNow)
    }

    @Test fun theCameraRunsOnlyWhileResumedAndOnScan() {
        val scan = AddPersonTabs.select(openMyCode().copy(permission = CameraPermission.GRANTED, asked = true), AddPersonTab.SCAN)
        assertTrue(scan.cameraLive)
        val paused = AddPersonTabs.pause(scan)
        assertFalse(paused.cameraLive)
        assertEquals(AddPersonCameraState.OFF, paused.cameraState)
        val resumed = AddPersonTabs.resume(paused)
        assertTrue(resumed.cameraLive)
        assertEquals(AddPersonCameraState.LIVE, resumed.cameraState)
    }

    @Test fun deniedShowsAllowAgainWhenAndroidStillAsksAndSettingsWhenItDoesNot() {
        val scan = AddPersonTabs.markAsked(AddPersonTabs.select(openMyCode(), AddPersonTab.SCAN))
        val denied = AddPersonTabs.permissionResult(scan, granted = false, canAskAgain = true)
        assertEquals(CameraPermission.DENIED, denied.permission)
        assertFalse(denied.cameraLive)
        assertEquals(AddPersonCameraState.NEED_PERMISSION, denied.cameraState)
        assertFalse("no automatic asking again", denied.shouldAskNow)

        val blocked = AddPersonTabs.permissionResult(scan, granted = false, canAskAgain = false)
        assertEquals(CameraPermission.BLOCKED, blocked.permission)
        assertFalse(blocked.cameraLive)
        assertEquals(AddPersonCameraState.BLOCKED, blocked.cameraState)

        val allowed = AddPersonTabs.permissionResult(denied, granted = true, canAskAgain = true)
        assertTrue(allowed.cameraLive)
        assertEquals(AddPersonCameraState.LIVE, allowed.cameraState)
    }

    @Test fun interruptedPromptAsksAgainOnTheNextVisit() {
        val asked = AddPersonTabs.markAsked(AddPersonTabs.select(openMyCode(), AddPersonTab.SCAN))
        val interrupted = AddPersonTabs.permissionInterrupted(asked)
        assertEquals(CameraPermission.UNKNOWN, interrupted.permission)
        assertTrue(interrupted.shouldAskNow)
    }

    @Test fun returningFromSettingsSyncsThePermission() {
        val blocked = openMyCode().copy(tab = AddPersonTab.SCAN, permission = CameraPermission.BLOCKED, asked = true)
        val stillBlocked = AddPersonTabs.syncPermission(blocked, granted = false, canAskAgain = false)
        assertEquals(CameraPermission.BLOCKED, stillBlocked.permission)
        val canAsk = AddPersonTabs.syncPermission(blocked, granted = false, canAskAgain = true)
        assertEquals(CameraPermission.DENIED, canAsk.permission)
        val granted = AddPersonTabs.syncPermission(blocked, granted = true, canAskAgain = false)
        assertEquals(CameraPermission.GRANTED, granted.permission)
        assertTrue(granted.cameraLive)
        val unknown = AddPersonTabs.syncPermission(
            openMyCode().copy(tab = AddPersonTab.SCAN), granted = false, canAskAgain = false,
        )
        assertEquals("an unasked permission stays unknown", CameraPermission.UNKNOWN, unknown.permission)
        assertTrue(unknown.shouldAskNow)
    }

    @Test fun cameraClosesAfterAReadAndScanAgainReopensIt() {
        val scan = AddPersonTabs.select(openMyCode().copy(permission = CameraPermission.GRANTED, asked = true), AddPersonTab.SCAN)
        val read = AddPersonTabs.codeRead(scan)
        assertFalse(read.cameraLive)
        assertEquals(AddPersonCameraState.STOPPED_AFTER_SCAN, read.cameraState)
        // Selecting Scan again restarts it in one tap.
        val restart = AddPersonTabs.select(read, AddPersonTab.SCAN)
        assertTrue(restart.cameraLive)
        // The expired card's "Scan again" switches from My code to Scan and opens the camera.
        val fromCard = AddPersonTabs.scanAgain(AddPersonTabs.select(read, AddPersonTab.MY_CODE))
        assertEquals(AddPersonTab.SCAN, fromCard.tab)
        assertTrue(fromCard.cameraLive)
        // A failed scan makes the camera live again at once.
        val retry = AddPersonTabs.cameraDone(read)
        assertTrue(retry.cameraLive)
        assertFalse(retry.stoppedAfterRead)
    }

    @Test fun aPhoneWithoutACameraShowsTheMissingStateAndKeepsPasteWorking() {
        val scan = AddPersonTabs.select(openMyCode().copy(permission = CameraPermission.GRANTED, asked = true), AddPersonTab.SCAN)
        val missing = AddPersonTabs.cameraMissing(scan)
        assertFalse(missing.cameraLive)
        assertEquals(AddPersonCameraState.MISSING, missing.cameraState)
        assertEquals("paste stays available on the Scan tab", AddPersonTab.SCAN, missing.tab)
        assertFalse(AddPersonTabs.select(missing, AddPersonTab.MY_CODE).cameraLive)
        assertEquals(AddPersonCameraState.MISSING, AddPersonTabs.select(missing, AddPersonTab.SCAN).cameraState)
    }

    @Test fun ownCodeStaysOnTheServerWhileOnScan() {
        // Switching tabs changes only visibility and the camera; nothing resets the security state.
        val showingCode = openMyCode().copy(permission = CameraPermission.GRANTED, asked = true)
        val onScan = AddPersonTabs.select(showingCode, AddPersonTab.SCAN)
        assertEquals(CameraPermission.GRANTED, onScan.permission)
        assertEquals(true, onScan.resumed)
        assertEquals(AddPersonTab.SCAN, onScan.tab)
        assertEquals(AddPersonTabs.select(onScan, AddPersonTab.MY_CODE).permission, showingCode.permission)
    }

    @Test fun theSameCodeIsNotHandledManyTimesASecond() {
        val gate = ScanRepeatGate(holdMs = 3000L)
        assertTrue(gate.shouldHandle("A", 1000L))
        assertFalse(gate.shouldHandle("A", 1050L))
        assertFalse(gate.shouldHandle("A", 1100L))
        assertFalse(gate.shouldHandle("A", 3999L))
        assertTrue("another code is handled at once", gate.shouldHandle("B", 4000L))
        assertTrue("the same code again after the hold", gate.shouldHandle("A", 7000L))
        gate.reset()
        assertTrue("after a restart the same code is handled again", gate.shouldHandle("A", 7050L))
    }

    @Test fun scanTabIntroSaysCodeAndLink() {
        assertEquals("Scan their code, or paste their link.", PairXmlTexts.text(PairMsg.INTRO_SCAN))
        assertEquals("Let them scan your code, or send your link. Works in person and far apart.", PairXmlTexts.text(PairMsg.INTRO))
    }

    @Test fun inlineScannerReadsEveryPathweftKindSoTheScreenCanSayItIsTheWrongKind() {
        val decoder = QrFrameDecoder.forAddPerson()
        val contact = QrFrameDecoder.CARD_PREFIX + "2/test"
        val invite = QrFrameDecoder.INVITE_LINK_PREFIX + "a".repeat(20)
        val feed = QrFrameDecoder.FEED_PREFIX + "1/test"
        val mailbox = QrFrameDecoder.INVITE_PREFIX + "test"
        val group = QrFrameDecoder.GROUP_INVITE_PREFIX + "test"
        assertTrue(decoder.accepts(contact))
        assertTrue(decoder.accepts(invite))
        assertTrue(decoder.accepts(feed))
        assertTrue(decoder.accepts(mailbox))
        assertTrue(decoder.accepts(group))
        assertEquals(ScannerActivity.KIND_CONTACT, decoder.kindOf(contact))
        assertEquals(ScannerActivity.KIND_INTERNET_INVITE, decoder.kindOf(invite))
        assertEquals(ScannerActivity.KIND_FEED, decoder.kindOf(feed))
        assertEquals(ScannerActivity.KIND_MAILBOX_INVITE, decoder.kindOf(mailbox))
        assertEquals(ScannerActivity.KIND_GROUP_INVITE, decoder.kindOf(group))
        // The old person-only scanner still refuses the other kinds.
        assertFalse(QrFrameDecoder.person().accepts(feed))
    }
}
