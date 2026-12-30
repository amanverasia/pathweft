package org.estudely.pathweft

import android.app.Activity
import android.content.ClipData
import android.content.ClipboardManager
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
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test

/** The unified Add a person screen with made-up native answers; compile-only in this job. */
class AddPersonUiTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val context = instrumentation.targetContext
    private val device = UiDevice.getInstance(instrumentation)
    private val packageName = context.packageName
    private var savedOwn: String? = null
    private var opened: Activity? = null

    @Before fun prepare() {
        savedOwn = ContactNames.own(context)
        ContactNames.saveOwn(context, "Maya")
        clearHooks()
    }

    @After fun clean() {
        clearHooks()
        opened?.let { activity -> instrumentation.runOnMainSync { activity.finish() } }
        opened = null
        if (savedOwn == null) ContactNames.saveOwn(context, "") else ContactNames.saveOwn(context, savedOwn!!)
    }

    private fun clearHooks() {
        AddPersonActivity.pictureInternet = null
        AddPersonActivity.pictureStatus = null
        AddPersonActivity.picturePendingOutgoing = null
        AddPersonActivity.pictureRequests = null
        AddPersonActivity.pictureQr = null
        AddPersonActivity.pictureScanResult = null
        AddPersonActivity.pictureScanError = null
        AddPersonActivity.pictureDecideResult = null
        AddPersonActivity.pictureDecideError = null
        AddPersonActivity.pictureDecideDelayMs = 0L
        AddPersonActivity.pictureCancelError = null
        AddPersonActivity.pictureShareResult = null
        AddPersonActivity.pictureShareError = null
        AddPersonActivity.pictureLegacyInfo = null
        AddPersonActivity.pictureLegacyCard = null
        AddPersonActivity.pictureAddContactOk = null
        AddPersonActivity.pictureAddContactError = null
        AddPersonActivity.pictureScanCount = 0
        AddPersonActivity.pictureDecideCount = 0
        AddPersonActivity.pictureCancelCount = 0
        AddPersonActivity.pictureShareCount = 0
        AddPersonActivity.pictureAddContactCount = 0
    }

    private fun find(selector: BySelector, what: String): UiObject2 =
        device.wait(Until.findObject(selector), 10_000) ?: error("Missing $what: $selector")

    private fun res(name: String) = By.res(packageName, name)

    private fun qrRows() = JSONArray(List(21) { "101010101010101010101" })

    private fun qrObject(kind: String = "on_screen") = JSONObject()
        .put("invite_id", "1".repeat(64))
        .put("text", "https://pathweft.com/i#n=Maya&i=AQJk9xQ2testbody0123456789")
        .put("name", "Maya").put("kind", kind).put("expires", System.currentTimeMillis() / 1000 + 900)
        .put("qr", qrRows())

    private fun status(extra: JSONObject.() -> Unit = {}) = JSONObject()
        .put("refresh", false).put("incoming", JSONObject.NULL).put("outgoing", JSONObject.NULL)
        .put("completed", JSONArray()).put("finishing", JSONArray())
        .put("one_sided", JSONArray()).put("finishing_internet", JSONArray())
        .apply(extra)

    private fun outgoing(state: String, extra: JSONObject.() -> Unit = {}) = JSONObject()
        .put("state", state).put("invite_id", "2".repeat(64)).put("public_key", "a".repeat(128))
        .put("contact", "b".repeat(64)).put("name", "Ravi")
        .put("code", "48213 90577 16342 70951 38826 05417")
        .put("session_id", JSONObject.NULL).put("match_code", JSONObject.NULL)
        .put("digits_visible", false).put("digits_remaining_ms", 0)
        .put("also_internet", true).put("checking_can_fallback", false).put("checking_expired", false)
        .put("contact_saved", false).put("req_hash_count", 1).put("expires_in_ms", 86400000L)
        .apply(extra)

    private fun online(fakeStatus: JSONObject = status(), requests: JSONObject = JSONObject().put("requests", JSONArray())) {
        AddPersonActivity.pictureInternet = JSONObject()
            .put("enabled", true).put("state", "on")
            .put("relays", JSONArray().put(JSONObject().put("in_use", true)))
            .put("invites", JSONArray()).put("requests", 0)
        AddPersonActivity.pictureQr = qrObject()
        AddPersonActivity.pictureStatus = fakeStatus
        AddPersonActivity.picturePendingOutgoing = JSONObject()
            .put("pending", JSONArray()).put("ready", JSONArray()).put("finishing", JSONArray())
        AddPersonActivity.pictureRequests = requests
    }

    private fun open(): Activity {
        @Suppress("UNCHECKED_CAST")
        val activity = instrumentation.startActivitySync(Intent(context, AddPersonActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK)) as Activity
        opened = activity
        return activity
    }

    @Test fun normalScreenShowsOwnCodeActionsAndLegacyLink() {
        online()
        open()
        val ownQr = find(res("pair_qr"), "own QR")
        val ownBounds = ownQr.visibleBounds
        assertTrue("own QR is a square: $ownBounds", ownBounds.width() == ownBounds.height())
        val density = context.resources.displayMetrics.density
        assertTrue("own QR fits the card: $ownBounds", ownBounds.width() <= (240f * density).toInt() + 1)
        assertTrue("own QR is no wider than the screen: $ownBounds", ownBounds.width() <= device.displayWidth)
        assertEquals("Maya", find(res("pair_name"), "own name").text)
        find(By.text("Change name"), "Change name")
        find(By.text("One-time code · expires 15 min after closing"), "badge")
        val scan = find(res("pair_scan"), "scan button")
        assertEquals("Scan their code", scan.text)
        val share = find(res("pair_share"), "share")
        assertEquals("Share link", share.text)
        assertTrue(share.isEnabled)
        assertEquals("Creates a separate remote-only link", find(res("pair_share_hint"), "share hint").text)
        assertEquals("Paste link or code", find(res("pair_paste"), "paste").text)
        find(By.text("Older version? Show legacy card"), "legacy link")
        assertFalse(device.hasObject(By.text("We’re together")))
        assertFalse(device.hasObject(By.text("We’re far apart")))
        assertFalse(device.hasObject(By.text("I got an invite")))
    }

    @Test fun internetOffShowsNearbyBadgeAndDisabledShareWithReason() {
        AddPersonActivity.pictureInternet = JSONObject().put("enabled", false).put("state", "off")
            .put("relays", JSONArray()).put("invites", JSONArray())
        AddPersonActivity.pictureQr = qrObject("offline_only")
        AddPersonActivity.pictureStatus = status()
        AddPersonActivity.picturePendingOutgoing = JSONObject()
            .put("pending", JSONArray()).put("ready", JSONArray()).put("finishing", JSONArray())
        AddPersonActivity.pictureRequests = JSONObject().put("requests", JSONArray())
        open()
        find(By.text("Nearby only · Internet is off"), "nearby badge")
        val share = find(res("pair_share"), "share")
        assertFalse("Share is disabled while Internet is off", share.isEnabled)
        assertEquals("Internet is off. Turn Internet on in Settings to share invite links.",
            find(res("pair_share_hint"), "reason").text)
        find(By.text("Older version? Show legacy card"), "legacy link still there")
    }

    @Test fun topCardsShowRequestsCheckingPendingReadyFinishingAndCompleted() {
        val invite = "3".repeat(64)
        InviteNames.save(context, invite, "Sam")
        val pending = JSONObject().put("invite_id", invite).put("contact", "c".repeat(64))
            .put("public_key", "d".repeat(128)).put("name", "Maya")
            .put("code", "48213 90577 16342 70951 38826 05417")
            .put("relays", JSONArray().put("wss://nos.lol/"))
            .put("expires", System.currentTimeMillis() / 1000 + 7200).put("status", "waiting_for_approval")
        val ready = JSONObject().put("invite_id", "4".repeat(64)).put("contact", "e".repeat(64))
            .put("public_key", "f".repeat(128)).put("name", "Maya")
            .put("code", "48213 90577 16342 70951 38826 05417")
            .put("expires", System.currentTimeMillis() / 1000 + 7 * 86400)
            .put("already_contact", false).put("status", "ready_to_finish")
        AddPersonActivity.picturePendingOutgoing = JSONObject()
            .put("pending", JSONArray().put(pending)).put("ready", JSONArray().put(ready))
            .put("finishing", JSONArray())
        val completed = outgoing("completed").put("also_internet", false)
        val finishing = JSONObject().put("invite_id", "5".repeat(64)).put("contact", "f".repeat(64))
            .put("public_key", "9".repeat(128)).put("name", "Sam").put("since", 1L).put("contact_saved", false)
        val oneSided = JSONObject().put("contact", "7".repeat(64)).put("public_key", "8".repeat(128))
            .put("name", "Lee").put("since", 1L)
        val fakeStatus = status {
            put("outgoing", outgoing("checking").put("checking_can_fallback", true))
            put("completed", JSONArray().put(completed))
            put("finishing", JSONArray().put(finishing))
            put("one_sided", JSONArray().put(oneSided))
        }
        online(fakeStatus, JSONObject().put("requests", JSONArray().put(
            JSONObject().put("id", "6".repeat(64)).put("invite", invite)
                .put("expires", System.currentTimeMillis() / 1000 + 3600))))
        open()
        find(By.text("1 person wants to connect"), "incoming request card")
        find(res("pair_requests_review"), "Review")
        find(By.textContains("Checking with"), "checking card")
        val fallback = find(res("pair_fallback"), "fallback")
        assertEquals("Reach over the internet instead", fallback.text)
        find(By.textContains("Waiting for approval"), "pending card")
        find(res("pair_pending_code"), "pending safety code button")
        find(res("pair_pending_cancel"), "cancel request")
        find(By.text("Finish connecting"), "ready card")
        find(res("pair_ready_open"), "finish action")
        find(By.textContains("Waiting for"), "finishing card")
        find(By.text("One-sided until they scan you"), "one-sided badge")
        find(By.textStartsWith("Connected with"), "completed card")
        assertTrue(device.hasObject(By.text("Verified in person")))
        find(res("pair_message"), "Message")
        find(res("pair_done"), "Done")
    }

    @Test fun challengedDigitsAppearOnlyWhenNativeSaysVisible() {
        val hidden = status { put("outgoing", outgoing("challenged").put("match_code", "482 917").put("digits_visible", false)) }
        online(hidden)
        open()
        find(By.text("Waiting for Ravi to confirm"), "hidden digits title")
        assertFalse("no 6 digits before native allows them", device.hasObject(res("pair_match_code")))
        assertFalse(device.hasObject(By.text("482 917")))
        instrumentation.runOnMainSync { opened?.finish() }
        val visible = status { put("outgoing", outgoing("challenged").put("match_code", "482 917").put("digits_visible", true)) }
        online(visible)
        open()
        val digits = find(res("pair_match_code"), "visible 6 digits")
        assertEquals("482 917", digits.text)
        find(By.text("Tell Ravi these 6 digits"), "challenged title")
    }

    @Test fun shareLinkCreatesSeparateLinkAndShowsSheet() {
        online()
        AddPersonActivity.pictureShareResult = JSONObject()
            .put("invite_id", "7".repeat(64)).put("expires", System.currentTimeMillis() / 1000 + 86400)
            .put("text", "https://pathweft.com/i#n=Maya&i=AQJk9xQ2testbody0123456789")
            .put("name", "Maya").put("kind", "remote_only").put("qr", qrRows())
        open()
        find(res("pair_share"), "share").click()
        find(res("pair_share_note"), "note field")
        find(res("pair_share_send"), "Share link")
        find(res("pair_share_copy"), "Copy link")
        assertEquals(1, AddPersonActivity.pictureShareCount)
    }

    @Test fun pasteSheetChecksCodeAndOpensLegacyAddWithOneSidedBadge() {
        online()
        AddPersonActivity.pictureScanResult = JSONObject().put("kind", "legacy_card")
            .put("contact", "b".repeat(64)).put("public_key", "a".repeat(128)).put("name", "Ravi")
        AddPersonActivity.pictureLegacyInfo = JSONObject().put("id", "b".repeat(64)).put("public_key", "a".repeat(128))
            .put("name", "Ravi").put("code", "48213 90577 16342 70951 38826 05417")
        AddPersonActivity.pictureAddContactOk = true
        context.getSystemService(ClipboardManager::class.java)
            .setPrimaryClip(ClipData.newPlainText("test", "just some words"))
        open()
        find(res("pair_paste"), "paste").click()
        val field = find(res("pair_paste_input"), "paste field")
        field.text = "pathweft:contact/2/legacy-card-test"
        find(res("pair_paste_check"), "Check").click()
        find(By.text("One-sided until they scan you"), "legacy badge")
        find(res("pair_legacy_code"), "legacy safety code")
        find(By.text("They also have to scan your card. Until they do, their phone will drop your messages."), "legacy note")
        find(res("pair_legacy_also"), "legacy internet switch")
        find(res("pair_legacy_show_card"), "Show my card")
        find(res("pair_legacy_add"), "Add Ravi").click()
        assertEquals(1, AddPersonActivity.pictureAddContactCount)
        find(By.text("Contact added. One-sided until they scan you."), "notice")
    }

    @Test fun pastedNearbyOnlyCodeAsksForCamera() {
        online()
        AddPersonActivity.pictureScanError = "scan_in_person"
        context.getSystemService(ClipboardManager::class.java)
            .setPrimaryClip(ClipData.newPlainText("test", QrFrameDecoder.CONTACT_INVITE_PREFIX + "AZlh"))
        open()
        find(res("pair_paste"), "paste").click()
        find(By.text("Scan this code with the camera, next to the other person."), "in-person message")
        assertEquals(1, AddPersonActivity.pictureScanCount)
    }

    @Test fun legacyOwnCardSheetShowsQr() {
        online()
        AddPersonActivity.pictureLegacyCard = JSONObject()
            .put("card", "pathweft:contact/2/abcdef/Test-Phone").put("qr", qrRows())
        open()
        find(res("pair_legacy_link"), "legacy link").click()
        val legacyQr = find(res("pair_legacy_card_qr"), "legacy QR")
        val legacyBounds = legacyQr.visibleBounds
        assertTrue("legacy QR is a square: $legacyBounds", legacyBounds.width() == legacyBounds.height())
        assertTrue("legacy QR is no wider than the screen: $legacyBounds", legacyBounds.width() <= device.displayWidth)
        find(res("pair_legacy_card_copy"), "copy card")
    }
}
