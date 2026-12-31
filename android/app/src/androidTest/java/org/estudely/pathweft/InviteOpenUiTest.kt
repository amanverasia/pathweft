package org.estudely.pathweft

import android.app.Activity
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.view.WindowManager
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
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** The far-apart Invite screen (picture 3, phone 1) with made-up native answers; compile-only here. */
class InviteOpenUiTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val context = instrumentation.targetContext
    private val device = UiDevice.getInstance(instrumentation)
    private val packageName = context.packageName
    private val key = "b".repeat(128)
    private val code = "48213 90577 16342 70951 38826 05417"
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
        InviteOpenActivity.picturePendingOutgoing = null
        InviteOpenActivity.visibleContact = null
        InviteOpenActivity.pictureStartCount = 0
        ContactNames.saveOwn(context, "")
    }

    private fun find(what: String, selector: BySelector): UiObject2 {
        device.wait(Until.hasObject(selector), 5000)
        return device.findObject(selector) ?: error("Missing $what: $selector")
    }

    private fun res(name: String) = By.res(packageName, name)

    private fun passGates() {
        context.getSharedPreferences("terms", Context.MODE_PRIVATE).edit().putInt("agreed", Terms.VERSION).commit()
        context.getSharedPreferences("guide", Context.MODE_PRIVATE).edit().putBoolean("seen", true).commit()
    }

    private fun preview(forKey: String = key, expires: Long = System.currentTimeMillis() / 1000 + 7200) = JSONObject()
        .put("public_key", forKey)
        .put("contact", "n1")
        .put("code", code)
        .put("expires", expires)
        .put("relays", JSONArray(listOf("wss://relay.damus.io/", "wss://nos.lol/")))
        .put("new_relays", JSONArray())

    private fun status(state: String, enabled: Boolean) = JSONObject()
        .put("state", state).put("enabled", enabled).put("relays", JSONArray())

    private fun open(intent: Intent): Activity {
        passGates()
        @Suppress("UNCHECKED_CAST")
        return instrumentation.startActivitySync(intent
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK)) as Activity
    }

    private fun openLink(): Activity = open(InviteLink.parse(link)?.let {
        InviteLinkHandover.hand(it)
        Intent(context, InviteOpenActivity::class.java)
    } ?: error("bad test link"))

    private fun assertSecure(activity: Activity) {
        assertTrue("FLAG_SECURE", activity.window.attributes.flags and WindowManager.LayoutParams.FLAG_SECURE != 0)
    }

    @Test fun namedInviteShowsClaimCodeNameSendAndPlainExpiry() {
        InviteOpenActivity.picturePreview = preview()
        InviteOpenActivity.pictureStatus = status("on", true)
        InviteOpenActivity.pictureAcceptResult = JSONObject().put("public_key", key)
        val activity = openLink()
        assertSecure(activity)
        find("the invite title", By.textContains("Invite from"))
        find("the claim intro", By.textContains("wants to connect over Pathweft"))
        find("the spoken safety code", By.desc(spokenCode))
        assertEquals("Maya", find("the name field", res("invite_open_name")).text)
        find("the send button", res("pair_invite_send"))
        find("the pending note", By.text("They need to approve before you are connected."))
        find("plain expiry and relays", By.text("Ends in 1 h · Relays: relay.damus.io, nos.lol"))
        val send = find("Send connection request", By.text("Send connection request"))
        assertTrue(send.isEnabled)
        Thread.sleep(600)
        send.click()
        find("Request sent", By.text("Request sent"))
        find("the waiting text", By.textContains("Waiting for"))
        assertEquals(1, InviteOpenActivity.pictureAcceptCount)
        assertTrue("tapped link has no clipboard line", device.findObject(res("invite_open_from_clipboard")) == null)
        // Approval changes the page by itself, and finishing changes it to Connected with Message and Done.
        InviteOpenActivity.picturePendingOutgoing = JSONObject()
            .put("pending", JSONArray()).put("finishing", JSONArray())
            .put("ready", JSONArray().put(JSONObject()
                .put("invite_id", "d".repeat(64)).put("contact", "n1").put("public_key", key)
                .put("name", "Maya").put("code", code)
                .put("expires", System.currentTimeMillis() / 1000 + 86_400)
                .put("already_contact", false).put("status", "ready_to_finish")))
        find("approved heading", By.textContains("approved your request"))
        find("confirm the safety code", res("pair_invite_confirm_code"))
        InviteOpenActivity.picturePendingOutgoing = JSONObject()
            .put("pending", JSONArray()).put("ready", JSONArray()).put("finishing", JSONArray())
        InviteOpenActivity.pictureContactKeys = listOf(key)
        find("connected heading", res("invite_open_connected"))
        find("message button", res("pair_invite_message"))
        find("done", res("pair_invite_done"))
    }

    @Test fun clipboardLinkShowsFromTheLinkYouCopiedAtTheTop() {
        InviteOpenActivity.picturePreview = preview()
        InviteOpenActivity.pictureStatus = status("on", true)
        passGates()
        InviteLinkHandover.hand(InviteLink.parse(link), fromClipboard = true)
        open(Intent(context, InviteOpenActivity::class.java))
        find("clipboard line", res("invite_open_from_clipboard"))
        assertEquals("From the link you copied",
            context.getString(R.string.invite_open_from_clipboard))
    }

    @Test fun internetOffShowsTurnOnCardAndSendStaysOff() {
        InviteOpenActivity.picturePreview = preview()
        InviteOpenActivity.pictureStatus = status("off", false)
        openLink()
        find("the off text", By.text(context.getString(R.string.invite_open_off)))
        find("Turn on", By.text("Turn on"))
        assertFalse(find("Send connection request", res("pair_invite_send")).isEnabled)
    }

    @Test fun expiredInviteSaysSoAndSendsNothing() {
        InviteOpenActivity.picturePreview = preview(expires = System.currentTimeMillis() / 1000 - 10)
        InviteOpenActivity.pictureStatus = status("on", true)
        openLink()
        Thread.sleep(600)
        find("Send connection request", res("pair_invite_send")).click()
        find("expired text", By.text("This code or request has expired. Send or scan a new one."))
        assertEquals(0, InviteOpenActivity.pictureAcceptCount)
    }

    @Test fun existingContactNeedsNoCodeCheckAndKeepsSavedName() {
        InviteOpenActivity.picturePreview = preview()
        InviteOpenActivity.pictureStatus = status("on", true)
        InviteOpenActivity.pictureContactKeys = listOf(key)
        InviteOpenActivity.pictureContactNames = mapOf(key to "Maya")
        InviteOpenActivity.pictureAcceptResult = JSONObject().put("public_key", key)
        openLink()
        find("the contact intro", By.textContains("already in your contacts"))
        find("the contact card", By.textContains("This is your contact"))
        assertTrue("no safety code grid", device.findObject(res("invite_open_code")) == null)
        assertTrue("no name field", device.findObject(res("invite_open_name")) == null)
    }

    @Test fun hostileActionIsRefusedOnThePage() {
        InviteOpenActivity.picturePreview = preview()
        InviteOpenActivity.pictureStatus = status("on", true)
        passGates()
        instrumentation.startActivitySync(Intent(Intent.ACTION_SEND, Uri.parse(link))
            .setClass(context, InviteLinkEntryActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        find("bad link", By.text(context.getString(R.string.invite_link_bad)))
        assertEquals(0, InviteOpenActivity.pictureAcceptCount)
    }

    @Test fun openingAloneStartsNothingAndStoppedShowsItsOwnTap() {
        InviteOpenActivity.picturePreview = preview()
        InviteOpenActivity.pictureStatus = status("stopped", true)
        openLink()
        find("off line", By.text(context.getString(R.string.invite_open_pathweft_off)))
        assertEquals("opening the link asked to start nothing", 0, InviteOpenActivity.pictureStartCount)
        find("Turn on Pathweft", By.text("Turn on Pathweft")).click()
        assertEquals(1, InviteOpenActivity.pictureStartCount)
    }

    @Test fun noHandedLinkAfterProcessDeathSaysOpenTheLinkAgain() {
        InviteOpenActivity.picturePreview = preview()
        InviteOpenActivity.pictureStatus = status("on", true)
        InviteLinkHandover.take()
        open(Intent(context, InviteOpenActivity::class.java))
        find("open again", By.text(context.getString(R.string.invite_open_again)))
        assertEquals(0, InviteOpenActivity.pictureAcceptCount)
    }

    @Test fun alreadyPendingRequestShowsSentWaiting() {
        InviteOpenActivity.pictureStatus = status("on", true)
        InviteOpenActivity.pictureInspectError = "internet:already_connected"
        openLink()
        find("Request sent", By.text("Request sent"))
        find("waiting", By.text("Waiting for them to approve. They are added to your people when they approve."))
    }

    @Test fun aSavedNameAloneNeverHidesTheSafetyCode() {
        InviteOpenActivity.picturePreview = preview()
        InviteOpenActivity.pictureStatus = status("on", true)
        InviteOpenActivity.pictureContactKeys = emptyList()
        InviteOpenActivity.pictureContactNames = mapOf(key to "Maya")
        openLink()
        find("spoken code", By.desc(spokenCode))
        assertEquals("Maya", find("name", res("invite_open_name")).text)
    }

    @Test fun onlyAnActiveBindingCountsAsAContact() {
        InviteOpenActivity.picturePreview = preview()
        InviteOpenActivity.pictureContactKeys = emptyList()
        InviteOpenActivity.pictureContactNames = emptyMap()
        for (state in listOf("stopped", "setting_up", "not_in_reach", "needs_relay_consent", "waiting_for_contact")) {
            InviteOpenActivity.pictureStatus = status("on", true)
                .put("contacts", JSONArray().put(JSONObject()
                    .put("public_key", key).put("contact", "n1").put("state", state)))
            openLink()
            find("safety code in $state", res("invite_open_code"))
            assertTrue("no contact card in $state", device.findObject(By.textContains("already in your contacts")) == null)
        }
        InviteOpenActivity.pictureStatus = status("on", true)
            .put("contacts", JSONArray().put(JSONObject()
                .put("public_key", key).put("contact", "n1").put("state", "active")))
        openLink()
        find("contact text", By.text(context.getString(R.string.invite_open_contact)))
    }

    @Test fun aNameConflictIsRefusedAndAChangeOfNameIsSavedOnSend() {
        InviteOpenActivity.picturePreview = preview()
        InviteOpenActivity.pictureStatus = status("on", true)
        InviteOpenActivity.pictureContactKeys = listOf("c".repeat(128))
        InviteOpenActivity.pictureContactNames = mapOf("c".repeat(128) to "Maya")
        openLink()
        find("conflict warning", By.textContains("already have a contact called"))
        val field = find("name field", res("invite_open_name"))
        field.text = "Ravi"
        InviteOpenActivity.pictureContactKeys = listOf(key)
        InviteOpenActivity.pictureContactNames = mapOf(key to "Maya")
        InviteOpenActivity.pictureAcceptResult = JSONObject().put("public_key", key)
        Thread.sleep(600)
        find("Send connection request", res("pair_invite_send")).click()
        find("Request sent", By.text("Request sent"))
        assertEquals("Ravi", ContactNames.read(context)[key])
    }

    @Test fun errorDuringSendKeepsTypedNameAndMapsStableCode() {
        InviteOpenActivity.picturePreview = preview()
        InviteOpenActivity.pictureStatus = status("on", true)
        InviteOpenActivity.pictureContactKeys = emptyList()
        InviteOpenActivity.pictureContactNames = emptyMap()
        InviteOpenActivity.pictureAcceptError = "internet:busy"
        openLink()
        find("name field", res("invite_open_name")).text = "Ravi"
        Thread.sleep(600)
        find("Send connection request", res("pair_invite_send")).click()
        find("busy text", By.text("Pathweft is busy. Wait a moment and try again."))
        assertEquals("Ravi", find("name field", res("invite_open_name")).text)
        assertTrue(find("send still usable", res("pair_invite_send")).isEnabled)
    }
}
