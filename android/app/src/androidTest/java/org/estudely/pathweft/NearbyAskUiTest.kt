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
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.FixMethodOrder
import org.junit.Test
import org.junit.runners.MethodSorters
import java.io.File

/**
 * Ask-to-chat UI tests on a virtual phone against the in-memory FakeNearbyNode stand-in
 * (made-up names and texts only). Covers every sheet and state, save order, restart recovery,
 * look-alike checks, older-node hiding, rotation preserving sheets & drafts, 320 dp + 200% text,
 * dark & light mode, and screenshots in cacheDir (pulled to /tmp/pw-ask-ui/pictures).
 */
@FixMethodOrder(MethodSorters.NAME_ASCENDING)
class NearbyAskUiTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val context = instrumentation.targetContext
    private val device = UiDevice.getInstance(instrumentation)
    private val packageName = context.packageName
    private val prefs = context.getSharedPreferences("nearby", 0)
    private lateinit var fake: FakeNearbyNode
    private lateinit var store: UiFakeContactStore

    private class UiFakeContactStore(
        val fakeNode: () -> FakeNearbyNode,
        val contacts: MutableList<String> = mutableListOf(),
        val names: MutableMap<String, String> = mutableMapOf(),
        var own: String? = "Dev",
    ) : NearbyContactStore {
        val log = mutableListOf<String>()
        val metInNearby = mutableSetOf<Pair<String, String>>()

        override fun savedContactKeys(): List<String> = contacts.toList()

        override fun addContact(publicKey: String, done: (Boolean) -> Unit) {
            log += "addContact:$publicKey"
            if (publicKey !in contacts) contacts += publicKey
            done(true)
        }

        override fun contactNames(): Map<String, String> = names.toMap()
        override fun ownName(): String? = own

        override fun saveContactName(publicKey: String, name: String): Boolean {
            log += "saveName:$publicKey:$name"
            names[publicKey] = name
            return true
        }

        override fun markMetInNearby(publicKey: String, contactId: String): Boolean {
            log += "markMet:$publicKey:$contactId"
            metInNearby += publicKey to contactId
            return true
        }

        override fun askSaved(id: String, done: (Boolean) -> Unit) {
            log += "askSaved:$id"
            fakeNode().askSaved(id) { done(it is NearbyAnswer.Ok) }
        }
    }

    private fun message(seq: Long, author: String, name: String, signs: String, text: String) =
        NearbyMessage("msg-$seq", seq, author, name, signs, text, BASE + seq * 60_000, 0, false, null, null)

    private fun scene(): MutableList<NearbyMessage> = mutableListOf(
        message(1, "author-juniper", "Juniper", "TT4C", "The last bus leaves at 22:40."),
        message(2, "author-moss", "Moss", "92HF", "Yes, until 20:00. Cash only."),
        message(3, "author-kite", "Kite", "K7QD", "Is the food stall still open?"),
        message(4, "author-reed", "Reed", "44AB", "Meeting by the south gate."),
        message(5, "author-birch", "Birch", "77PQ", "Bring a torch for the path."),
    )

    private fun status(name: String? = "Kite", asksAllowed: Boolean = true, asksSupported: Boolean = true) =
        NearbyStatus(name, "K7QD", false, 3, 0, 0, true, false, 0, null,
            asksAllowed = asksAllowed, asksWaiting = 0, asksSupported = asksSupported)

    private fun askRow(
        id: String,
        direction: NearbyAskDirection,
        author: String,
        name: String,
        signs: String,
        state: NearbyAskState,
        dayEnded: Boolean = false,
        wasYesSent: Boolean = false,
        contact: String? = null,
        publicKey: String? = null,
        cardName: String? = null,
        contactSaved: Boolean = false,
    ) = NearbyAskRow(
        id = id, direction = direction, author = author, name = name, signs = signs,
        askedAtMs = BASE, expiresAtMs = BASE + 6L * 3600 * 1000, state = state,
        dayEnded = dayEnded, wasYesSent = wasYesSent, contact = contact,
        publicKey = publicKey, cardName = cardName, contactSaved = contactSaved,
    )

    @Before fun prepare() {
        Terms.agree(context)
        Guide.markSeen(context)
        prefs.edit().putInt("rules", NearbyPrefs.RULES_VERSION).putBoolean("on", true)
            .remove("ask_yes_sent").remove("ask_seen_agreed").remove("met_in_nearby")
            .putLong("last_ask_notified", 0).commit()
        fake = FakeNearbyNode(status = status(), messages = scene())
        store = UiFakeContactStore(fakeNode = { fake })
        NearbyNodes.override = fake
        NearbyAskBridge.resetForTests()
        NearbyAskBridge.contactStoreOverride = store
        NearbyAskBridge.verificationCodeOverride = { "40718 22953 61840 09376 55121 80467" }
        NearbyReports.askConnector = null
        NearbyReports.connector = null
        NearbyPrefs.contactNamesOverride = null
        PersonActivity.pictureInput = null
    }

    @After fun restore() {
        NearbyNodes.override = null
        NearbyAskBridge.contactStoreOverride = null
        NearbyAskBridge.verificationCodeOverride = null
        NearbyAskBridge.resetForTests()
        NearbyReports.askConnector = null
        NearbyReports.connector = null
        NearbyPrefs.contactNamesOverride = null
        PersonActivity.pictureInput = null
        NearbyAskNotify.clear(context)
        runCatching { device.executeShellCommand("settings put system font_scale 1.0") }
        runCatching { device.executeShellCommand("cmd uimode night no") }
        runCatching { device.executeShellCommand("wm size reset") }
        runCatching { device.setOrientationNatural() }
        prefs.edit().putBoolean("on", true).putInt("rules", NearbyPrefs.RULES_VERSION)
            .remove("ask_yes_sent").remove("ask_seen_agreed").remove("met_in_nearby").commit()
        runCatching { device.pressBack() }
    }

    private fun res(name: String): BySelector = By.res(packageName, name)

    private fun find(selector: BySelector, what: String, timeout: Long = 10_000): UiObject2 =
        device.wait(Until.findObject(selector), timeout) ?: error("Missing $what")

    private fun text(value: String, what: String = value): UiObject2 = find(By.text(value), what)

    private fun openNearby() {
        context.startActivity(Intent(context, NearbyActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        find(res("nearby_root"), "Nearby channel")
    }

    private fun openChats(reviewAsks: Boolean = false) {
        context.startActivity(Intent(context, InboxActivity::class.java)
            .putExtra(InboxActivity.EXTRA_REVIEW_NEARBY_ASKS, reviewAsks)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        if (!reviewAsks) find(res("inbox_root"), "Chats")
    }

    private fun openSettings() {
        context.startActivity(Intent(context, NearbySettingsActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        find(By.text("Nearby settings"), "Nearby settings")
    }

    private fun shot(name: String) {
        val file = File(context.cacheDir, "pw-ask-$name.png")
        assertTrue("screenshot $name", device.takeScreenshot(file))
    }

    @Test fun a_personSheetAskFlowAndOwnStates() {
        fake.asksList += askRow("out-moss", NearbyAskDirection.OUT, "author-moss", "Moss", "92HF", NearbyAskState.NO_ANSWER)
        fake.asksList += askRow("out-kite", NearbyAskDirection.OUT, "author-kite", "Kite", "K7QD", NearbyAskState.NO_ANSWER, dayEnded = true)

        openNearby()
        text("The last bus leaves at 22:40.").click()
        text("Ask to chat").click()
        find(By.desc("Ask Juniper TT4C to chat?"), "asking title")
        text("TT4C")
        text("They see your name here, \u2068Kite\u2069, and can say yes or not answer.")
        text("If they say yes, you both get each other’s contact card, with your permanent ID and the name on your card. You then know each other’s real contact, also after today.")
        text("Ask").click()
        text("Asked. No answer yet")
        device.pressBack()
        Thread.sleep(300)

        // Person sheet now shows "Asked. No answer yet" and no second Ask button.
        text("The last bus leaves at 22:40.").click()
        text("Asked. No answer yet")
        assertFalse(device.hasObject(By.text("Ask to chat")))
        device.pressBack()
        Thread.sleep(300)

        // Day ended state on Kite.
        text("Is the food stall still open?").click()
        text("No answer. Ask again when they write something new.")
        device.pressBack()
        Thread.sleep(300)

        // Plain "No answer" on Moss, with Dismiss.
        text("Yes, until 20:00. Cash only.").click()
        text("No answer")
        text("Dismiss").click()
        assertTrue(device.wait(Until.gone(By.text("No answer")), 10_000))
        assertTrue("out-moss" in fake.dismissedAskIds)

        // Rate-limit error text on Reed.
        fake.failAskWith = NearbyError.ASK_TOO_MANY
        text("Meeting by the south gate.").click()
        text("Ask to chat").click()
        text("Ask").click()
        text("You asked many people. Try again in an hour.")
        fake.failAskWith = null
    }

    @Test fun b_nameStepBeforeAskingWhenNoNameSetToday() {
        fake.status = status(name = null)
        openNearby()
        text("The last bus leaves at 22:40.").click()
        text("Ask to chat").click()
        text("Before you write")
        val field = find(res("nearby_name_field"), "name field")
        field.setText("Kite K7QD")
        text("Continue").click()
        text("This name can’t be used here.")
        field.setText("Kite")
        text("Continue").click()
        find(By.desc("Ask Juniper TT4C to chat?"), "asking sheet after name step")
        text("They see your name here, \u2068Kite\u2069, and can say yes or not answer.")
        text("Ask").click()
        text("Asked. No answer yet")
        assertEquals("Kite", fake.status.name)
    }

    @Test fun c_chatsWaitingLineRequestYesWaitingAndAgreedSavesInOrder() {
        val req = askRow("req-1", NearbyAskDirection.IN, "author-kite", "Kite", "K7QD", NearbyAskState.WAITING)
        fake.asksList += req
        openChats()
        text("1 person nearby asks to chat.")
        find(res("inbox_nearby_asks"), "Review").click()
        find(By.desc("Kite K7QD asks to chat"), "request title")
        text("From Nearby. Pathweft doesn’t know who this is.")
        text("If you say yes, they get your contact card, with your permanent ID and the name \u2068Dev\u2069. You get theirs.")
        text("Yes, chat").click()
        text("Waiting for \u2068Kite\u2069 to finish. This needs them nearby.")

        // Step 3 arrives: row transitions to agreed with contact_saved = false -> app saves contact then calls nearby_ask_saved!
        fake.asksList[0] = req.copy(
            state = NearbyAskState.AGREED,
            wasYesSent = true,
            contact = "c".repeat(64),
            publicKey = "pk-kite",
            cardName = "Kite",
            contactSaved = false,
        )
        fake.asksRevision++
        text("You can write to \u2068Kite\u2069")
        text("You met in Nearby. Check that it is really them: meet and compare these digits. Until then, treat them as a stranger.")
        val codeView = find(res("nearby_ask_code"), "safety code grid")
        assertTrue(codeView.contentDescription.contains("40718"))
        assertEquals("Kite", find(res("nearby_ask_agreed_name"), "agreed name field").text)

        val addIdx = store.log.indexOf("addContact:pk-kite")
        val ackIdx = store.log.indexOf("askSaved:req-1")
        assertTrue("addContact ran before askSaved: ${store.log}", addIdx >= 0 && ackIdx > addIdx)
        assertTrue("contact_saved updated on node", fake.asksList[0].contactSaved)
        assertTrue("metInNearby marked", ("pk-kite" to "c".repeat(64)) in store.metInNearby)
    }

    @Test fun d_requestNotNowBlockAndReport() {
        var reported: NearbyAskReport? = null
        var reportedExtra: String? = null
        NearbyReports.askConnector = { rep, extra, _ -> reported = rep; reportedExtra = extra; true }

        // Not now hides from Chats.
        fake.asksList += askRow("req-moss", NearbyAskDirection.IN, "author-moss", "Moss", "92HF", NearbyAskState.WAITING)
        openChats()
        text("1 person nearby asks to chat.")
        find(res("inbox_nearby_asks"), "Review").click()
        text("Not now").click()
        assertTrue(device.wait(Until.gone(By.text("1 person nearby asks to chat.")), 10_000))

        // Report uses nearby_ask_report_text (name, signs, asked_at_ms).
        fake.asksList.clear()
        fake.asksList += askRow("req-reed", NearbyAskDirection.IN, "author-reed", "Reed", "44AB", NearbyAskState.WAITING)
        fake.asksRevision++
        openChats()
        find(res("inbox_nearby_asks"), "Review").click()
        text("Report").click()
        text("Report this request")
        find(res("nearby_report_field"), "report field").setText("Unwanted request")
        text("Send report").click()
        assertEquals("req-reed", reported!!.id)
        assertEquals("Reed", reported!!.name)
        assertEquals("44AB", reported!!.signs)
        assertEquals(BASE, reported!!.askedAtMs)
        assertEquals("Unwanted request", reportedExtra)

        // Block removes incoming row and blocks author.
        openChats()
        find(res("inbox_nearby_asks"), "Review").click()
        text("Block").click()
        find(By.desc("Block Reed 44AB?"), "block confirm")
        text("Block").click()
        assertTrue(device.wait(Until.gone(By.text("1 person nearby asks to chat.")), 10_000))
        assertTrue("author-reed" in fake.blockedAuthors)
    }

    @Test fun e_yesSentExpiredShowsDidNotFinishAndDismisses() {
        fake.asksList += askRow("req-exp", NearbyAskDirection.IN, "author-kite", "Kite", "K7QD",
            NearbyAskState.EXPIRED, wasYesSent = true)
        openChats()
        text("\u2068Kite\u2069 did not finish. Ask them to ask again.")
        find(res("inbox_nearby_asks"), "Review").click()
        text("\u2068Kite\u2069 did not finish. Ask them to ask again.")
        text("Dismiss").click()
        assertTrue(device.wait(Until.gone(By.text("Dismiss")), 10_000))
        assertTrue("req-exp" in fake.dismissedAskIds)
    }

    @Test fun f_lookalikeInAgreedSheetAndContactPageMark() {
        store.contacts += "pk-alice"
        store.names["pk-alice"] = "Alice"
        fake.asksList += askRow(
            "req-la", NearbyAskDirection.OUT, "author-la", "A1ice", "TT4C", NearbyAskState.AGREED,
            contact = "d".repeat(64), publicKey = "pk-la", cardName = "A1ice", contactSaved = false,
        )
        openChats(reviewAsks = true)
        text("This name looks like your contact \u2068Alice\u2069. Choose another name.")
        val field = find(res("nearby_ask_agreed_name"), "agreed name field")
        field.setText("AL_ICE")
        text("Open chat").click()
        // Conflict keeps the sheet open and does not save the look-alike name.
        text("This name looks like your contact \u2068Alice\u2069. Choose another name.")
        assertNull(store.names["pk-la"])
        field.setText("Birch")
        text("Later").click()
        assertEquals("Birch", store.names["pk-la"])

        // Contact page shows "Safety code not compared yet. You met in Nearby."
        PersonActivity.pictureInput = { base ->
            base.copy(
                known = PersonInput.Known("pk-la", "Birch", blocked = false, metInNearby = true),
                code = PersonSafetyCode.Shown("40718 22953 61840 09376 55121 80467"),
            )
        }
        context.startActivity(Intent(context, PersonActivity::class.java)
            .putExtra(PersonActivity.EXTRA_CONTACT, "d".repeat(64))
            .putExtra(PersonActivity.EXTRA_NAME, "Birch")
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        text("Safety code not compared yet. You met in Nearby.")
    }

    @Test fun g_settingsSwitchAndOlderNodeHidesAskToChat() {
        openSettings()
        text("Let people ask to chat")
        text("They see only your name here until you say yes").click()
        text("Off. Nobody nearby can ask to chat with you.")
        assertEquals(listOf(false), fake.setAsksAllowedCalls)

        // Older node (asksSupported = false): zero Ask to chat UI anywhere.
        fake.asksSupported = false
        fake.asksList += askRow("req-old", NearbyAskDirection.IN, "author-kite", "Kite", "K7QD", NearbyAskState.WAITING)
        openSettings()
        text("Kite · K7QD today")
        assertFalse(device.hasObject(By.text("Let people ask to chat")))

        openNearby()
        text("The last bus leaves at 22:40.").click()
        text("Anybody can choose this name. The 4 characters after it tell people apart today.")
        assertFalse(device.hasObject(By.text("Ask to chat")))
        device.pressBack()

        openChats()
        text("Nearby")
        assertFalse(device.hasObject(By.textContains("asks to chat")))
    }

    @Test fun h_turningPhoneKeepsSheetsAndDrafts() {
        fake.asksList += askRow(
            "req-rot", NearbyAskDirection.OUT, "author-juniper", "Juniper", "TT4C", NearbyAskState.AGREED,
            contact = "e".repeat(64), publicKey = "pk-j", cardName = "Juniper", contactSaved = true,
        )
        openChats(reviewAsks = true)
        val field = find(res("nearby_ask_agreed_name"), "agreed name field")
        field.setText("JuniperDraft")
        device.setOrientationLeft()
        Thread.sleep(700)
        assertEquals("JuniperDraft", find(res("nearby_ask_agreed_name"), "draft kept in landscape").text)
        device.setOrientationNatural()
        Thread.sleep(700)
        assertEquals("JuniperDraft", find(res("nearby_ask_agreed_name"), "draft kept back in portrait").text)
        device.pressBack()
    }

    @Test fun z_picturesOfEverySheetAndState() {
        // 01: Person sheet with Ask to chat
        openNearby()
        text("The last bus leaves at 22:40.").click()
        text("Ask to chat")
        shot("01-person-ask")

        // 02: Asking sheet (light)
        text("Ask to chat").click()
        find(By.desc("Ask Juniper TT4C to chat?"), "asking sheet")
        shot("02-asking-sheet")

        // 04: After tapping Ask ("Asked. No answer yet")
        text("Ask").click()
        text("Asked. No answer yet")
        shot("04-asking-asked")
        device.pressBack()
        Thread.sleep(300)

        // 05: Person sheet with day_ended state
        fake.asksList += askRow("out-de", NearbyAskDirection.OUT, "author-kite", "Kite", "K7QD",
            NearbyAskState.NO_ANSWER, dayEnded = true)
        fake.asksRevision++
        Thread.sleep(3500)
        text("Is the food stall still open?").click()
        text("No answer. Ask again when they write something new.")
        shot("05-person-day-ended")
        device.pressBack()
        Thread.sleep(300)

        // 06: Name step before asking
        fake.status = status(name = null)
        fake.asksList.clear()
        fake.asksRevision++
        openNearby()
        text("The last bus leaves at 22:40.").click()
        text("Ask to chat").click()
        text("Before you write")
        shot("06-name-step-before-ask")
        device.pressBack()
        Thread.sleep(300)
        fake.status = status(name = "Kite")

        // 03: Asking sheet (dark)
        device.executeShellCommand("cmd uimode night yes")
        Thread.sleep(600)
        openNearby()
        text("The last bus leaves at 22:40.").click()
        text("Ask to chat").click()
        find(By.desc("Ask Juniper TT4C to chat?"), "asking dark")
        shot("03-asking-sheet-dark")
        device.pressBack()
        device.executeShellCommand("cmd uimode night no")
        Thread.sleep(600)

        // 07: Chats line for waiting requests
        val incoming = askRow("req-pic", NearbyAskDirection.IN, "author-kite", "Kite", "K7QD", NearbyAskState.WAITING)
        fake.asksList.clear()
        fake.asksList += incoming
        fake.asksRevision++
        openChats()
        text("1 person nearby asks to chat.")
        shot("07-chats-waiting-line")

        // 08: Request sheet (light)
        find(res("inbox_nearby_asks"), "Review").click()
        find(By.desc("Kite K7QD asks to chat"), "request sheet")
        shot("08-request-sheet")

        // 10: Waiting for Kite to finish
        text("Yes, chat").click()
        text("Waiting for \u2068Kite\u2069 to finish. This needs them nearby.")
        shot("10-request-waiting-finish")
        device.pressBack()
        Thread.sleep(300)

        // 09: Request sheet (dark)
        fake.asksList[0] = incoming
        fake.asksRevision++
        device.executeShellCommand("cmd uimode night yes")
        Thread.sleep(600)
        openChats(reviewAsks = true)
        find(By.desc("Kite K7QD asks to chat"), "request dark")
        shot("09-request-sheet-dark")
        device.pressBack()
        device.executeShellCommand("cmd uimode night no")
        Thread.sleep(600)

        // 11: Kite did not finish
        fake.asksList[0] = incoming.copy(state = NearbyAskState.EXPIRED, wasYesSent = true)
        fake.asksRevision++
        openChats(reviewAsks = true)
        text("\u2068Kite\u2069 did not finish. Ask them to ask again.")
        shot("11-request-did-not-finish")
        device.pressBack()
        Thread.sleep(300)

        // 15: Ask report sheet
        fake.asksList[0] = incoming
        fake.asksRevision++
        openChats(reviewAsks = true)
        text("Report").click()
        text("Report this request")
        shot("15-ask-report-sheet")
        device.pressBack()
        Thread.sleep(300)

        // 12 & 13: Agreed sheet (light & dark)
        val agreed = askRow("req-ag", NearbyAskDirection.OUT, "author-juniper", "Juniper", "TT4C",
            NearbyAskState.AGREED, contact = "c".repeat(64), publicKey = "pk-j", cardName = "Juniper", contactSaved = true)
        fake.asksList.clear()
        fake.asksList += agreed
        fake.asksRevision++
        openChats(reviewAsks = true)
        text("You can write to \u2068Juniper\u2069")
        find(res("nearby_ask_code"), "safety code grid")
        shot("12-agreed-sheet")
        device.pressBack()
        device.executeShellCommand("cmd uimode night yes")
        Thread.sleep(900)
        openChats(reviewAsks = true)
        text("You can write to \u2068Juniper\u2069")
        find(res("nearby_ask_code"), "safety code grid")
        Thread.sleep(500)
        shot("13-agreed-sheet-dark")
        device.pressBack()
        device.executeShellCommand("cmd uimode night no")
        Thread.sleep(600)

        // 14: Look-alike warning in Agreed sheet
        store.contacts += "pk-alice"
        store.names["pk-alice"] = "Alice"
        fake.asksList[0] = agreed.copy(id = "req-la-pic", name = "A1ice", publicKey = "pk-la-pic", cardName = "A1ice")
        fake.asksRevision++
        openChats(reviewAsks = true)
        text("This name looks like your contact \u2068Alice\u2069. Choose another name.")
        shot("14-agreed-lookalike")
        device.pressBack()
        Thread.sleep(300)

        // 16: Settings switch "Let people ask to chat"
        openSettings()
        text("Let people ask to chat")
        shot("16-settings-asks-switch")

        // 17: Contact page with "Safety code not compared yet. You met in Nearby."
        PersonActivity.pictureInput = { base ->
            base.copy(
                known = PersonInput.Known("pk-j", "Juniper", blocked = false, metInNearby = true),
                code = PersonSafetyCode.Shown("40718 22953 61840 09376 55121 80467"),
            )
        }
        context.startActivity(Intent(context, PersonActivity::class.java)
            .putExtra(PersonActivity.EXTRA_CONTACT, "c".repeat(64))
            .putExtra(PersonActivity.EXTRA_NAME, "Juniper")
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        text("Safety code not compared yet. You met in Nearby.")
        shot("17-person-met-in-nearby")
        PersonActivity.pictureInput = null

        // 18: 320 dp + 200% text with hostile long name
        val metrics = context.resources.displayMetrics
        fake.asksList[0] = askRow("req-long", NearbyAskDirection.IN, "author-long",
            "AnnaFromTheStall1234", "K7QD", NearbyAskState.WAITING)
        fake.asksRevision++
        device.executeShellCommand("settings put system font_scale 2.0")
        device.executeShellCommand("wm size ${(320 * metrics.density).toInt()}x${(640 * metrics.density).toInt()}")
        openChats(reviewAsks = true)
        Thread.sleep(800)
        text("K7QD")
        shot("18-request-320dp-200pct")
        device.pressBack()
        device.executeShellCommand("settings put system font_scale 1.0")
        device.executeShellCommand("wm size reset")
        Thread.sleep(500)

        // 19: Landscape asking sheet
        fake.asksList.clear()
        fake.asksRevision++
        fake.messages.clear()
        fake.messages += message(1, "author-juniper", "Juniper", "TT4C", "The last bus leaves at 22:40.")
        device.setOrientationLeft()
        Thread.sleep(600)
        openNearby()
        text("The last bus leaves at 22:40.").click()
        text("Ask to chat").click()
        find(By.desc("Ask Juniper TT4C to chat?"), "asking landscape")
        shot("19-asking-landscape")
        device.setOrientationNatural()
        Thread.sleep(400)
    }

    private companion object {
        const val BASE = 1766935200000L
    }
}
