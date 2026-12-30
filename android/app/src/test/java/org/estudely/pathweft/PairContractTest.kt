package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.w3c.dom.Element
import java.io.File
import javax.xml.parsers.DocumentBuilderFactory

/** The texts of `res/values/pair.xml`, read as Android would format them. */
internal object PairXmlTexts : PairTexts {
    private val strings = HashMap<String, String>()
    private val plurals = HashMap<String, Map<String, String>>()

    init {
        val files = listOf("pair.xml", "internet.xml")
        for (file in files) {
            val root = DocumentBuilderFactory.newInstance().newDocumentBuilder()
                .parse(File("src/main/res/values/$file")).documentElement
            for (index in 0 until root.childNodes.length) {
                val node = root.childNodes.item(index) as? Element ?: continue
                val name = node.getAttribute("name")
                when (node.tagName) {
                    "string" -> strings[name] = node.textContent.replace("\\n", "\n")
                    "plurals" -> plurals[name] = (0 until node.childNodes.length)
                        .mapNotNull { node.childNodes.item(it) as? Element }
                        .associate { it.getAttribute("quantity") to it.textContent.replace("\\n", "\n") }
                }
            }
        }
    }

    private fun nameOf(id: Int): String {
        val clazz = if (id in PAIR_STRINGS.values) R.string::class.java else R.string::class.java
        return clazz.fields.firstOrNull { it.getInt(null) == id }?.name ?: error("No resource name for $id")
    }

    fun hasStringResource(name: String) = name in strings
    fun hasPluralResource(name: String) = name in plurals
    fun stringOf(resource: Int): String = strings[nameOf(resource)] ?: error("Missing resource $resource")

    override fun text(id: PairMsg, vararg args: Any): String {
        val template = strings[nameOf(PAIR_STRINGS.getValue(id))] ?: error("Missing ${PAIR_STRINGS.getValue(id)}")
        return if (args.isEmpty()) template else String.format(java.util.Locale.ENGLISH, template, *args)
    }

    override fun plural(id: PairPlural, count: Int, vararg args: Any): String {
        val resourceName = R.plurals::class.java.fields.first { it.getInt(null) == PAIR_PLURALS.getValue(id) }.name
        val map = plurals[resourceName] ?: error("Missing $resourceName")
        val template = map.getValue(if (count == 1) "one" else "other")
        return String.format(java.util.Locale.ENGLISH, template, *args)
    }

    override fun time(left: TimeLeft): String = when (left) {
        TimeLeft.Unknown -> text(PairMsg.TIME_UNKNOWN)
        TimeLeft.Ended -> text(PairMsg.TIME_ENDED)
        TimeLeft.UnderMinute -> text(PairMsg.TIME_UNDER_MINUTE)
        is TimeLeft.Minutes -> text(PairMsg.TIME_MINUTES, left.minutes)
        is TimeLeft.Hours -> text(PairMsg.TIME_HOURS, left.hours)
        is TimeLeft.Days -> plural(PairPlural.TIME_DAYS, left.days, left.days)
    }
}

class PairContractTest {
    private val texts = PairXmlTexts
    private val key = "a".repeat(128)
    private val contact = "b".repeat(64)
    private val invite = "c".repeat(64)
    private val session = "d".repeat(128)
    private val code = "48213 90577 16342 70951 38826 05417"

    private fun outgoing(state: String = "checking", extra: JSONObject.() -> Unit = {}) = JSONObject()
        .put("state", state).put("invite_id", invite).put("public_key", key).put("contact", contact)
        .put("name", "Ravi").put("code", code).put("session_id", JSONObject.NULL)
        .put("match_code", JSONObject.NULL).put("digits_visible", false).put("digits_remaining_ms", 0)
        .put("also_internet", true).put("checking_can_fallback", false).put("checking_expired", false)
        .put("contact_saved", false).put("req_hash_count", 1).put("expires_in_ms", 86400000L)
        .apply(extra).also { it.remove("extra") }

    @Test fun everyTextAndErrorHasItsResource() {
        assertEquals(PairMsg.values().toSet(), PAIR_STRINGS.keys)
        assertEquals(PairPlural.values().toSet(), PAIR_PLURALS.keys)
        for ((id, resource) in PAIR_STRINGS) {
            val resourceName = R.string::class.java.fields.first { it.getInt(null) == resource }.name
            assertTrue("${id.name} -> $resourceName", texts.hasStringResource(resourceName))
        }
        for ((id, resource) in PAIR_PLURALS) {
            val resourceName = R.plurals::class.java.fields.first { it.getInt(null) == resource }.name
            assertTrue("${id.name} -> $resourceName", texts.hasPluralResource(resourceName))
        }
        assertEquals(PairErrorKind.values().toSet(), PAIR_ERROR_STRINGS.keys)
        for ((kind, resource) in PAIR_ERROR_STRINGS) {
            val resourceName = R.string::class.java.fields.first { it.getInt(null) == resource }.name
            assertTrue("${kind.name} -> $resourceName", texts.hasStringResource(resourceName))
        }
    }

