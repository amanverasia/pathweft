package org.estudely.pathweft

import android.content.Intent
import androidx.test.platform.app.InstrumentationRegistry
import androidx.test.uiautomator.By
import androidx.test.uiautomator.BySelector
import androidx.test.uiautomator.UiDevice
import androidx.test.uiautomator.UiObject2
import androidx.test.uiautomator.Until
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test

/** A wiped emulator, with internet chat left off throughout. */
class AddPersonUiTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val context = instrumentation.targetContext
    private val device = UiDevice.getInstance(instrumentation)

    @Before fun launch() {
        context.startActivity(Intent(context, AddPersonActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        find(By.text("In person"))
    }

    @After fun leave() {
        device.pressBack()
    }

    private fun find(selector: BySelector): UiObject2 =
        device.wait(Until.findObject(selector), 10_000) ?: error("Missing $selector")

    private fun row(title: String) = find(By.descStartsWith("$title, "))

    private fun button(id: String, label: String): UiObject2 {
        val button = find(By.res("android", id))
        assertTrue("Expected $label on $id", button.text.equals(label, ignoreCase = true))
        return button
    }

    @Test fun internetOffOffersAnEnabledInviteBeforeCards() {
        val invite = row("Invite someone")
        assertTrue(invite.isEnabled)
        assertTrue(invite.visibleBounds.top < row("Scan a QR code").visibleBounds.top)
        row("Paste a card or invite")
        row("Show my card")
        find(By.text("Over the internet"))
        find(By.desc("Internet chat, Off"))
        assertFalse(device.hasObject(By.descStartsWith("Turn on internet chat, ")))
    }

    @Test fun cancellingTheExplanationLeavesInternetChatOff() {
        row("Invite someone").click()
        val title = By.text("Use internet relays?")
        find(title)
        button("button1", "Turn on")
        button("button2", "Cancel").click()
        assertTrue(device.wait(Until.gone(title), 5000))
        assertTrue(row("Invite someone").isEnabled)
        find(By.desc("Internet chat, Off"))
        assertFalse(NodeController.internet?.enabled == true)
    }

    @Test fun pasteDialogAcceptsACardOrInvite() {
        row("Paste a card or invite").click()
        val field = By.res(context.packageName, "contact_card_input")
        assertEquals("pathweft:…", find(field).text)
        find(By.res("android", "alertTitle").text("Paste a card or invite"))
        button("button1", "Check")
        button("button3", "Scan")
        button("button2", "Cancel").click()
        assertTrue(device.wait(Until.gone(field), 5000))
    }
}
