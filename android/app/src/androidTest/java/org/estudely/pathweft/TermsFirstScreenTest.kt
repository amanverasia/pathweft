package org.estudely.pathweft

import android.content.Intent
import android.os.ParcelFileDescriptor
import androidx.test.platform.app.InstrumentationRegistry
import androidx.test.uiautomator.By
import androidx.test.uiautomator.BySelector
import androidx.test.uiautomator.Direction
import androidx.test.uiautomator.UiDevice
import androidx.test.uiautomator.UiObject2
import androidx.test.uiautomator.Until
import org.junit.After
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test

/** The first question in a small window with large text: testers could not reach "I agree" (0.3.22). */
class TermsFirstScreenTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val context = instrumentation.targetContext
    private val device = UiDevice.getInstance(instrumentation)

    private fun shell(command: String) = ParcelFileDescriptor.AutoCloseInputStream(
        instrumentation.uiAutomation.executeShellCommand(command)).use { it.readBytes() }

    @Before fun smallWindowLargeText() {
        assertTrue(context.getSharedPreferences("terms", 0).edit().clear().commit())
        shell("wm size 640x960") // 320 x 480 dp
        shell("wm density 320")
        shell("settings put system font_scale 2.0")
        Thread.sleep(3000)
    }

    @After fun restore() {
        InviteOpenActivity.picturePreview = null
        InviteOpenActivity.pictureStatus = null
        shell("am start -a android.intent.action.MAIN -c android.intent.category.HOME")
        shell("wm size reset")
        shell("wm density reset")
        shell("settings put system font_scale 1.0")
        Terms.agree(context)
    }

    private fun res(name: String) = By.res(context.packageName, name)

    private fun find(selector: BySelector, what: String): UiObject2 =
        device.wait(Until.findObject(selector), 15_000) ?: error("Missing $what")

    private fun picture(name: String) {
        Thread.sleep(1000)
        assertTrue(device.takeScreenshot(java.io.File(context.getExternalFilesDir(null), "new-invite-$name.png")))
    }

    /** As a tapped link does: through the exported trampoline. The invite is made up. */
    private fun openInvite() = context.startActivity(Intent(Intent.ACTION_VIEW,
        android.net.Uri.parse("https://pathweft.com/i#n=Maya&i=AQJk9xQ2testbody0123456789"))
        .setClassName(context, InviteLinkEntryActivity::class.java.name).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))

    private fun buttonsOnTheScreen() {
        val screen = android.graphics.Rect(0, 0, device.displayWidth, device.displayHeight)
        for ((id, words) in listOf("button2" to "Close", "button1" to "I agree")) {
            val bounds = find(By.res("android", id), words).visibleBounds
            assertTrue("$words is outside the screen or cut off: $bounds", screen.contains(bounds) && bounds.height() >= 96)
        }
    }

    @Test fun anInviteAsksFirstThenShowsTheGuideAndTheInvite() {
        assertTrue(context.getSharedPreferences("guide", 0).edit().clear().commit())
        InviteOpenActivity.picturePreview = org.json.JSONObject()
            .put("public_key", "b".repeat(64)).put("code", "48213 90577 16342 70951 38826 05417")
            .put("expires", System.currentTimeMillis() / 1000 + 3600)
            .put("relays", org.json.JSONArray()).put("new_relays", org.json.JSONArray())
        InviteOpenActivity.pictureStatus = org.json.JSONObject()
            .put("state", "off").put("enabled", false).put("relays", org.json.JSONArray())
        // The invite page is kept out of screenshots; this test lifts that for its own picture.
        var page: android.app.Activity? = null
        val watch = androidx.test.runner.lifecycle.ActivityLifecycleCallback { activity, _ ->
            if (activity is InviteOpenActivity) page = activity
        }
        val monitor = androidx.test.runner.lifecycle.ActivityLifecycleMonitorRegistry.getInstance()
        monitor.addLifecycleCallback(watch)
        try {
            openInvite()
            find(By.text("Before you start"), "the question")
            buttonsOnTheScreen()
            picture("ask")
            find(By.res("android", "button2"), "Close").click()
            assertTrue("the page stays", device.wait(Until.gone(By.pkg(context.packageName).depth(0)), 10_000))
            assertTrue(!Terms.agreed(context))
            openInvite()
            find(By.text("Before you start"), "the question again")
            buttonsOnTheScreen()
            find(By.res("android", "button1"), "I agree").click()
            find(By.text("Welcome to Pathweft"), "the guide")
            picture("guide")
            find(By.text("Skip"), "Skip").click()
            find(By.textContains("Invite from"), "the invite")
            instrumentation.runOnMainSync {
                page?.window?.clearFlags(android.view.WindowManager.LayoutParams.FLAG_SECURE)
            }
            picture("page")
        } finally {
            monitor.removeLifecycleCallback(watch)
        }
    }

    @Test fun bothButtonsStayOnTheScreenAndWork() {
        context.startActivity(Intent(context, MainActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        find(By.text("Before you start"), "the question")
        val screen = android.graphics.Rect(0, 0, device.displayWidth, device.displayHeight)
        for ((id, words) in listOf("button2" to "Close", "button1" to "I agree")) {
            val button = find(By.res("android", id), words)
            val bounds = button.visibleBounds
            assertTrue("$words is outside the screen: $bounds", screen.contains(bounds))
            // 48 dp at density 320: a button that is cut off is lower than this.
            assertTrue("$words is cut off: $bounds", bounds.height() >= 96)
            assertTrue("$words cannot be tapped", button.isClickable && button.isEnabled)
        }
        // The links stand after the text and are reached by scrolling.
        repeat(12) {
            if (!device.hasObject(res("privacy_open"))) device.findObject(res("safe_scroll"))?.scroll(Direction.DOWN, 0.8f)
        }
        find(res("privacy_open"), "the privacy link")
        find(By.res("android", "button1"), "I agree").click()
        // Android handles the tap a moment later. The title cannot tell: it has scrolled out of sight already.
        val until = System.currentTimeMillis() + 10_000
        while (!Terms.agreed(context) && System.currentTimeMillis() < until) Thread.sleep(100)
        assertTrue("I agree did nothing", Terms.agreed(context))
        assertTrue("the question stays", device.wait(Until.gone(By.res("android", "button1")), 10_000))
    }
}