    @Test fun everyStableErrorCodeHasPlainTextAndUnknownGetsTheGeneralOne() {
        val known = mapOf(
            "not_running" to PairErrorKind.NOT_RUNNING, "bad_payload" to PairErrorKind.BAD_PAYLOAD,
            "too_large" to PairErrorKind.TOO_LARGE, "bad_invite" to PairErrorKind.BAD_INVITE,
            "self" to PairErrorKind.SELF, "blocked" to PairErrorKind.BLOCKED,
            "blocked_or_conflict" to PairErrorKind.BLOCKED_OR_CONFLICT,
            "no_session" to PairErrorKind.NO_SESSION, "wrong_session" to PairErrorKind.WRONG_SESSION,
            "wrong_digits" to PairErrorKind.WRONG_DIGITS, "session_closed" to PairErrorKind.SESSION_CLOSED,
            "expired" to PairErrorKind.EXPIRED, "too_many_contacts" to PairErrorKind.TOO_MANY_CONTACTS,
            "internet_off" to PairErrorKind.INTERNET_OFF, "store_failed" to PairErrorKind.STORE_FAILED,
            "unknown_pending" to PairErrorKind.UNKNOWN_PENDING, "not_cancellable" to PairErrorKind.NOT_CANCELLABLE,
            "not_ready" to PairErrorKind.NOT_READY, "failed" to PairErrorKind.FAILED,
            "scan_in_person" to PairErrorKind.SCAN_IN_PERSON,
            "too_many_pairings" to PairErrorKind.TOO_MANY_PAIRINGS,
        )
        for ((code, kind) in known) assertEquals(code, kind, pairErrorKind(code))
        for ((code, kind) in known) assertTrue(code, pairErrorResource(code) != R.string.pair_error_unknown || kind == PairErrorKind.GENERAL)
        assertEquals(PairErrorKind.GENERAL, pairErrorKind("something_new"))
        assertEquals(PairErrorKind.GENERAL, pairErrorKind("internet:something_new"))
        assertEquals(R.string.pair_error_unknown, pairErrorResource("something_new"))
        // Internet codes from the contract keep a plain text too.
        for (code in listOf("off", "not_on", "not_running", "bad_payload", "unknown_request", "unknown_pending",
                "not_cancellable", "not_ready", "store_unavailable", "expired", "failed", "blocked_or_conflict")) {
            assertTrue(code, pairErrorResource("internet:$code") != R.string.pair_error_unknown ||
                pairErrorKind("internet:$code") == PairErrorKind.GENERAL)
        }
    }

    @Test fun internetInviteSummaryCarriesOnScreenAndSharedInvitesExcludeTheCode() {
        val otherInvite = "e".repeat(64)
        val status = JSONObject().put("invites", JSONArray()
            .put(JSONObject().put("id", invite).put("expires", 1000L).put("requests", 1).put("on_screen", true))
            .put(JSONObject().put("id", otherInvite).put("expires", 2000L).put("requests", 0).put("on_screen", false)))
        val parsed = status.rows("invites").map { InternetInviteSummary.parse(it) }
        assertTrue(parsed[0].onScreen)
        assertEquals(1, parsed[0].requests)
        assertFalse(parsed[1].onScreen)
        assertEquals(listOf(otherInvite), InternetInviteSummary.sharedInvites(status).map { it.id })
        assertFalse(InternetInviteSummary.parse(JSONObject()).onScreen)
        val redacted = parsed[0].toString()
        assertFalse(redacted.contains(invite))
    }

    @Test fun parsesStatusWithUnknownFieldsAndMissingArraysTolerantly() {
        val json = JSONObject()
            .put("qr", JSONObject().put("invite_id", invite).put("text", "https://pathweft.com/i#n=Maya&i=AX")
                .put("name", "Maya").put("kind", "on_screen").put("expires", 1000L)
                .put("qr", JSONArray(listOf("010", "101"))).put("accepting", true)
                .put("foreground", true).put("foreground_remaining_ms", 100L).put("unknown_field", 42))
            .put("refresh", true)
            .put("incoming", JSONObject().put("session_id", session).put("invite_id", invite)
                .put("req_hash", "e".repeat(64)).put("public_key", key).put("contact", contact)
                .put("name", "Maya").put("code", code).put("wrong_attempts", 2).put("expires_in_ms", 5000L)
                .put("future_field", "x"))
            .put("outgoing", outgoing())
            .put("completed", JSONArray())
            .put("finishing", JSONArray())
            .put("one_sided", JSONArray())
            .put("finishing_internet", JSONArray())
            .put("counters_extra", 1)
        val status = PairStatus.parse(json)
        assertTrue(status.refresh)
        assertEquals("on_screen", status.qr?.kind)
        assertEquals(2, status.qr?.rows?.size)
        assertEquals(2, status.incoming?.wrongAttempts)
        assertEquals("checking", status.outgoing?.state)
        assertTrue(status.completed.isEmpty())
        // Missing arrays are empty, not an error.
        val minimal = PairStatus.parse(JSONObject().put("refresh", false))
        assertNull(minimal.incoming)
        assertNull(minimal.outgoing)
        assertTrue(minimal.completed.isEmpty() && minimal.finishing.isEmpty() && minimal.oneSided.isEmpty())
        // Missing contact_saved is false.
        val row = PairStatus.parse(JSONObject().put("finishing", JSONArray().put(
            JSONObject().put("invite_id", invite).put("contact", contact).put("public_key", key).put("name", "Maya"))))
        assertFalse(row.finishing.single().contactSaved)
    }

