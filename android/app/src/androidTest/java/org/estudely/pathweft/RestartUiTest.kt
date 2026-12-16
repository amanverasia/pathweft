package org.estudely.pathweft

import android.app.Activity
import android.app.KeyguardManager
import android.content.Intent
import android.widget.Switch
import androidx.test.platform.app.InstrumentationRegistry
import androidx.test.uiautomator.*
import org.json.JSONArray
import org.json.JSONObject
import org.junit.After
import org.junit.Assert.*
import org.junit.Before
import org.junit.Test

/**
 * The Secure sessions screen with rows shaped like the node's `sessions` answer (`Sessions::sessions` in
 * `crates/pathweft-node/src/sessions.rs`). Android keeps forward secrecy off, so a real node never produces
 * these rows here; the network is never started. Run on a disposable emulator.
 */
class RestartUiTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val context = instrumentation.targetContext
    private val device = UiDevice.getInstance(instrumentation)
    private lateinit var activity: Activity
    private val alice = "a1".repeat(32)
    private val bob = "b2".repeat(32)

    @Before fun open() {
        device.wakeUp()
        val keyguard = context.getSystemService(KeyguardManager::class.java)
        if (keyguard.isKeyguardLocked && !keyguard.isDeviceSecure) device.pressMenu()
        activity = instrumentation.startActivitySync(
            Intent(context, SettingsActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        device.waitForIdle()
    }

    @After fun close() {
        instrumentation.runOnMainSync { activity.finish() }
    }

    private fun rows(): SessionsView = SecureSessions.parse(JSONObject().put("forward_secrecy", true).put("sessions", JSONArray()
        .put(JSONObject().put("id", alice).put("conversation", "secure").put("session", "established")
            .put("strict_restart", true).put("peer_silent", false).put("restart_pending", JSONObject.NULL)
            .put("restart_request", JSONObject().put("first_flight", "fallback").put("received_ms", 1_763_700_000_000L).put("approved", false))
            .put("restarts", JSONArray().put(JSONObject().put("seq", 1).put("at_ms", 1_763_600_000_000L).put("how", "confirmed").put("first_flight", "hello"))))
        .put(JSONObject().put("id", bob).put("conversation", "secure").put("session", "established")
            .put("strict_restart", false).put("peer_silent", true).put("restart_pending", JSONObject().put("first_flight", "hello").put("since_ms", 1_763_700_000_000L))
            .put("restart_request", JSONObject.NULL).put("restarts", JSONArray()))))

    private fun show(view: SessionsView, notices: List<Notice> = emptyList()) {
        instrumentation.runOnMainSync { SecureSessionDialogs(activity).render(view, notices) }
        assertNotNull("Secure sessions dialog", device.wait(Until.findObject(By.text("Secure sessions")), 5000))
    }

    private fun find(selector: BySelector, what: String): UiObject2 {
        device.wait(Until.hasObject(selector), 5000)
        device.findObject(selector)?.let { return it }
        // The dialog content scrolls; bring the object into view.
        UiScrollable(UiSelector().scrollable(true)).flingForward()
        return device.wait(Until.findObject(selector), 5000) ?: error("Missing $what")
    }

    /** Dialog buttons may be drawn in capitals, so they are found by the framework's stable IDs. */
    private fun dialogButton(which: String, label: String): UiObject2 {
        val button = device.wait(Until.findObject(By.res("android", which)), 5000) ?: error("Missing button $label")
        assertTrue("$which is ${button.text}, expected $label", button.text.equals(label, ignoreCase = true))
        return button
    }

    @Test fun noRowsWhileStoppedSaysSoAndShowsNoControls() {
        show(SessionsView.DISABLED)
        val line = device.wait(Until.findObject(By.res(context.packageName, "secure_sessions_disabled")), 5000)
        assertEquals(RestartWording.STOPPED, line?.text)
        assertFalse(device.hasObject(By.clazz(Switch::class.java.name)))
        assertFalse(device.hasObject(By.res(context.packageName, "restart_request_review")))
    }

    @Test fun rowsShowStrictModeRequestSilenceAndHistory() {
        show(rows(), listOf(Notice(alice, "request_expired", 1, "An older notice")))
        assertNotNull(find(By.text("An older notice"), "notice"))
        assertNotNull(find(By.res(context.packageName, "restart_notices_clear"), "clear notices"))
        val switches = device.findObjects(By.clazz(Switch::class.java.name))
        assertEquals(2, switches.size)
        assertTrue("alice is strict", switches[0].isChecked)
        assertFalse("bob is not strict", switches[1].isChecked)
        assertNotNull(find(By.textContains("Restart request waiting for your answer"), "request line"))
        assertNotNull(find(By.textContains(RestartWording.PEER_SILENT.take(40)), "peer silent line"))
        assertNotNull(find(By.textContains("not confirmed yet"), "pending line"))
        assertNotNull(find(By.textContains("was restarted"), "history marker"))
        // Only the contact with an unanswered request gets the answer button.
        assertEquals(1, device.findObjects(By.res(context.packageName, "restart_request_review")).size)
    }

    @Test fun answerPromptExplainsAndRejectAsksAgain() {
        show(rows())
        find(By.res(context.packageName, "restart_request_review"), "answer button").click()
        assertNotNull(device.wait(Until.findObject(By.text(RestartWording.APPROVE_TITLE)), 5000))
        val message = find(By.res(context.packageName, "restart_request_message"), "prompt message")
        assertTrue(message.text.contains("Compare the verification code below"))
        assertNotNull(find(By.textContains(RestartWording.FALLBACK_NOTE.take(30)), "fallback note"))
        // The network is stopped, so the code lookup ends with a message, never a made-up code.
        assertNotNull(device.wait(Until.findObject(By.res(context.packageName, "restart_request_code")), 5000))
        dialogButton("button1", "Approve")
        dialogButton("button3", "Later")
        dialogButton("button2", "Reject…").click()
        assertNotNull(device.wait(Until.findObject(By.text(RestartWording.REJECT_TITLE)), 5000))
        assertNotNull(find(By.textContains("The contact is not told"), "reject explanation"))
        dialogButton("button1", "Reject")
        dialogButton("button2", "Cancel").click()
        assertTrue(device.wait(Until.gone(By.text(RestartWording.REJECT_TITLE)), 5000))
    }

    @Test fun turningStrictOffWithARequestWaitingAsksFirst() {
        show(rows())
        val switches = device.findObjects(By.clazz(Switch::class.java.name))
        switches[0].click()
        assertNotNull(device.wait(Until.findObject(By.text("Turn strict mode off?")), 5000))
        assertNotNull(find(By.textContains("without your approval"), "strict-off warning"))
        dialogButton("button1", "Turn off")
        dialogButton("button2", "Cancel").click()
        assertTrue(device.wait(Until.gone(By.text("Turn strict mode off?")), 5000))
        // Cancelled: the switch still shows the node's value. The Secure sessions dialog can be missing from the
        // accessibility tree for a moment after the warning closes, so wait for both switches to be back.
        val after = device.wait(Until.findObjects(By.clazz(Switch::class.java.name)), 5000)
        assertEquals("switches after Cancel", 2, after?.size)
        assertTrue("alice is still strict", after!![0].isChecked)
    }

    @Test fun aSwitchNeverShowsAValueTheNodeDidNotReport() {
        show(rows())
        // Bob is not strict and has no request: the tap goes straight to the node, which is stopped here.
        device.findObjects(By.clazz(Switch::class.java.name))[1].click()
        // The screen is redrawn from the node's rows (none while stopped): no switch is left showing "on" for bob.
        assertNotNull(device.wait(Until.findObject(By.res(context.packageName, "secure_sessions_disabled")), 10000))
        assertFalse(device.hasObject(By.clazz(Switch::class.java.name)))
    }
}
