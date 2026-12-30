package org.estudely.pathweft

import android.app.Activity
import android.app.ActivityManager
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.view.WindowManager
import androidx.test.platform.app.InstrumentationRegistry
import androidx.test.uiautomator.By
import androidx.test.uiautomator.UiDevice
import androidx.test.uiautomator.UiObject2
import androidx.test.uiautomator.Until
import org.json.JSONArray
import org.json.JSONObject
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * The invite-open page (design 4.7) with made-up data through the activity's test hooks: the claimed
 * name shown as a claim, the spoken safety code, Connect only while internet chat is on, the existing-
 * contact variant, a refused hostile intent, and FLAG_SECURE. Compile-only in this job; it runs on a
 * wiped emulator like the other page tests.
 */
class InviteOpenUiTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val context = instrumentation.targetContext
    private val device = UiDevice.getInstance(instrumentation)
    private val packageName = context.packageName
    private val key = "b".repeat(64)
    private val code = "48213 90577 16342 70951 38826 05417" // as the node sends it
    private val spokenCode = "Safety code: 48213, 90577, 16342, 70951, 38826, 05417"
    private val link = "https://pathweft.com/i#n=Maya&i=AQJk9xQ2testbody0123456789"

    @After fun putBack() {
        InviteOpenActivity.picturePreview = null
        InviteOpenActivity.pictureStatus = null
        InviteOpenActivity.pictureContactKeys = null
        InviteOpenActivity.pictureContactNames = null
        InviteOpenActivity.pictureAcceptResult = null
        InviteOpenActivity.pictureAcceptError = null
        InviteOpenActivity.pictureAcceptCount = 0
        InviteOpenActivity.pictureAcceptDelayMs = 0
        InviteOpenActivity.pictureInspectError = null
        InviteOpenActivity.pictureStartCount = 0
        ContactNames.saveOwn(context, "")
    }

    private fun find(what: String, selector: androidx.test.uiautomator.BySelector): UiObject2 {
        device.wait(Until.hasObject(selector), 5000)
        return device.findObject(selector) ?: error("Missing $what")
    }

    private fun text(what: String) = find(what, By.text(what))

    private fun res(name: String) = By.res(packageName, name)

    /** The terms and the guide gate the page like the rest of the app; the test passes them first. */
    private fun passGates() {
        context.getSharedPreferences("terms", Context.MODE_PRIVATE).edit().putInt("agreed", Terms.VERSION).commit()
        context.getSharedPreferences("guide", Context.MODE_PRIVATE).edit().putBoolean("seen", true).commit()
    }

    private fun preview(forKey: String = key) = JSONObject()
        .put("public_key", forKey)
        .put("code", code)
        .put("expires", System.currentTimeMillis() / 1000 + 3600)
        .put("relays", JSONArray(listOf("wss://nos.lol/", "wss://nostr.mom/")))
        .put("new_relays", JSONArray())

    private fun status(state: String, enabled: Boolean) = JSONObject()
        .put("state", state).put("enabled", enabled).put("relays", JSONArray())

    private fun open(intent: Intent): Activity {
        passGates()
        @Suppress("UNCHECKED_CAST")
        return instrumentation.startActivitySync(intent
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK)) as Activity
    }

    /** The link reaches the page only through the memory hand-over, as from the exported trampoline. */
    private fun openLink() = open(InviteLink.parse(link)?.let {
        InviteLinkHandover.hand(it)
        Intent(context, InviteOpenActivity::class.java)
    } ?: error("bad test link"))

    private fun assertSecure(activity: Activity) {
        assertTrue("FLAG_SECURE", activity.window.attributes.flags and WindowManager.LayoutParams.FLAG_SECURE != 0)
    }

    @Test fun namedInviteShowsClaimCodeAndConnectSendsOnce() {
        InviteOpenActivity.picturePreview = preview()
        InviteOpenActivity.pictureStatus = status("on", true)
        InviteOpenActivity.pictureAcceptResult = JSONObject().put("public_key", key)
        val activity = openLink()
        assertSecure(activity)
        find("the invite title", By.textContains("Invite from"))
        find("the claim intro", By.textContains("asks to chat with you over the internet. The name comes from the link, so check the code."))
        find("the spoken safety code", By.desc(spokenCode))
        assertEquals("Maya", find("the name field", res("invite_open_name")).text)
        val connect = text("Connect")
        assertTrue("Connect works while internet chat is on", connect.isEnabled)
        Thread.sleep(600) // A page that opened by itself ignores the first 500 ms on Connect.
        connect.click()
        text("Request sent")
        find("the sent text", By.textContains("approves it."))
        assertEquals(1, InviteOpenActivity.pictureAcceptCount)
    }

    @Test fun internetOffShowsTurnOnCardAndConnectStaysOff() {
        InviteOpenActivity.picturePreview = preview()
        InviteOpenActivity.pictureStatus = status("off", false)
        val activity = openLink()
        assertSecure(activity)
        find("the invite title", By.textContains("Invite from"))
        text("Internet is off in Pathweft. Relays will see your IP address and when you send or check, never the text.")
        text("Turn on")
        assertTrue("Connect is off while internet chat is off", !text("Connect").isEnabled)
    }

    @Test fun existingContactNeedsNoCodeCheck() {
        InviteOpenActivity.picturePreview = preview()
        InviteOpenActivity.pictureStatus = status("on", true)
        InviteOpenActivity.pictureContactKeys = listOf(key)
        InviteOpenActivity.pictureContactNames = mapOf(key to "Maya")
        InviteOpenActivity.pictureAcceptResult = JSONObject().put("public_key", key)
        openLink()
        find("the contact intro", By.textContains("already in your contacts, asks to also chat over the internet."))
        find("the contact card", By.textContains("This is your contact"))
        find("the contact help", By.textContains("so no code check is needed."))
        assertTrue("no safety code grid", device.findObject(res("invite_open_code")) == null)
        assertTrue("no name field", device.findObject(res("invite_open_name")) == null)
    }

    @Test fun hostileActionIsRefusedOnThePage() {
        InviteOpenActivity.picturePreview = preview()
        InviteOpenActivity.pictureStatus = status("on", true)
        // Through the exported trampoline, as a hostile app or browser would arrive.
        passGates()
        instrumentation.startActivitySync(Intent(Intent.ACTION_SEND, Uri.parse(link))
            .setClass(context, InviteLinkEntryActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        text("This is not a working invite link. Ask for a new link, or paste the whole message they sent.")
        assertEquals(0, InviteOpenActivity.pictureAcceptCount)
    }

    @Test fun openingAloneStartsNothingAndStoppedShowsItsOwnTap() {
        InviteOpenActivity.picturePreview = preview()
        InviteOpenActivity.pictureStatus = status("stopped", true)
        openLink()
        text("Pathweft is off.")
        assertEquals("opening the link asked to start nothing", 0, InviteOpenActivity.pictureStartCount)
        text("Turn on Pathweft").click()
        assertEquals(1, InviteOpenActivity.pictureStartCount)
    }

    @Test fun noHandedLinkAfterProcessDeathSaysOpenTheLinkAgain() {
        InviteOpenActivity.picturePreview = preview()
        InviteOpenActivity.pictureStatus = status("on", true)
        InviteLinkHandover.take()
        open(Intent(context, InviteOpenActivity::class.java))
        text("Open the link again.")
        assertEquals(0, InviteOpenActivity.pictureAcceptCount)
    }

    @Test fun aSavedNameAloneNeverHidesTheSafetyCode() {
        InviteOpenActivity.picturePreview = preview()
        InviteOpenActivity.pictureStatus = status("on", true)
        InviteOpenActivity.pictureContactKeys = emptyList()
        InviteOpenActivity.pictureContactNames = mapOf(key to "Maya")
        openLink()
        find("the invite title", By.textContains("Invite from"))
        find("the spoken safety code", By.desc(spokenCode))
        assertEquals("Maya", find("the name field", res("invite_open_name")).text)
    }

    @Test fun aContactByKeyOnlyUsesTheUnnamedTextsNeverTheClaim() {
        InviteOpenActivity.picturePreview = preview()
        InviteOpenActivity.pictureStatus = status("on", true)
        InviteOpenActivity.pictureContactKeys = listOf(key)
        InviteOpenActivity.pictureContactNames = emptyMap()
        openLink()
        text("Invite")
        text("This person is already in your contacts and asks to also chat over the internet.")
        text("This is your contact")
        assertTrue("no safety code grid", device.findObject(res("invite_open_code")) == null)
    }

    @Test fun anAlreadyPendingRequestSaysRequestSentAndWaiting() {
        // Inspect refuses a second exchange while ours is pending: the page says the request is sent.
        // No picturePreview here: inspect must take the error path, not the made-up preview.
        InviteOpenActivity.pictureStatus = status("on", true)
        InviteOpenActivity.pictureInspectError = "internet:already_connected"
        openLink()
        text("Request sent")
        text("You can chat when they approve it. They then appear in your people and chats.")
    }

    @Test fun onlyAnActiveBindingHidesTheSafetyCode() {
        InviteOpenActivity.picturePreview = preview()
        InviteOpenActivity.pictureContactKeys = emptyList()
        InviteOpenActivity.pictureContactNames = emptyMap()
        for (state in listOf("stopped", "setting_up", "not_in_reach", "needs_relay_consent", "waiting_for_contact")) {
            InviteOpenActivity.pictureStatus = status("on", true)
                .put("contacts", JSONArray().put(JSONObject()
                    .put("public_key", key).put("contact", "n1").put("state", state)))
            openLink()
            find("the safety code in state $state", res("invite_open_code"))
            assertTrue("no contact card in state $state",
                device.findObject(By.textContains("already in your contacts")) == null)
        }
        // And an active binding does count as a contact.
        InviteOpenActivity.pictureStatus = status("on", true)
            .put("contacts", JSONArray().put(JSONObject()
                .put("public_key", key).put("contact", "n1").put("state", "active")))
        openLink()
        text("This person is already in your contacts and asks to also chat over the internet.")
        assertTrue("no safety code grid for an active binding",
            device.findObject(res("invite_open_code")) == null)
    }

    @Test fun entryFromNoTaskLeavesPathweftsTaskCleanAndInRecents() {
        InviteOpenActivity.picturePreview = preview()
        InviteOpenActivity.pictureStatus = status("on", true)
        passGates()
        val manager = context.getSystemService(ActivityManager::class.java)
        manager.appTasks.forEach { it.finishAndRemoveTask() }
        device.wait(Until.gone(By.text("Invite from")), 3000)
        context.startActivity(Intent(Intent.ACTION_VIEW, Uri.parse(link))
            .setClass(context, InviteLinkEntryActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
        find("the invite title", By.textContains("Invite from"))
        val clean = manager.appTasks.any { task ->
            val base = task.taskInfo?.baseIntent
            base?.data == null && base != null &&
                base.flags and Intent.FLAG_ACTIVITY_EXCLUDE_FROM_RECENTS == 0
        }
        assertTrue("Pathweft task has a clean base intent and stays in recents", clean)
    }

    @Test fun aSecondIntentWithNothingHandedLeavesThePageAsItIs() {
        InviteOpenActivity.picturePreview = preview()
        InviteOpenActivity.pictureStatus = status("on", true)
        openLink()
        find("the invite title", By.textContains("Invite from"))
        // As after process death: onCreate took the link, then onNewIntent arrives with nothing handed.
        InviteLinkHandover.take()
        context.startActivity(Intent(context, InviteOpenActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP))
        device.waitForIdle()
        find("the safety code still there", res("invite_open_code"))
    }

    @Test fun aClaimTooCloseToAnotherContactIsLeftOutWarnedAndRefused() {
        InviteOpenActivity.picturePreview = preview()
        InviteOpenActivity.pictureStatus = status("on", true)
        val other = "c".repeat(64)
        InviteOpenActivity.pictureContactKeys = listOf(other)
        InviteOpenActivity.pictureContactNames = mapOf(other to "Maya")
        openLink()
        // An empty EditText reports its hint as its text.
        val fieldText = find("the name field", res("invite_open_name")).text
        assertTrue("field left empty (hint shown): $fieldText",
            fieldText.isEmpty() || fieldText == context.getString(R.string.internet_name))
        find("the different-key warning", By.textContains("already have a contact called"))
        find("the name field", res("invite_open_name")).text = "Maya"
        Thread.sleep(600)
        text("Connect").click()
        assertEquals("nothing was sent for the refused name", 0, InviteOpenActivity.pictureAcceptCount)
    }

    @Test fun failedAcceptStaysOnThePageWithTheError() {
        InviteOpenActivity.picturePreview = preview()
        InviteOpenActivity.pictureStatus = status("on", true)
        InviteOpenActivity.pictureAcceptError = "internet:already_connected"
        openLink()
        Thread.sleep(600)
        val connect = text("Connect")
        connect.click()
        text("You are already connected with this person over the internet.")
        assertTrue("Connect is usable again", text("Connect").isEnabled)
        assertEquals(1, InviteOpenActivity.pictureAcceptCount)
    }

    /** Connect enabled, waiting up to 5 s: after a recreation it may take a status read to enable. */
    private fun waitConnectEnabled() {
        val connect = device.wait(Until.findObject(By.text("Connect").enabled(true)), 5000)
        assertTrue("Connect becomes enabled within 5 s", connect != null)
    }

    private fun recreate(activity: Activity) {
        instrumentation.runOnMainSync { activity.recreate() }
        device.waitForIdle()
    }

    @Test fun recreateBeforeTheGateGoesThroughTheGateAgain() {
        InviteOpenActivity.picturePreview = preview()
        InviteOpenActivity.pictureStatus = status("on", true)
        // Nothing agreed yet: the terms dialog is the gate, and recreation must not skip it.
        context.getSharedPreferences("terms", Context.MODE_PRIVATE).edit().remove("agreed").commit()
        context.getSharedPreferences("guide", Context.MODE_PRIVATE).edit().remove("seen").commit()
        InviteLinkHandover.hand(InviteLink.parse(link)!!)
        @Suppress("UNCHECKED_CAST")
        val activity = instrumentation.startActivitySync(Intent(context, InviteOpenActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK)) as Activity
        text("Before you start")
        recreate(activity)
        text("Before you start")
        assertTrue("inspect never began", device.findObject(res("invite_open_code")) == null)
        passGates()
    }

    @Test fun recreateKeepsPreviewAndTypedName() {
        InviteOpenActivity.picturePreview = preview()
        InviteOpenActivity.pictureStatus = status("on", true)
        val activity = openLink()
        find("the name field", res("invite_open_name")).text = "Ravi"
        recreate(activity)
        find("the safety code after recreation", res("invite_open_code"))
        assertEquals("Ravi", find("the name field", res("invite_open_name")).text)
    }

    @Test fun recreateAfterRequestSentStaysSent() {
        InviteOpenActivity.picturePreview = preview()
        InviteOpenActivity.pictureStatus = status("on", true)
        InviteOpenActivity.pictureAcceptResult = JSONObject().put("public_key", key)
        val activity = openLink()
        find("the name field", res("invite_open_name")).text = "Ravi"
        Thread.sleep(600)
        text("Connect").click()
        text("Request sent")
        recreate(activity)
        text("Request sent")
        find("the sent text", By.textContains("approves it."))
    }

    @Test fun delayedConnectErrorAcrossRecreationShowsAndPollingContinues() {
        InviteOpenActivity.picturePreview = preview()
        InviteOpenActivity.pictureStatus = status("on", true)
        InviteOpenActivity.pictureAcceptError = "internet:busy"
        InviteOpenActivity.pictureAcceptDelayMs = 2500
        val activity = openLink()
        Thread.sleep(600)
        text("Connect").click()
        recreate(activity)
        // The delayed answer is taken over by the recreated page: error shown, Connect offered again.
        text("Pathweft is busy. Wait a moment and try again.")
        waitConnectEnabled()
        // And the poll still runs: a later status change reaches the page.
        InviteOpenActivity.pictureStatus = status("off", false)
        text("Internet is off in Pathweft. Relays will see your IP address and when you send or check, never the text.")
    }

    @Test fun recreateWithAnErrorStaysOnTheError() {
        InviteOpenActivity.picturePreview = preview()
        InviteOpenActivity.pictureStatus = status("on", true)
        InviteOpenActivity.pictureAcceptError = "internet:busy"
        val activity = openLink()
        Thread.sleep(600)
        text("Connect").click()
        text("Pathweft is busy. Wait a moment and try again.")
        recreate(activity)
        text("Pathweft is busy. Wait a moment and try again.")
        waitConnectEnabled()
    }

    @Test fun secondLinkAfterAContactInviteShowsNoNameOfTheFirst() {
        val other = "d".repeat(64)
        InviteOpenActivity.picturePreview = preview()
        InviteOpenActivity.pictureStatus = status("on", true)
        InviteOpenActivity.pictureContactKeys = listOf(key)
        InviteOpenActivity.pictureContactNames = mapOf(key to "Maya")
        InviteOpenActivity.pictureAcceptResult = JSONObject().put("public_key", key)
        InviteOpenActivity.pictureAcceptDelayMs = 3000
        openLink()
        find("the contact card", By.textContains("This is your contact"))
        Thread.sleep(600)
        text("Connect").click()
        // While that answer is pending, a second link arrives: a stranger claiming to be Ravi.
        InviteOpenActivity.picturePreview = preview(other)
        InviteOpenActivity.pictureContactKeys = emptyList()
        InviteOpenActivity.pictureContactNames = emptyMap()
        InviteLinkHandover.hand(InviteLink.parse("https://pathweft.com/i#n=Ravi&i=AQJk9xQ2secondbody0123456789")!!)
        context.startActivity(Intent(context, InviteOpenActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP))
        find("the second invite title", By.textContains("Invite from"))
        find("the safety code of the second invite", res("invite_open_code"))
        assertEquals("Ravi", find("the name field", res("invite_open_name")).text)
        assertTrue("no name of the first person",
            device.findObject(By.textContains("This is your contact")) == null &&
                device.findObject(By.textContains("Maya")) == null)
        // The first answer arrives late: it must not redraw this page.
        Thread.sleep(3500)
        device.waitForIdle()
        find("the safety code of the second invite still", res("invite_open_code"))
    }

    @Test fun aClaimWithNoReadableFormCountsAsNoNameInTheTitle() {
        passGates()
        InviteOpenActivity.picturePreview = preview()
        InviteOpenActivity.pictureStatus = status("on", true)
        // A name of only a zero-width non-joiner: nothing readable, so the title stays unnamed.
        InviteLinkHandover.hand(InviteLink.parse("https://pathweft.com/i#n=%E2%80%8C&i=AQJk9xQ2testbody0123456789")!!)
        @Suppress("UNCHECKED_CAST")
        val activity = instrumentation.startActivitySync(Intent(context, InviteOpenActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK)) as Activity
        text("Invite")
        find("the safety code", res("invite_open_code"))
        recreate(activity)
        text("Invite")
    }

    @Test fun delayedConnectSuccessIsTakenOverAfterRecreation() {
        InviteOpenActivity.picturePreview = preview()
        InviteOpenActivity.pictureStatus = status("on", true)
        InviteOpenActivity.pictureAcceptResult = JSONObject().put("public_key", key)
        InviteOpenActivity.pictureAcceptDelayMs = 2500
        val activity = openLink()
        Thread.sleep(600)
        text("Connect").click()
        recreate(activity)
        text("Request sent")
    }

    @Test fun newRelaysSentenceShowsBeforeConnect() {
        InviteOpenActivity.picturePreview = preview().put("new_relays", JSONArray(listOf("wss://new.example/")))
        InviteOpenActivity.pictureStatus = status("on", true)
        openLink()
        text("New relays will be checked and added to your list.")
    }

    @Test fun aClaimLikeThisPhonesOwnNameIsLeftOutWarnedAndRefused() {
        ContactNames.saveOwn(context, "Maya", )
        InviteOpenActivity.picturePreview = preview()
        InviteOpenActivity.pictureStatus = status("on", true)
        InviteOpenActivity.pictureContactKeys = emptyList()
        InviteOpenActivity.pictureContactNames = emptyMap()
        openLink()
        val fieldText = find("the name field", res("invite_open_name")).text
        assertTrue("field left empty (hint shown): $fieldText",
            fieldText.isEmpty() || fieldText == context.getString(R.string.internet_name))
        text("This is your own name. Give this person another name.")
        find("the name field", res("invite_open_name")).text = "Maya"
        Thread.sleep(600)
        text("Connect").click()
        assertEquals("nothing was sent for the refused name", 0, InviteOpenActivity.pictureAcceptCount)
    }
}