    @Test fun sixDigitsOnlyFromNativeVisibleFlagAndNeverFromAppComparison() {
        val hidden = PairOutgoing.parse(outgoing("challenged").put("match_code", "482 917").put("digits_visible", false))
        assertNull(hidden.visibleMatchCode())
        val visible = PairOutgoing.parse(outgoing("challenged").put("match_code", "482 917").put("digits_visible", true)
            .put("session_id", session))
        assertEquals("482 917", visible.visibleMatchCode())
        // Garbage or short code is never shown.
        assertNull(PairOutgoing.parse(outgoing("challenged").put("match_code", "12 34").put("digits_visible", true)).visibleMatchCode())
        assertNull(PairOutgoing.parse(outgoing("challenged").put("match_code", "abc").put("digits_visible", true)).visibleMatchCode())
        // Checking never shows digits even if a value slipped in.
        assertNull(PairOutgoing.parse(outgoing("checking").put("match_code", "482 917").put("digits_visible", true)).visibleMatchCode())
        // The sheet model only marks digits as matching when native approval is set.
        val sheet = IncomingSheetModel(session, invite, "Maya", code, 0, 120000)
        sheet.digits.set("482917")
        assertTrue(sheet.canConfirm)
        assertFalse(sheet.digitsMatchByNative)
        sheet.submit()
        assertFalse("submitting does not confirm", sheet.digitsMatchByNative)
        sheet.onApproved()
        assertTrue(sheet.digitsMatchByNative)
        assertTrue(sheet.approvedByNative)
    }

    @Test fun wrongDigitsShowTriesLeftAndFifthCloses() {
        val sheet = IncomingSheetModel(session, invite, "Maya", code, 0, 120000)
        sheet.digits.set("111111")
        sheet.submit()
        sheet.onWrongDigits(1)
        assertEquals("wrong_digits", sheet.lastError)
        assertEquals(1, sheet.wrongAttempts)
        assertEquals(4, sheet.triesLeft)
        assertFalse(sheet.canConfirm)
        assertEquals("", sheet.digits.text)
        sheet.digits.set("222222")
        sheet.onWrongDigits(4)
        assertEquals(1, sheet.triesLeft)
        sheet.digits.set("333333")
        sheet.onSessionClosed()
        assertTrue(sheet.closed)
        assertEquals("session_closed", sheet.lastError)
        assertFalse(sheet.canConfirm)
        // Tries left text carries the count.
        assertTrue(texts.text(PairMsg.SHEET_CLOSED).contains("refreshed"))
    }

    @Test fun routesCameraAndPastedCodesCorrectly() {
        val unified = "https://pathweft.com/i#n=Maya&i=AQJk9xQ2testbody0123456789"
        val oldInvite = QrFrameDecoder.INTERNET_INVITE_PREFIX + "AQJk"
        val unifiedInvite = QrFrameDecoder.INTERNET_INVITE_PREFIX + "AQJk9xQ2testbody0123456789"
        val nearby = QrFrameDecoder.CONTACT_INVITE_PREFIX + "AZlh"
        val card = QrFrameDecoder.CARD_PREFIX + "2/abc"
        // Pasted internet links go straight to the Invite screen, keeping the link's claimed name.
        assertEquals(EntryRoute.OpenInvite(InviteLink("Maya", unifiedInvite)), routeEntry(unified, PairScanSource.PASTE, true))
        assertEquals(EntryRoute.OpenInvite(InviteLink(null, oldInvite)), routeEntry("Here: $oldInvite thanks", PairScanSource.PASTE, true))
        assertEquals(EntryRoute.OpenInvite(InviteLink("Maya", unifiedInvite)), routeEntry("Share $unified now", PairScanSource.PASTE, true))
        val unnamed = "https://pathweft.com/i#i=AQJk9xQ2testbody0123456789"
        assertEquals(EntryRoute.OpenInvite(InviteLink(null, unifiedInvite)), routeEntry(unnamed, PairScanSource.PASTE, true))
        // Pasted nearby code and old card go to pair_scan with source paste.
        assertEquals(EntryRoute.Scan(nearby, PairScanSource.PASTE, true), routeEntry(nearby, PairScanSource.PASTE, true))
        assertEquals(EntryRoute.Scan(card, PairScanSource.PASTE, true), routeEntry("$card please", PairScanSource.PASTE, true))
        // Camera always uses pair_scan with source camera.
        assertEquals(EntryRoute.Scan(unified, PairScanSource.CAMERA, true), routeEntry(unified, PairScanSource.CAMERA, true))
        assertEquals(EntryRoute.Scan(nearby, PairScanSource.CAMERA, true), routeEntry(nearby, PairScanSource.CAMERA, true))
        // Refusals.
        assertEquals(EntryRoute.Refuse(RouteRefusal.EMPTY), routeEntry("   ", PairScanSource.PASTE, true))
        assertEquals(EntryRoute.Refuse(RouteRefusal.TOO_LARGE), routeEntry("x".repeat(MAX_PASTED_CHARS + 1), PairScanSource.CAMERA, true))
        assertEquals(EntryRoute.Refuse(RouteRefusal.BAD_LINK), routeEntry("https://pathweft.com/i#bad", PairScanSource.PASTE, true))
    }

