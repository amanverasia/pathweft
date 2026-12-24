package org.estudely.pathweft

import android.content.Intent
import androidx.test.platform.app.InstrumentationRegistry
import androidx.test.uiautomator.By
import androidx.test.uiautomator.BySelector
import androidx.test.uiautomator.UiDevice
import androidx.test.uiautomator.UiObject2
import androidx.test.uiautomator.Until
import org.json.JSONArray
import org.json.JSONObject
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test

/** The Together page with a made-up own card through its test hook, so no node is needed. */
class TogetherUiTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val context = instrumentation.targetContext
    private val device = UiDevice.getInstance(instrumentation)
    private val packageName = context.packageName
    private var savedOwn: String? = null

    @Before fun launch() {
        savedOwn = ContactNames.own(context)
        ContactNames.saveOwn(context, "Maya")
        TogetherActivity.pictureCard = JSONObject()
            .put("qr", JSONArray(List(21) { "1".repeat(21) }))
            .put("card", "made-up card text")
        context.startActivity(Intent(context, TogetherActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        find(By.res(packageName, "together_qr"))
    }

    @After fun putBack() {
        TogetherActivity.pictureCard = null
        if (savedOwn == null) ContactNames.saveOwn(context, "") else ContactNames.saveOwn(context, savedOwn!!)
        device.pressBack()
    }

    private fun find(selector: BySelector): UiObject2 =
        device.wait(Until.findObject(selector), 10_000) ?: error("Missing $selector")

    @Test fun showsOwnCodeNameIntroNoteAndScanButton() {
        find(By.text("We’re together"))
        find(By.text("Let them scan your code, then scan theirs."))
        find(By.desc("Your contact QR code"))
        assertEquals("Maya", find(By.res(packageName, "together_name")).text)
        find(By.text("Change name"))
        assertEquals("made-up card text", find(By.res(packageName, "together_card_text")).text)
        val scan = find(By.res(packageName, "together_scan"))
        assertEquals("Scan their code", scan.contentDescription)
        assertTrue(scan.isEnabled)
        find(By.text("Scanning in person is what shows you have the right person."))
    }

    @Test fun copyPutsTheCardTextOnTheClipboard() {
        find(By.res(packageName, "together_copy")).click()
        device.waitForIdle()
        var copied: String? = null
        instrumentation.runOnMainSync {
            val clipboard = context.getSystemService(android.content.ClipboardManager::class.java)
            copied = clipboard.primaryClip?.getItemAt(0)?.text?.toString()
        }
        assertEquals("made-up card text", copied)
    }

    @Test fun changeOpensTheOwnNameDialog() {
        find(By.res(packageName, "together_change")).click()
        find(By.text("Your name on the card"))
        device.pressBack()
        device.waitForIdle()
        find(By.res(packageName, "together_scan"))
    }
}
