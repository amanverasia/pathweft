package org.estudely.pathweft

import android.content.ClipData
import android.content.ClipboardManager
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
        find(By.descStartsWith("We’re together, "))
    }

    @After fun leave() {
        device.pressBack()
    }

    private fun find(selector: BySelector): UiObject2 =
        device.wait(Until.findObject(selector), 10_000) ?: error("Missing $selector")

    private fun row(title: String) = find(By.descStartsWith("$title, "))

    @Test fun twoChoicesThenGotAnInviteAndInternetChat() {
        val together = row("We’re together")
        val far = row("We’re far apart")
        assertTrue(together.visibleBounds.top < far.visibleBounds.top)
        assertEquals("We’re far apart, Send an invite link. Asks to turn on internet chat first.",
            device.findObject(By.descStartsWith("We’re far apart, ")).contentDescription)
        val got = row("I got an invite")
        assertEquals("I got an invite, Open the link they sent, or paste their message here.", got.contentDescription)
        assertTrue(far.visibleBounds.top < got.visibleBounds.top)
        assertFalse(device.hasObject(By.descStartsWith("Scan a QR code, ")))
        assertFalse(device.hasObject(By.descStartsWith("Show my card, ")))
        find(By.desc("Internet chat, Off"))
    }

    @Test fun cancellingTheExplanationLeavesInternetChatOff() {
        row("We’re far apart").click()
        val title = By.text("Turn on internet chat?")
        find(title)
        find(By.text("Turn on"))
        find(By.text("Read more")).click()
        find(By.text("Show less")).click()
        find(By.text("Read more"))
        find(By.text("Not now")).click()
        assertTrue(device.wait(Until.gone(title), 5000))
        assertTrue(row("We’re far apart").isEnabled)
        find(By.desc("Internet chat, Off"))
        assertFalse(NodeController.internet?.enabled == true)
    }

    @Test fun gotAnInviteWithNothingUsableOpensThePasteSheet() {
        context.getSystemService(ClipboardManager::class.java)
            .setPrimaryClip(ClipData.newPlainText("test", "just some words"))
        row("I got an invite").click()
        val field = By.res(context.packageName, "contact_card_input")
        assertEquals("pathweft:…", find(field).text)
        find(By.res("android", "alertTitle").text("Paste a card or invite"))
        find(By.res("android", "button1"))
        find(By.res("android", "button2")).click()
        assertTrue(device.wait(Until.gone(field), 5000))
    }
}