    @Test fun parsesScanResultsIncludingLegacyCardAndPastedInvite() {
        val pairing = PairScanResult.parse(JSONObject().put("kind", "pairing").put("format", "internet_invite")
            .put("invite_id", invite).put("contact", contact).put("public_key", key).put("name", "Ravi")
            .put("outgoing", outgoing("checking").also { it.remove("extra") }).put("extra", true)) as PairScanResult.Pairing
        assertEquals("internet_invite", pairing.format)
        assertEquals("checking", pairing.outgoing.state)
        val legacy = PairScanResult.parse(JSONObject().put("kind", "legacy_card").put("contact", contact)
            .put("public_key", key).put("name", JSONObject.NULL)) as PairScanResult.LegacyCard
        assertEquals(contact, legacy.contact)
        assertNull(legacy.name)
        val pasted = PairScanResult.parse(JSONObject().put("kind", "internet_invite").put("contact", contact)
            .put("public_key", key).put("invite_id", invite).put("relays", JSONArray(listOf("wss://nos.lol/")))
            .put("expires", 100L).put("name", "Maya")) as PairScanResult.Invite
        assertFalse(pasted.legacy)
        assertEquals(listOf("wss://nos.lol/"), pasted.relays)
        val unknown = PairScanResult.parse(JSONObject().put("kind", "future_kind"))
        assertEquals(PairScanResult.Unknown, unknown)
    }

    @Test fun tooManyPairingsOnShowMyCodeIsAPlainSentenceWithoutEndlessWaiting() {
        assertEquals(PairErrorKind.TOO_MANY_PAIRINGS, pairErrorKind("too_many_pairings"))
        val sentence = texts.stringOf(pairErrorResource("too_many_pairings"))
        assertTrue(sentence, sentence.length > 10 && !sentence.contains("%") && !sentence.contains("_"))
        val screen = PairScreenModel.build(AddPersonInput(
            networkRunning = true, ownName = "Maya", nowSec = 10, qrError = sentence, loadingQr = false,
            status = PairStatus(null, false, null, null, emptyList(), emptyList(), emptyList(), emptyList()),
        ), texts)
        assertFalse("no endless spinner", screen.loadingQr)
        assertEquals(texts.text(PairMsg.BADGE_NO_CODE), screen.badge)
        val card = screen.cards.filterIsInstance<PairCard.NoCode>().single()
        assertEquals(sentence, card.detail)
        assertEquals(texts.text(PairMsg.NO_CODE_ACTION), card.actionLabel)
        assertEquals(texts.text(PairMsg.NO_CODE_TITLE), card.title)
    }

    @Test fun collisionOrRotationWithoutNewCodeAsksForCodeAndNeverClaimsRefreshed() {
        assertFalse(pairEventHasNewInvite(JSONObject().put("new_invite_id", JSONObject.NULL)))
        assertFalse(pairEventHasNewInvite(JSONObject()))
        assertTrue(pairEventHasNewInvite(JSONObject().put("new_invite_id", invite)))
        val status = PairStatus.parse(JSONObject().put("qr", JSONObject.NULL).put("refresh", true))
        assertNull(status.qr)
        assertTrue(status.refresh)
        val screen = PairScreenModel.build(AddPersonInput(
            networkRunning = true, ownName = "Maya", status = status, nowSec = 10,
            collisionWarning = false, rotatedNotice = false, loadingQr = false,
        ), texts)
        assertTrue(screen.needsRefresh)
        assertEquals(texts.text(PairMsg.BADGE_NO_CODE), screen.badge)
        assertNull(screen.notice)
        val card = screen.cards.filterIsInstance<PairCard.NoCode>().single()
        assertEquals(texts.text(PairMsg.NO_CODE_REFRESHED), card.detail)
        assertEquals(texts.text(PairMsg.NO_CODE_ACTION), card.actionLabel)
        assertTrue(screen.qrRows.isEmpty())
        // While the bridge is making a replacement, the loading text shows and no no-code card competes.
        val loading = PairScreenModel.build(AddPersonInput(
            networkRunning = true, ownName = "Maya", status = status, nowSec = 10, loadingQr = true,
        ), texts)
        assertTrue(loading.cards.filterIsInstance<PairCard.NoCode>().isEmpty())
        assertTrue(loading.loadingQr)
    }

    @Test fun omittedBlockedForgottenOrUnconfirmedRowsLeaveNoWaitingScreen() {
        // pair_status omits blocked/forgotten keys and far-apart completed rows the internet
        // store has not confirmed: the screen shows no card for them and never waits for one.
        val status = PairStatus.parse(JSONObject()
            .put("qr", JSONObject.NULL).put("refresh", false)
            .put("completed", JSONArray()).put("finishing", JSONArray())
            .put("one_sided", JSONArray()).put("finishing_internet", JSONArray()))
        val screen = PairScreenModel.build(AddPersonInput(
            networkRunning = true, nowSec = 10, status = status,
        ), texts)
        assertTrue(screen.cards.none {
            it is PairCard.Completed || it is PairCard.Finishing || it is PairCard.OneSided ||
                it is PairCard.FinishingInternet
        })
        assertFalse(ContactFlow.status(key, contact, emptyMap(), status).any)
        val queued = listOf(ContactSaveRow(key, "Maya", contactSaved = false))
        assertTrue(PairSaveRetry.rowsToRetry(status, queued).isEmpty())
        assertTrue(CompletedPairs.merge(status, emptyList(), emptySet()).isEmpty())
        val store = object : PairContactStore {
            val saved = mutableListOf<String>()
            val acked = mutableListOf<String>()
            override fun save(publicKey: String, name: String?): Boolean { saved += publicKey; return true }
            override fun acknowledge(publicKey: String): Boolean { acked += publicKey; return true }
        }
        val outcome = PairContactSaver(store).savePending(PairSaveRetry.rowsToRetry(status, queued))
        assertEquals(0, outcome.rows)
        assertTrue(store.saved.isEmpty() && store.acked.isEmpty())
    }

