package org.estudely.pathweft

import android.content.Intent
import android.os.SystemClock
import androidx.test.platform.app.InstrumentationRegistry
import androidx.test.uiautomator.By
import androidx.test.uiautomator.BySelector
import androidx.test.uiautomator.UiDevice
import androidx.test.uiautomator.Until
import org.junit.After
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.FixMethodOrder
import org.junit.Test
import org.junit.runners.MethodSorters

/**
 * The Apps place on a disposable emulator, without other apps: it opens from the bar, lists the built-in chat, which
 * leads to Chats, and says what it cannot know while the network is off. The review and the page of an app need the
 * approval probes: [AppApprovalUiTest] and [GroupsUiTest] d_ and f_.
 */
@FixMethodOrder(MethodSorters.NAME_ASCENDING)
class AppsUiTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val context = instrumentation.targetContext
    private val device = UiDevice.getInstance(instrumentation)
    private val packageName = context.packageName

    @Before fun prepare() {
        Terms.agree(context)
        Guide.markSeen(context)
        NodeController.initialize(context)
        PathweftService.stopForGood(context)
        await("stopped") { !PathweftService.active && !NodeController.running }
    }

    @After fun leave() {
        device.pressHome()
    }

    private fun await(what: String, condition: () -> Boolean) {
        val deadline = SystemClock.elapsedRealtime() + 15_000
        while (!condition()) {
            check(SystemClock.elapsedRealtime() < deadline) { "Timed out: $what" }
            SystemClock.sleep(100)
        }
    }

    private fun res(name: String): BySelector = By.res(packageName, name)

    private fun openFromTheBar() {
        context.startActivity(Intent(context, MainActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        requireNotNull(device.wait(Until.findObject(res("nav_apps")), 10_000)) { "No Apps in the bar" }.click()
        assertTrue("The Apps place did not open", device.wait(Until.hasObject(res("app_access_list")), 10_000))
    }

    /** The chat is listed as built in, and a tap on it goes to the Chats place. */
    @Test fun a_theBuiltInChatIsListedAndLeadsToChats() {
        openFromTheBar()
        val chat = By.res(packageName, "apps_row").hasDescendant(res("apps_row_title").text(context.getString(R.string.apps_chat)))
        val row = requireNotNull(device.wait(Until.findObject(chat), 5_000)) { "No row for the chat" }
        assertTrue(row.findObject(res("apps_row_text")).text.startsWith(context.getString(R.string.apps_built_in)))
        assertTrue("The bar marks Apps", device.findObject(res("nav_apps")).isSelected)
        row.click()
        assertTrue("Chats did not open", device.wait(Until.hasObject(res("inbox_root")), 10_000))
    }

    /** With the network off the place says that what is kept for each app cannot be seen. */
    @Test fun b_withTheNetworkOffThePlaceSaysWhatItCannotKnow() {
        openFromTheBar()
        assertTrue(device.wait(Until.hasObject(res("apps_note").text(context.getString(R.string.apps_stopped_note))), 5_000))
    }
}