    @Test fun ownQrSizingPrefers240DpCapsToCardWidthAndDrawsWholePixelsPerModule() {
        assertEquals(240f, ownQrTargetDp(920f, 1f))
        assertEquals(220f, ownQrTargetDp(840f, 1f))
        assertEquals(200f, ownQrTargetDp(740f, 1f))
        assertEquals(180f, ownQrTargetDp(600f, 1f))
        assertTrue("large fonts leave room for Scan", ownQrTargetDp(920f, 1.4f) < 240f)
        // 45 rows already include the 4-module quiet zone; no second quiet zone is added.
        assertEquals(14, qrSharpScale(45, 630))
        assertEquals(630, qrSharpSidePx(45, 630))
        assertEquals(13, qrSharpScale(45, 605))
        assertEquals(585, qrSharpSidePx(45, 605))
        assertEquals(0, qrSharpSidePx(45, 0))
        assertEquals(1, qrSharpScale(45, 45))
        // Slightly rounded corners stay inside two modules, well inside the quiet zone.
        assertEquals(28, qrCornerRadiusPx(45, 630, 100))
        assertEquals(12, qrCornerRadiusPx(45, 630, 12))
        assertEquals(LEGACY_QR_TARGET_DP, ownQrTargetDp(920f, 1f))
    }

    @Test fun stateShowsRefreshCollisionFinishingAndCompletedCorrectly() {
        val internetOn = InternetModel(JSONObject().put("enabled", true).put("state", "on"))
        val qr = PairQr(invite, "https://pathweft.com/i#n=Maya&i=AX", "Maya", "on_screen", 1000L,
            listOf("010", "101"), accepting = true, foreground = true)
        val completed = PairOutgoing.parse(outgoing("challenged").put("state", "completed")
            .put("digits_visible", false).put("match_code", JSONObject.NULL).put("also_internet", false), "completed")
        val clean = PairStatus(
            qr = qr, refresh = true, incoming = null, outgoing = null,
            completed = listOf(completed),
            finishing = listOf(PairFinishing(invite, contact, key, "Maya", 100L, false)),
            oneSided = emptyList(), finishingInternet = emptyList(),
        )
        val screen = PairScreenModel.build(AddPersonInput(
            networkRunning = true, internet = internetOn, internetLabel = "On · 2 relays",
            ownName = "Maya", status = clean, nowSec = 900, collisionWarning = true,
        ), texts)
        assertTrue(screen.needsRefresh)
        assertTrue(screen.collisionWarning)
        assertEquals(texts.text(PairMsg.NOTICE_COLLISION), screen.notice)
        assertEquals("One-time code · expires 15 min after closing", screen.badge)
        assertTrue(screen.shareEnabled)
        assertEquals("Creates a separate remote-only link", screen.shareHint)
        // Completed row yields Connected card, finishing yields Finishing card (never success).
        val completedCard = screen.cards.filterIsInstance<PairCard.Completed>().single()
        assertEquals("Connected with \u2068Ravi\u2069", completedCard.title)
        assertEquals("Both phones verified each other in person. Nearby path is ready.", completedCard.text)
        assertEquals(listOf("Verified in person"), completedCard.chips)
        val finishing = screen.cards.filterIsInstance<PairCard.Finishing>().single()
        assertTrue(finishing.badge, finishing.badge.contains("Finishing"))
        assertTrue(finishing.title.contains("Waiting for"))
        assertTrue(finishing.title.contains("Maya"))
        assertFalse(finishing.title.contains("Finishing"))
        assertFalse(finishing.title.startsWith("Connected"))
    }

    @Test fun offlineShowsNearbyBadgeDisabledShareAndNetworkOff() {
        val off = PairScreenModel.build(AddPersonInput(
            networkRunning = true, internet = InternetModel(JSONObject().put("enabled", false).put("state", "off")),
            internetLabel = "Off", qr = PairQr(invite, "pathweft:contact-invite/1/AZ", "Maya", "offline_only", 0L,
                listOf("010", "101")), nowSec = 10,
        ), texts)
        assertEquals("Nearby only · Internet is off", off.badge)
        assertFalse(off.shareEnabled)
        assertEquals("Internet is off. Turn Internet on in Settings to share invite links.", off.shareHint)
        assertTrue(off.networkOff.not())

        val stopped = PairScreenModel.build(AddPersonInput(networkRunning = false, nowSec = 10), texts)
        assertTrue(stopped.networkOff)
        assertTrue(stopped.qrRows.isEmpty())
        assertEquals(texts.text(PairMsg.NETWORK_OFF_TITLE), stopped.networkOffTitle)
    }

    @Test fun checkingFallbackWaitsFiveSecondsAndNeedsInternetAndInternetCapableCode() {
        val row = PairOutgoing.parse(outgoing("checking"))
        assertFalse(fallbackAvailable(row, internetOn = true, scannedCanFallback = true, elapsedSinceScanMs = 4999))
        assertTrue(fallbackAvailable(row, internetOn = true, scannedCanFallback = true, elapsedSinceScanMs = 5000))
        val native = PairOutgoing.parse(outgoing("checking").put("checking_can_fallback", true))
        assertTrue(fallbackAvailable(native, true, true, elapsedSinceScanMs = 0))
        assertFalse(fallbackAvailable(native, internetOn = false, scannedCanFallback = true, elapsedSinceScanMs = 9000))
        assertFalse(fallbackAvailable(native, internetOn = true, scannedCanFallback = false, elapsedSinceScanMs = 9000))
        assertFalse(fallbackAvailable(PairOutgoing.parse(outgoing("challenged")), true, true, 9000))
        // The card carries the button only when allowed.
        val screen = PairScreenModel.build(AddPersonInput(
            networkRunning = true,
            internet = InternetModel(JSONObject().put("enabled", true).put("state", "on")),
            status = PairStatus(null, false, null, row, emptyList(), emptyList(), emptyList(), emptyList()),
            nowSec = 0, elapsedSinceScanMs = 4000, scannedCanFallback = true,
        ), texts)
        val checking = screen.cards.filterIsInstance<PairCard.Checking>().single()
        assertNull(checking.fallbackLabel)
        assertEquals("Checking with \u2068Ravi\u2069 nearby…", checking.title)
        val later = PairScreenModel.build(AddPersonInput(
            networkRunning = true,
            internet = InternetModel(JSONObject().put("enabled", true).put("state", "on")),
            status = PairStatus(null, false, null, row, emptyList(), emptyList(), emptyList(), emptyList()),
            nowSec = 0, elapsedSinceScanMs = 5000, scannedCanFallback = true,
        ), texts)
        assertEquals("Reach over the internet instead", later.cards.filterIsInstance<PairCard.Checking>().single().fallbackLabel)
        // Expired checking shows the plain no-nearby-link wording.
        val expired = PairScreenModel.build(AddPersonInput(
            networkRunning = true,
            internet = InternetModel(JSONObject().put("enabled", true).put("state", "on")),
            status = PairStatus(null, false, null, PairOutgoing.parse(outgoing("checking").put("checking_expired", true)),
                emptyList(), emptyList(), emptyList(), emptyList()),
            nowSec = 0, elapsedSinceScanMs = 130000, scannedCanFallback = true,
        ), texts)
        val expiredCard = expired.cards.filterIsInstance<PairCard.Checking>().single()
        assertTrue(expiredCard.expired)
        assertEquals("No nearby link yet", expiredCard.title)
        assertEquals("Reach over the internet instead", expiredCard.fallbackLabel)
    }

    @Test fun cardsForPendingReadyOneSidedAndAlreadyContact() {
        val pending = PendingRow(invite, contact, key, "Maya", code, listOf("wss://nos.lol/"), 1000L, "waiting_for_approval")
        val ready = ReadyRow(invite, contact, key, "Maya", code, 7 * 86400L + 1000L, false, "ready_to_finish")
        val already = ready.copy(publicKey = "f".repeat(128), alreadyContact = true, name = "Maya")
        val oneSided = OneSidedContact(contact, key, "Ravi", 5L)
        val status = PairStatus(null, false, null, null, emptyList(),
            emptyList(), listOf(oneSided), emptyList())
        val screen = PairScreenModel.build(AddPersonInput(
            networkRunning = true,
            internet = InternetModel(JSONObject().put("enabled", true).put("state", "on")),
            pendingOutgoing = PendingOutgoing(listOf(pending), listOf(ready, already), emptyList()),
            status = status, requests = listOf(IncomingRequestSummary("Ravi", 1000L)),
            activeInvites = listOf(ActiveInviteSummary("1", 1000L)), nowSec = 900,
        ), texts)
        val reviews = screen.cards.filterIsInstance<PairCard.IncomingRequests>().single()
        assertEquals(1, reviews.count)
        assertEquals("1 person wants to connect", reviews.title)
        assertEquals("Review", reviews.actionLabel)
        val pendingCard = screen.cards.filterIsInstance<PairCard.Pending>().single()
        assertEquals("\u2068Maya\u2069 · Waiting for approval", pendingCard.title)
        assertEquals("Ends in 1 min", pendingCard.detail)
        val readyCards = screen.cards.filterIsInstance<PairCard.Ready>()
        assertEquals(2, readyCards.size)
        assertEquals("\u2068Maya\u2069 approved your request. Confirm the safety code to finish.", readyCards[0].detail)
        assertEquals("This is already your contact. No code check is needed.", readyCards[1].detail)
        assertTrue(readyCards[1].alreadyContact)
        val oneSidedCard = screen.cards.filterIsInstance<PairCard.OneSided>().single()
        assertEquals("One-sided until they scan you", oneSidedCard.badge)
        assertTrue(oneSidedCard.detail.contains("Ravi"))
        assertEquals("1 shared link unused · ends in 1 min", screen.activeInvites?.detail)
        assertEquals("Active invite links", screen.activeInvites?.title)
        // Finish screen: already contact needs no tick; expired cannot finish.
        val finish = FinishConnectingModel.build(listOf(ready, already), 900, texts)
        assertEquals(2, finish.cards.size)
        assertFalse(FinishConnectingModel.canFinish(finish.cards[0], checked = false, submitting = false))
        assertTrue(FinishConnectingModel.canFinish(finish.cards[0], checked = true, submitting = false))
        assertFalse(FinishConnectingModel.canFinish(finish.cards[0], checked = true, submitting = true))
        assertTrue(FinishConnectingModel.canFinish(finish.cards[1], checked = false, submitting = false))
        assertEquals("Confirm within 7 days.", finish.cards[0].expiryText)
        val late = FinishConnectingModel.build(listOf(ready), 7 * 86400L + 1001L, texts)
        assertTrue(late.cards.single().expired)
        assertFalse(FinishConnectingModel.canFinish(late.cards.single(), checked = true, submitting = false))
        assertEquals(texts.text(PairMsg.FINISH_EXPIRED), late.cards.single().expiryText)
    }

    @Test fun legacyCardSheetSaysOneSidedAndAlreadyContact() {
        val info = LegacyCardInfo(contact, key, "Ravi", code)
        val screen = LegacyCardModel.build(info, alreadyContact = false, texts)
        assertEquals("Add \u2068Ravi\u2069?", screen.title)
        assertTrue(screen.message, screen.message.contains("also have to scan your card"))
        assertEquals("One-sided until they scan you", screen.badge)
        assertEquals(6, screen.codeGroups.size)
        val already = LegacyCardModel.build(info, alreadyContact = true, texts)
        assertEquals(texts.text(PairMsg.LEGACY_ALREADY), already.message)
        assertTrue(already.alreadyContact)
    }

    @Test fun scanAndDecideAlsoInternetTriStateSendsBoolForNewAndOmitsForSavedRepair() {
        val hexKey = "abcdef0123456789".repeat(8)
        val raw = ByteArray(65)
        raw[0] = 1
        for (index in 0 until 64) {
            val hi = hexKey[index * 2].digitToInt(16)
            val lo = hexKey[index * 2 + 1].digitToInt(16)
            raw[index + 1] = ((hi shl 4) or lo).toByte()
        }
        val body = java.util.Base64.getUrlEncoder().withoutPadding().encodeToString(raw)
        val nearby = QrFrameDecoder.CONTACT_INVITE_PREFIX + body
        val link = "https://pathweft.com/i#i=$body"
        assertEquals(hexKey, scanInviteKey(nearby))
        assertEquals(hexKey, scanInviteKey(link))
        assertNull(scanInviteKey("not an invite"))

        // New contact: switch is on by default and the payload always carries true/false.
        assertEquals(true, scanAlsoInternet(nearby, emptySet()))
        val newPayload = pairScanPayload(nearby, PairScanSource.CAMERA, scanAlsoInternet(nearby, emptySet()))
        assertTrue(newPayload.has("also_internet"))
        assertEquals(true, newPayload.getBoolean("also_internet"))
        // Saved-contact repair/re-scan with no switch shown leaves also_internet out.
        assertNull(scanAlsoInternet(nearby, setOf(hexKey)))
        val savedPayload = pairScanPayload(link, PairScanSource.CAMERA, scanAlsoInternet(link, setOf(hexKey)))
        assertFalse(savedPayload.has("also_internet"))
        assertTrue(savedPayload.has("text") && savedPayload.has("source"))

        // pair_decide: shown sends true or false; not shown omits the key.
        val on = pairDecidePayload(session, code, switchShown = true, switchOn = true, name = "Maya")
        assertTrue(on.has("also_internet") && on.getBoolean("also_internet"))
        assertEquals("Maya", on.getString("name"))
        val off = pairDecidePayload(session, code, switchShown = true, switchOn = false)
        assertTrue(off.has("also_internet"))
        assertEquals(false, off.getBoolean("also_internet"))
        val repair = pairDecidePayload(session, code, switchShown = false, switchOn = true)
        assertFalse(repair.has("also_internet"))
        assertFalse(IncomingSheetModel(session, invite, "Maya", code, 0, 1000).alsoInternetShown.not())
        assertFalse(IncomingSheetModel(session, invite, "Maya", code, 0, 1000, alsoInternetShown = false).alsoInternetShown)
    }

    @Test fun oneSidedRowCarriesContactSaved() {
        assertTrue(OneSidedContact.parse(JSONObject().put("public_key", key).put("contact_saved", true)).contactSaved)
        assertFalse(OneSidedContact.parse(JSONObject().put("public_key", key)).contactSaved)
        assertFalse(OneSidedContact.parse(JSONObject().put("public_key", key).put("contact_saved", false)).contactSaved)
    }

    @Test fun noSecretsInToString() {
        val secretTexts = listOf("https://pathweft.com/i#n=Maya&i=SUPERSECRET", "482 917", "48213 90577 16342 70951 38826 05417",
            "Maya", key, contact, invite, session)
        val objects = listOf<Any>(
            PairQr(invite, "https://pathweft.com/i#n=Maya&i=SUPERSECRET", "Maya", "on_screen", 1L, listOf("010")),
            PairIncoming.parse(JSONObject().put("session_id", session).put("invite_id", invite)
                .put("public_key", key).put("contact", contact).put("name", "Maya").put("code", code)),
            PairOutgoing.parse(outgoing("challenged").put("match_code", "482 917").put("digits_visible", true)
                .put("session_id", session)),
            PairStatus.parse(JSONObject().put("qr", JSONObject().put("text", "https://pathweft.com/i#n=Maya&i=SUPERSECRET")
                .put("name", "Maya").put("kind", "on_screen").put("qr", JSONArray(listOf("1"))))
                .put("incoming", JSONObject().put("session_id", session).put("public_key", key)
                    .put("contact", contact).put("name", "Maya").put("code", code))),
            PendingOutgoing.parse(JSONObject().put("pending", JSONArray().put(JSONObject().put("public_key", key)
                .put("contact", contact).put("name", "Maya").put("code", code)))).also { },
            PairScanResult.Pairing("internet_invite", invite, contact, key, "Maya", PairOutgoing.parse(outgoing())),
            PairScanResult.LegacyCard(contact, key, "Maya"),
            LegacyCardInfo(contact, key, "Ravi", code),
            LegacyCardModel.build(LegacyCardInfo(contact, key, "Ravi", code), false, texts),
            IncomingSheetModel(session, invite, "Maya", code, 0, 120000).also { it.digits.set("482917") },
            DigitsField().also { it.set("482917") },
            FinishConnectingModel.build(listOf(ReadyRow(invite, contact, key, "Maya", code, 1000L, false, "ready")), 0, texts),
            PairScreenModel.build(
                AddPersonInput(
                    networkRunning = true,
                    status = PairStatus.parse(
                        JSONObject()
                            .put("finishing", JSONArray().put(JSONObject().put("public_key", key).put("name", "Maya")))
                            .put("one_sided", JSONArray().put(JSONObject().put("public_key", key).put("name", "Ravi")))
                    ),
                    pendingOutgoing = PendingOutgoing.parse(
                        JSONObject().put("pending", JSONArray().put(
                            JSONObject().put("public_key", key).put("name", "Maya").put("code", code)
                        ))
                    ),
                    nowSec = 0,
                ),
                texts,
            ),
            EntryRoute.Scan("https://pathweft.com/i#n=Maya&i=SUPERSECRET", PairScanSource.CAMERA, true),
            EntryRoute.OpenInvite(InviteLink(null, QrFrameDecoder.INTERNET_INVITE_PREFIX + "SUPERSECRET")),
            ContactSaveRow(key, "Maya", false),
        )
        val forbidden = listOf("SUPERSECRET", "482 917", "482917", "48213", "Maya", "Ravi", key.take(8), contact.take(8), invite.take(8))
        for (obj in objects) {
            val text = obj.toString()
            for (secret in forbidden) assertFalse("${obj::class.simpleName} toString leaked $secret: $text", text.contains(secret))
        }
        assertFalse(texts.text(PairMsg.INTRO).contains("Maya"))
    }

    @Test fun incomingSheetDefaultsAndErrors() {
        val sheet = IncomingSheetModel(session, invite, "Maya", code, 0, 120000)
        assertTrue("Also reach over the internet is on by default", sheet.alsoInternet)
        assertFalse(sheet.canConfirm)
        assertFalse(sheet.digitsMatchByNative)
        sheet.digits.set("12 34")
        assertEquals("1234", sheet.digits.text)
        assertFalse(sheet.canConfirm)
        sheet.digits.set("123456")
        sheet.typedName = "  Ravi  "
        assertEquals("Ravi", sheet.typedName)
        assertTrue(sheet.canConfirm)
        sheet.submit()
        assertFalse(sheet.canConfirm)
        sheet.onError("expired")
        assertTrue(sheet.expired)
        assertFalse(sheet.canConfirm)
        assertEquals("expired", sheet.lastError)
        sheet.onError("session_closed")
        assertTrue(sheet.closed)
        assertEquals("session_closed", sheet.lastError)
        // syncWrongAttempts keeps the native count for the tries-left text.
        val other = IncomingSheetModel(session, invite, "Maya", code, 0, 120000)
        other.onWrongDigits(1)
        other.syncWrongAttempts(3)
        assertEquals(3, other.wrongAttempts)
        assertEquals(2, other.triesLeft)
        // Sheet toString never carries typed digits or the safety code.
        other.digits.set("482917")
        assertFalse(other.toString().contains("482917"))
        assertFalse(other.toString().contains("48213"))
        assertFalse(other.toString().contains("Maya"))
    }

    @Test fun timeLeftIsPlainAndBoundariesWork() {
        assertEquals(TimeLeft.Ended, timeLeft(0))
        assertEquals(TimeLeft.Ended, timeLeft(-1))
        assertEquals(TimeLeft.UnderMinute, timeLeft(59_999))
        assertEquals(TimeLeft.Minutes(1), timeLeft(60_000))
        assertEquals(TimeLeft.Minutes(45), timeLeft(45 * 60_000L))
        assertEquals(TimeLeft.Hours(1), timeLeft(3_600_000L))
        assertEquals(TimeLeft.Hours(23), timeLeft(23 * 3_600_000L + 59 * 60_000L))
        assertEquals(TimeLeft.Days(1), timeLeft(24 * 3_600_000L))
        assertEquals(TimeLeft.Days(7), timeLeft(7 * 24 * 3_600_000L))
        assertEquals(TimeLeft.Unknown, timeLeft(null))
        assertNull(timeLeftSeconds(0, 100))
        assertEquals(TimeLeft.Hours(1), timeLeftSeconds(3700, 100))
    }
}
