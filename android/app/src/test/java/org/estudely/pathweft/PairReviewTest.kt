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
import java.time.ZoneId
import java.util.Locale
import javax.xml.parsers.DocumentBuilderFactory

class PairReviewTest {
    private val texts = PairXmlTexts
    private val key = "a".repeat(128)
    private val contact = "b".repeat(64)
    private val otherKey = "c".repeat(128)
    private val otherContact = "d".repeat(64)
    private val invite = "e".repeat(64)
    private val session = "f".repeat(128)
    private val code = "48213 90577 16342 70951 38826 05417"
    private val url = "https://pathweft.com/i#n=Ravi&i=AQJk9xQ2testbody0123456789"

    private fun xmlTemplates(): List<Pair<String, String>> {
        val out = mutableListOf<Pair<String, String>>()
        val root = DocumentBuilderFactory.newInstance().newDocumentBuilder()
            .parse(File("src/main/res/values/pair.xml")).documentElement
        for (i in 0 until root.childNodes.length) {
            val node = root.childNodes.item(i) as? Element ?: continue
            when (node.tagName) {
                "string" -> out += node.getAttribute("name") to node.textContent
                "plurals" -> for (j in 0 until node.childNodes.length) {
                    val item = node.childNodes.item(j) as? Element ?: continue
                    out += "${node.getAttribute("name")}:${item.getAttribute("quantity")}" to item.textContent
                }
            }
        }
        return out
    }

    @Test fun everyPairStringHasSequentialPlaceholdersAndFormatsWithRealTexts() {
        val placeholder = Regex("%(\\d+)\\$([sd])")
        for ((name, template) in xmlTemplates()) {
            val matches = placeholder.findAll(template).toList()
            if (matches.isNotEmpty()) {
                val indexes = matches.map { it.groupValues[1].toInt() }
                // Exactly 1..max: a string with %2$s but no %1$s crashes a caller that passes one argument.
                assertEquals("$name placeholders $indexes", (1..(indexes.maxOrNull() ?: 0)).toList(), indexes.distinct().sorted())
                val args = (1..indexes.max()).map { n ->
                    val type = matches.first { it.groupValues[1].toInt() == n }.groupValues[2]
                    if (type == "d") 1 else "sample"
                }.toTypedArray()
                val formatted = String.format(Locale.ENGLISH, template, *args)
                assertFalse("$name still has a placeholder: $formatted", placeholder.containsMatchIn(formatted))
            }
        }
        // The real strings are used, not fakes: a request without a note formats cleanly.
        val screen = PairScreenModel.build(AddPersonInput(
            networkRunning = true, nowSec = 100,
            requests = listOf(IncomingRequestSummary(null, 160)),
        ), texts)
        val card = screen.cards.filterIsInstance<PairCard.IncomingRequests>().single()
        assertEquals("Used your link · ends in 1 min", card.detail)
        assertFalse(card.detail.contains("%"))
    }

    @Test fun claimedNamesAreNotSavedBlindly() {
        val names = mapOf(otherKey to "Ravi")
        val contacts = listOf(otherKey)
        // A clashing claimed name is left empty; a fresh valid one is kept; own name is refused; empty stays empty.
        assertNull(PairNames.safeNameToSave("Ravi", key, contacts, names, "Maya"))
        assertNull(PairNames.safeNameToSave("Maya", key, contacts, names, "Maya"))
        assertEquals("Sam", PairNames.safeNameToSave("Sam", key, contacts, names, "Maya"))
        assertNull(PairNames.safeNameToSave("", key, contacts, names, "Maya"))
        // The request approve screen never falls back to the invite's claimed name.
        assertNull(PairNames.requestApprovedName("", null))
        assertEquals("Ravi", PairNames.requestApprovedName("", "Ravi"))
        assertEquals("Sam", PairNames.requestApprovedName("Sam", null))
        // Service rows from pair_status carry no name at all.
        val status = PairStatus.parse(JSONObject().put("finishing", JSONArray().put(JSONObject()
            .put("public_key", key).put("name", "Claimed").put("contact_saved", false))))
        assertNull(ContactSaveRow.from(status).single().name)
        // A small store using the same rule saves the key but leaves a clashing name empty.
        val savedNames = HashMap<String, String>()
        val nameStore = object : PairContactStore {
            override fun save(publicKey: String, name: String?): Boolean {
                val safe = PairNames.safeNameToSave(name, publicKey, contacts, savedNames + names, "Maya")
                if (safe != null) savedNames[publicKey] = safe
                return true
            }
            override fun acknowledge(publicKey: String): Boolean = true
        }
        PairContactSaver(nameStore).saveOne(key, "Ravi")
        assertFalse(savedNames.containsKey(key))
        PairContactSaver(nameStore).saveOne(key, "Sam")
        assertEquals("Sam", savedNames[key])
        // The incoming sheet only offers what is in the field; an emptied field offers no claimed name.
        val sheet = IncomingSheetModel(session, invite, "Maya", code, 0, 1000)
        sheet.typedName = ""
        assertNull(sheet.onTypedNameForSubmit())
    }

    @Test fun aPastedLinkReachesTheInvitePageWithItsNameAndOneWithoutStillWorks() {
        val invite = QrFrameDecoder.INTERNET_INVITE_PREFIX + "AQJk9xQ2testbody0123456789"
        val named = "https://pathweft.com/i#n=Sam&i=AQJk9xQ2testbody0123456789"
        for (text in listOf(named, "Sam invites you to chat on Pathweft.\n$named\nThe link ends in 24 hours.")) {
            val route = routeEntry(text, PairScanSource.PASTE, true) as EntryRoute.OpenInvite
            InviteLinkHandover.hand(route.link, fromClipboard = true)
            val handed = InviteLinkHandover.take()
            assertEquals("Sam", handed.link?.name)
            assertEquals(InviteLink("Sam", invite), handed.link)
            assertTrue(handed.fromClipboard)
        }
        assertEquals("Sam wants to connect over Pathweft. The name comes from the link. You can check the safety code below if you like.",
            texts.text(PairMsg.INVITE_INTRO_NAMED, "Sam"))
        val unnamed = routeEntry("https://pathweft.com/i#i=AQJk9xQ2testbody0123456789",
            PairScanSource.PASTE, true) as EntryRoute.OpenInvite
        assertEquals(InviteLink(null, invite), unnamed.link)
        assertEquals("Someone wants to connect over Pathweft. You can check the safety code below if you like.",
            texts.text(PairMsg.INVITE_INTRO))
    }

    @Test fun fallbackParsesAUrlBeforeCancellingAndCameraStillScansTheUrl() {
        val canonical = canonicalInviteText(url)
        assertEquals(QrFrameDecoder.INTERNET_INVITE_PREFIX + "AQJk9xQ2testbody0123456789", canonical)
        assertEquals(QrFrameDecoder.INTERNET_INVITE_PREFIX + "AQJk", canonicalInviteText(QrFrameDecoder.INTERNET_INVITE_PREFIX + "AQJk"))
        assertNull(canonicalInviteText("https://pathweft.com/i#bad"))
        assertNull(canonicalInviteText("not a code"))
        // A camera scan sends the URL to pair_scan (source camera); the pairing result carries the format.
        assertEquals(EntryRoute.Scan(url, PairScanSource.CAMERA, true), routeEntry(url, PairScanSource.CAMERA, true))
        val parsed = PairScanResult.parse(JSONObject().put("kind", "pairing").put("format", "internet_invite")
            .put("invite_id", invite).put("public_key", key).put("contact", contact).put("name", "Ravi")
            .put("outgoing", JSONObject().put("state", "checking").put("invite_id", invite))) as PairScanResult.Pairing
        assertEquals("internet_invite", parsed.format)
        // A pasted URL opens the Invite screen straight away, with the claimed name.
        assertEquals(EntryRoute.OpenInvite(InviteLink("Ravi", QrFrameDecoder.INTERNET_INVITE_PREFIX + "AQJk9xQ2testbody0123456789")),
            routeEntry(url, PairScanSource.PASTE, true))
    }

    private fun outgoing(state: String, contactId: String = contact, publicKey: String = key) = PairOutgoing(
        state = state, inviteId = "", publicKey = publicKey, contact = contactId, name = "Ravi", code = code,
        sessionId = null, matchCode = null, digitsVisible = false, digitsRemainingMs = 0, alsoInternet = true,
        checkingCanFallback = false, checkingExpired = false, contactSaved = false, reqHashCount = 0, expiresInMs = 0,
    )

    @Test fun completedStaysAfterPairSavedRemovesTheRowUntilDoneOrLeaving() {
        val initial = PairStatus(null, false, null, null, listOf(outgoing("completed")), emptyList(), emptyList(), emptyList())
        val event = JSONObject().put("event", "pair_completed").put("details", JSONObject()
            .put("contact", contact).put("public_key", key).put("name", "Ravi").put("also_internet", true)
            .put("role", "a").put("kind", "local"))
        val recent = CompletedPairs.add(emptyList(), event.getJSONObject("details"))
        // The background save calls pair_saved and the fake pair_status removes completed rows, as the node does.
        val afterSaved = initial.copy(completed = emptyList())
        val merged = CompletedPairs.merge(afterSaved, recent, emptySet())
        assertEquals(listOf(key), merged.map { it.publicKey })
        val shown = PairScreenModel.build(AddPersonInput(networkRunning = true, nowSec = 0, status = afterSaved.copy(completed = merged)), texts)
        val card = shown.cards.filterIsInstance<PairCard.Completed>().single()
        assertTrue(card.title.contains("Ravi"))
        // Done only dismisses: hidden and recent removal, no second save.
        val hidden = setOf(key)
        assertTrue(CompletedPairs.merge(afterSaved, recent, hidden).isEmpty())
        assertTrue(CompletedPairs.dismiss(recent, key).isEmpty())
        // Leaving the screen clears the in-memory result.
        assertTrue(CompletedPairs.merge(afterSaved, emptyList(), emptySet()).isEmpty())
    }

    @Test fun internetPathChipComesOnlyFromTheAppsInternetStateForThisPerson() {
        val completed = outgoing("completed")
        val offline = InternetModel(JSONObject().put("enabled", true).put("state", "on").put("contacts", JSONArray()))
        val none = PairScreenModel.build(AddPersonInput(
            networkRunning = true, internet = offline, nowSec = 0,
            status = PairStatus(null, false, null, null, listOf(completed), emptyList(), emptyList(), emptyList()),
        ), texts).cards.filterIsInstance<PairCard.Completed>().single()
        assertEquals(listOf("Verified in person"), none.chips)
        assertFalse(none.internetReady)
        assertTrue(none.text.endsWith("Nearby path is ready."))

        val bound = InternetModel(JSONObject().put("enabled", true).put("state", "on")
            .put("contacts", JSONArray().put(JSONObject().put("contact", contact).put("public_key", key).put("state", "active"))))
        val ready = PairScreenModel.build(AddPersonInput(
            networkRunning = true, internet = bound, nowSec = 0,
            status = PairStatus(null, false, null, null, listOf(completed), emptyList(), emptyList(), emptyList()),
        ), texts).cards.filterIsInstance<PairCard.Completed>().single()
        assertEquals(listOf("Verified in person", "Internet path ready"), ready.chips)
        assertTrue(ready.internetReady)
        assertTrue(ready.text.contains("Nearby and internet paths are ready."))
    }

    @Test fun farApartCompletedRowIsSafeShowsRemoteTextWithoutDigitsAndIsSaved() {
        val json = JSONObject()
            .put("state", "completed").put("invite_id", invite).put("public_key", key).put("contact", contact)
            .put("name", "Ravi").put("code", code)
            .put("session_id", JSONObject.NULL).put("match_code", JSONObject.NULL)
            .put("digits_visible", false).put("digits_remaining_ms", 0).put("also_internet", true)
            .put("checking_can_fallback", false).put("checking_expired", false)
            .put("contact_saved", false).put("req_hash_count", 0).put("expires_in_ms", 60000L)
        val row = PairOutgoing.parse(json, "completed")
        assertNull(row.sessionId)
        assertNull(row.matchCode)
        assertEquals(0, row.reqHashCount)
        assertTrue(row.farApart)
        assertNull(row.visibleMatchCode())
        val status = PairStatus(null, false, null, null, listOf(row), emptyList(), emptyList(), emptyList())
        val bound = InternetModel(JSONObject().put("enabled", true).put("state", "on")
            .put("contacts", JSONArray().put(JSONObject().put("contact", contact).put("public_key", key).put("state", "active"))))
        val card = PairScreenModel.build(AddPersonInput(
            networkRunning = true, internet = bound, nowSec = 0, status = status,
        ), texts).cards.filterIsInstance<PairCard.Completed>().single()
        assertEquals("Connected with \u2068Ravi\u2069", card.title)
        assertTrue(card.text.contains("Both phones confirmed"))
        for (bad in listOf("in person", "together", "Verified in person")) {
            assertFalse(card.text, card.text.contains(bad, ignoreCase = true))
        }
        assertFalse(card.chips.contains("Verified in person"))
        assertTrue(card.chips.contains("Internet path ready"))
        val shown = listOf(card.title, card.text, card.chips.joinToString()) + card.toString()
        assertFalse(shown.joinToString().contains("482 917"))
        assertFalse(shown.joinToString().contains("482917"))
        // The app saves the far-apart completed row and calls pair_saved.
        val rows = ContactSaveRow.from(status)
        assertEquals(listOf(key), rows.map { it.publicKey })
        assertFalse(rows.single().contactSaved)
        val saved = mutableListOf<String>()
        val acked = mutableListOf<String>()
        val store = object : PairContactStore {
            override fun save(publicKey: String, name: String?): Boolean { saved += publicKey; return true }
            override fun acknowledge(publicKey: String): Boolean { acked += publicKey; return true }
        }
        val outcome = PairContactSaver(store).savePending(rows)
        assertTrue(outcome.ok)
        assertEquals(listOf(key), saved)
        assertEquals(listOf(key), acked)
    }

    @Test fun incomingSessionCardAndStableCardKeys() {
        val incoming = PairIncoming(session, invite, "1".repeat(64), key, contact, "Maya", code, 0, 120000)
        val shown = PairScreenModel.build(AddPersonInput(
            networkRunning = true, nowSec = 0,
            status = PairStatus(null, false, incoming, null, emptyList(), emptyList(), emptyList(), emptyList()),
        ), texts)
        val card = shown.cards.filterIsInstance<PairCard.IncomingSession>().single()
        assertEquals("\u2068Maya\u2069 wants to connect", card.title)
        assertEquals("Open", card.actionLabel)
        assertEquals(session, card.sessionId)
        assertTrue(card.key.contains(session))
        // Keys come from identities, never list indexes: reordering leaves every key the same.
        fun keys(swap: Boolean): List<String> {
            val p = listOf(
                PendingRow(invite, contact, key, "Maya", code, emptyList(), 1000, "waiting_for_approval"),
                PendingRow("2".repeat(64), otherContact, otherKey, "Sam", code, emptyList(), 1000, "waiting_for_approval"),
            ).let { if (swap) it.reversed() else it }
            val r = listOf(
                ReadyRow(invite, contact, key, "Maya", code, 7 * 86400, false, "ready_to_finish"),
                ReadyRow("2".repeat(64), otherContact, otherKey, "Sam", code, 7 * 86400, false, "ready_to_finish"),
            ).let { if (swap) it.reversed() else it }
            val screen = PairScreenModel.build(AddPersonInput(
                networkRunning = true, nowSec = 0, pendingOutgoing = PendingOutgoing(p, r, emptyList()),
            ), texts)
            return screen.cards.filter { it is PairCard.Pending || it is PairCard.Ready }.map { it.key }.sorted()
        }
        assertEquals(keys(false), keys(true))
        assertTrue(keys(false).any { it.contains(key) })
        assertFalse(keys(false).any { it.endsWith(":0") || it.endsWith(":1") })
    }

    @Test fun finishingBadgesDoNotRepeatTitlesOrLeavePlaceholders() {
        val finishing = PairFinishing(invite, contact, key, "Maya", 1L, false)
        val finishingInternet = PairFinishingInternet(invite, contact, key, "Maya", 1L, "waiting_for_other_phone")
        val status = PairStatus(null, false, null, null, emptyList(), listOf(finishing), emptyList(), listOf(finishingInternet))
        val screen = PairScreenModel.build(AddPersonInput(networkRunning = true, nowSec = 0, status = status), texts)
        val local = screen.cards.filterIsInstance<PairCard.Finishing>().single()
        assertEquals("Finishing…", local.badge)
        assertEquals("Waiting for \u2068Maya\u2069’s phone", local.title)
        assertFalse(local.badge == local.title)
        val internet = screen.cards.filterIsInstance<PairCard.FinishingInternet>().single()
        assertEquals("Finishing…", internet.badge)
        assertEquals("Waiting for \u2068Maya\u2069’s phone", internet.title)
        assertFalse(internet.badge == internet.title)
        for (text in listOf(local.badge, local.title, local.detail, internet.badge, internet.title, internet.detail)) {
            assertFalse(text, text.contains("%1\$s") || text.contains("%s") || text.contains("%d"))
        }
    }

    @Test fun finishConnectedOnlyForASavedUnblockedContact() {
        val active = ContactBlocks.Entry(contact, key, "Maya", false, false)
        val blocked = ContactBlocks.Entry(contact, key, "Maya", true, false)
        assertTrue(FinishingGate.canShowConnected(ContactBlocks.Sections(listOf(active), emptyList()), key, contact))
        assertFalse(FinishingGate.canShowConnected(ContactBlocks.Sections(emptyList(), listOf(blocked)), key, contact))
        assertFalse(FinishingGate.canShowConnected(ContactBlocks.Sections(emptyList(), emptyList()), key, contact))
        assertFalse(FinishingGate.canShowConnected(null, key, contact))
        assertFalse(FinishingGate.canShowConnected(ContactBlocks.Sections(listOf(active), emptyList()), key, otherContact))
    }

    @Test fun retryNeverSavesSomeoneDeletedOrBlockedMeanwhile() {
        val status = PairStatus(null, false, null, null, emptyList(),
            listOf(PairFinishing(invite, contact, key, "Maya", 1L, false)), emptyList(), emptyList())
        val queued = listOf(ContactSaveRow(key, "Sam", false))
        assertEquals(listOf(key), PairSaveRetry.rowsToRetry(status, queued).map { it.publicKey })
        // A name typed for the failed save is kept, though the fresh service row carries no name.
        assertEquals("Sam", PairSaveRetry.rowsToRetry(status, queued).single().name)
        // Deleted or blocked: the node removes the finishing record, so fresh pair_status has no row.
        val gone = status.copy(finishing = emptyList())
        assertTrue(PairSaveRetry.rowsToRetry(gone, queued).isEmpty())
        val store = object : PairContactStore {
            val saved = mutableListOf<String>()
            val acked = mutableListOf<String>()
            override fun save(publicKey: String, name: String?): Boolean { saved += publicKey; return true }
            override fun acknowledge(publicKey: String): Boolean { acked += publicKey; return true }
        }
        val outcome = PairContactSaver(store).savePending(PairSaveRetry.rowsToRetry(gone, queued))
        assertEquals(0, outcome.rows)
        assertTrue(store.saved.isEmpty() && store.acked.isEmpty())
        // Still present: the retry saves and acknowledges it.
        PairContactSaver(store).savePending(PairSaveRetry.rowsToRetry(status, queued))
        assertEquals(listOf(key), store.saved)
        assertEquals(listOf(key), store.acked)
    }

    @Test fun retryKeepsAnUnsavedOneSidedRowAndDropsItWhenGone() {
        val status = PairStatus(null, false, null, null, emptyList(), emptyList(),
            listOf(OneSidedContact(contact, key, "Maya", 1L, contactSaved = false)), emptyList())
        val queued = listOf(ContactSaveRow(key, "Sam", false))
        assertEquals(listOf(key), PairSaveRetry.rowsToRetry(status, queued).map { it.publicKey })
        assertTrue(PairSaveRetry.rowsToRetry(status.copy(oneSided = emptyList()), queued).isEmpty())
    }

    @Test fun contactListAndPersonPageShowFinishingAndWaitingBadges() {
        val times = NetworkTimes(ZoneId.of("UTC"), Locale.ENGLISH, is24Hour = true)
        val status = PairStatus(null, false, null, null, emptyList(),
            listOf(PairFinishing(invite, contact, key, "Maya", 1L, false)), emptyList(),
            listOf(PairFinishingInternet("2".repeat(64), otherContact, otherKey, "Sam", 1L, "waiting_for_other_phone")))
        val local = ContactFlow.status(key, contact, emptyMap(), status)
        assertTrue(local.finishing)
        assertFalse(local.waitingForPhone)
        val internet = ContactFlow.status(otherKey, otherContact, emptyMap(), status)
        assertTrue(internet.waitingForPhone)
        val none = ContactFlow.status("3".repeat(128), "4".repeat(64), emptyMap(), status)
        assertFalse(none.any)
        val input = PersonInput(
            id = contact, known = PersonInput.Known(key, "Ravi", false), running = false, nowMs = 0L, times = times,
            finishing = true, waitingForPhone = true,
        )
        val page = PersonModel.build(input, PersonXmlTexts)
        assertEquals("Finishing…", page.items.filterIsInstance<PersonItem.Note>().single { it.key == "finishing" }.text)
        assertEquals("Waiting for \u2068Ravi\u2069’s phone",
            page.items.filterIsInstance<PersonItem.Note>().single { it.key == "waiting_for_phone" }.text)
        val sections = ContactBlocks.Sections(listOf(ContactBlocks.Entry(contact, key, "Ravi", false, false),
            ContactBlocks.Entry(otherContact, otherKey, "Sam", false, false)), emptyList())
        val items = PersonModel.people(sections, null, PersonXmlTexts, flow = { k, id ->
            ContactFlow.status(k, id, emptyMap(), status)
        }).filterIsInstance<PersonModel.PeopleItem.Person>()
        assertEquals("Finishing…", items.single { it.id == contact }.text)
        assertEquals("Waiting for \u2068Sam\u2069’s phone", items.single { it.id == otherContact }.text)
        assertTrue(items.all { it.attention })
    }

    @Test fun legacyCardInternetSwitchBehavesAsInZeroThreeTwentySix() {
        val on = AddInternetSwitch(true)
        assertTrue(on.on)
        assertEquals(AddInternetSwitch.AfterAdd.NOTHING, on.afterAdd())
        assertEquals(AddInternetSwitch.Toggle.APPLIED, on.toggle(false))
        assertEquals(AddInternetSwitch.AfterAdd.REVOKE_AFTER_ADD, on.afterAdd())
        val off = AddInternetSwitch(false)
        assertFalse(off.on)
        assertEquals(AddInternetSwitch.Toggle.NEEDS_TURN_ON, off.toggle(true))
        assertFalse(off.on)
        off.turnedOn()
        assertTrue(off.on && off.internetOnNow)
        assertEquals(AddInternetSwitch.TextKind.ON, off.textKind)
    }

    @Test fun wordingNeverSaysEndsInSoonOrNowAndOfflineOffersOnlyWhatWorks() {
        val now = 1000L
        val requestUnknown = IncomingRequestSummary("Sam", 0)
        val requestEnded = IncomingRequestSummary(null, 500)
        val pendingEnded = PendingRow(invite, contact, key, "Maya", code, emptyList(), 500, "waiting_for_approval")
        val pendingUnknown = PendingRow("2".repeat(64), otherContact, otherKey, "Sam", code, emptyList(), 0, "waiting_for_approval")
        val screen = PairScreenModel.build(AddPersonInput(
            networkRunning = true, internet = InternetModel(JSONObject().put("enabled", true).put("state", "on")),
            nowSec = now, requests = listOf(requestUnknown, requestEnded),
            pendingOutgoing = PendingOutgoing(listOf(pendingEnded, pendingUnknown), emptyList(), emptyList()),
            activeInvites = listOf(ActiveInviteSummary(invite, 0)),
        ), texts)
        val details = screen.cards.mapNotNull { card ->
            when (card) {
                is PairCard.IncomingRequests -> card.detail
                is PairCard.Pending -> card.detail
                else -> null
            }
        } + listOfNotNull(screen.activeInvites?.detail)
        for (text in details) {
            assertFalse(text, text.contains("ends in soon", ignoreCase = true) || text.contains("ends in now", ignoreCase = true))
            assertFalse(text, text.contains("%"))
        }
        assertTrue(screen.activeInvites!!.detail.contains("1 shared link unused"))
        assertFalse(screen.activeInvites!!.detail.contains("ends in"))
        // Offline expired checking offers Scan again and Cancel, never the internet fallback.
        val offlineExpired = PairOutgoing.parse(JSONObject()
            .put("state", "checking").put("invite_id", invite).put("public_key", key).put("contact", contact)
            .put("name", "Ravi").put("code", code).put("checking_can_fallback", true).put("checking_expired", true))
        val offline = PairScreenModel.build(AddPersonInput(
            networkRunning = true, internet = InternetModel(JSONObject().put("enabled", false).put("state", "off")),
            status = PairStatus(null, false, null, offlineExpired, emptyList(), emptyList(), emptyList(), emptyList()),
            nowSec = 0, elapsedSinceScanMs = 200000, scannedCanFallback = true,
        ), texts).cards.filterIsInstance<PairCard.Checking>().single()
        assertNull(offline.fallbackLabel)
        assertEquals("Scan again", offline.scanAgainLabel)
        assertTrue(offline.cancelLabel.isNotEmpty())
    }

    @Test fun uiSourceGuardsForTheReviewFixes() {
        fun source(path: String) = File("src/main/java/org/estudely/pathweft/$path").readText()
        val add = source("AddPersonActivity.kt")
        val finish = source("FinishConnectingActivity.kt")
        val requests = source("InternetRequestsActivity.kt")
        val views = source("PairViews.kt")
        val node = source("NodeController.kt")
        val summary = source("AddPersonState.kt")
        // 11: not_running resets the QR request flag.
        assertTrue(Regex("else if \\(pairNotRunning\\)[\\s\\S]{0,300}qrRequestedForForeground = false").containsMatchIn(add))
        // 13: approval buttons ignore touches under another window.
        assertTrue(add.split("filterTouchesWhenObscured = true").size - 1 >= 2)
        assertTrue(finish.contains("filterTouchesWhenObscured = true"))
        assertTrue(requests.contains("filterTouchesWhenObscured = true"))
        // 14: digit field uses a hint, not contentDescription.
        assertFalse(views.contains("contentDescription = label"))
        assertTrue(views.contains("hint = label"))
        // 15: own name has weight and cannot push Change name away.
        assertTrue(add.contains("LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f)"))
        // 12: in-place cards by stable key, not rebuilding all views.
        assertTrue(add.contains("cardHolders") && !add.contains("cardsBox.removeAllViews()"))
        assertTrue(finish.contains("holders") && !finish.contains("cardsBox.removeAllViews()"))
        assertFalse(summary.contains(":\$index"))
        // 10, 5, 16: legacy switch, Back card, offline finish, no Ends in now.
        assertTrue(add.contains("pair_legacy_also"))
        assertTrue(add.contains("sheetHiddenForSession") && add.contains("openIncomingSheet"))
        assertTrue(finish.contains("pair_turn_on"))
        // 2, 7, 8: validated name save, request source, gate and retry.
        assertFalse(Regex("val label = [^\\n]*inviteName").containsMatchIn(requests))
        assertTrue(requests.contains("FinishingGate.canShowConnected"))
        assertTrue(node.contains("PairNames.safeNameToSave") && node.contains("addContact(publicKey)"))
        assertTrue(node.contains("PairSaveRetry.rowsToRetry"))
        // E-121 app rules: save every unsaved row at every start and after every pair event;
        // keep the automatic saving of active internet contacts; re-read after a block error.
        assertTrue(node.contains("name.startsWith(\"pair_\")"))
        assertTrue(node.contains("name == \"internet_pending_ready\""))
        assertTrue(node.contains("if (name.startsWith(\"pair_\") || name == \"internet_pending_ready\") needPairSave = true"))
        assertTrue(node.contains("saveConnected(model)"))
        assertTrue(node.contains("if (!ok) refresh()") || source("PersonActivity.kt").contains("if (!ok) refresh()"))
        val person = source("PersonActivity.kt")
        assertTrue(person.contains("blockedAfterChange(operation, ok)"))
        assertTrue(person.contains("if (!ok) refresh()"))
        // E-121 tri-state also_internet: new contacts send true/false; saved repair omits it.
        assertTrue(add.contains("scanAlsoInternet(text, savedKeys)"))
        assertTrue(add.contains("pairScanPayload(text, source, alsoInternet)"))
        assertTrue(add.contains("pairDecidePayload("))
        assertTrue(add.contains("alreadySaved"))
    }

    @Test fun pairCardNameIsSetByTheAppAfterEveryStartAndChangeNeverAndroid() {
        fun source(path: String) = File("src/main/java/org/estudely/pathweft/$path").readText()
        val node = source("NodeController.kt")
        val add = source("AddPersonActivity.kt")
        val dialogs = source("ContactDialogs.kt")
        // The pairing card name is sent to the node right after every start and after a change.
        assertTrue(node.contains("pair_set_own_name"))
        assertTrue(node.contains("ContactNames.own(app).orEmpty()"))
        assertTrue(node.contains("if (running) pairSetOwnNameNow()"))
        assertTrue(node.contains("pairSetOwnNameNow(); startInternet()"))
        assertTrue(dialogs.contains("NodeController.pairSetOwnName(name, done)"))
        // No card name yet: Add a person asks once before the first code.
        assertTrue(add.contains("ContactNames.own(this) == null && !namePromptHandled"))
        assertTrue(add.contains("dialogs.askOwnName("))
        assertTrue(Regex("dialogs\\.askOwnName\\(done = \\{[\\s\\S]{0,200}requestQrIfNeeded\\(force = true\\)")
            .containsMatchIn(add))
        // The pairing code never uses the general node default name.
        assertFalse(add.contains("\"Android\""))
        assertFalse(dialogs.contains("\"Android\""))
        assertFalse(source("PairContract.kt").contains("\"Android\""))
    }

    @Test fun d142SafetyMarksPagesNotificationAndChatLineRules() {
        fun source(path: String) = File("src/main/java/org/estudely/pathweft/$path").readText()
        val node = source("NodeController.kt")
        val invite = source("InviteOpenActivity.kt")
        val finish = source("FinishConnectingActivity.kt")
        val requests = source("InternetRequestsActivity.kt")
        val chat = source("GroupChatActivity.kt")
        val person = source("PersonActivity.kt")
        val model = source("PersonModel.kt")
        val marks = source("SafetyCodeMarks.kt")
        val notifications = source("ChatNotifications.kt")
        // Local marks: unchecked for link contacts, checked for in-person, removed on delete.
        assertTrue(marks.contains("Safety code not checked yet") || marks.contains("markChecked"))
        assertTrue(node.contains("SafetyCodeMarks.markUncheckedIfAbsent(app, contact)"))
        assertTrue(node.contains("SafetyCodeMarks.markChecked(app, contact)"))
        assertTrue(node.contains("SafetyCodeMarks.remove(app, id)"))
        assertTrue(requests.contains("SafetyCodeMarks.markUncheckedIfAbsent(applicationContext, contact)"))
        assertTrue(chat.contains("SafetyCodeMarks.dismissChat(this@GroupChatActivity, key.id)"))
        assertTrue(chat.contains("SafetyCodeMarks.chatLineVisible"))
        assertTrue(person.contains("SafetyCodeMarks.markChecked(this, person)"))
        assertTrue(model.contains("SafetyCodeMark"))
        assertTrue(person.contains("PersonAction.CHECK_SAFETY_CODE"))
        // Request sent follows approval / connection; clipboard line; notification.
        assertTrue(invite.contains("readSent()"))
        assertTrue(invite.contains("showApproved()"))
        assertTrue(invite.contains("showConnected()"))
        assertTrue(invite.contains("addFromClipboardLine"))
        assertTrue(invite.contains("R.string.invite_open_from_clipboard"))
        assertTrue(invite.contains("ChatNotifications.cancelPendingConnected(this)"))
        assertTrue(notifications.contains("fun connected(context: Context, contact: String, name: String?)"))
        assertTrue(node.contains("ChatNotifications.connected(app, contact, name)"))
        // Connected page: Message button, Done closes or shows the next ready card.
        assertTrue(finish.contains("R.id.pair_finish_message"))
        assertTrue(finish.contains("val next = pending.ready.any"))
        assertTrue(finish.contains("R.string.pair_finish_back"))
        // Approving page retries briefly while the contact save lands, then connects by itself.
        assertTrue(requests.contains("connectedTries"))
        assertTrue(requests.contains("ChatNotifications.cancelPendingConnected(this)"))
        // The connected notice waits for every page of that contact, including Finish connecting.
        assertTrue(node.contains("connectedNoticeWanted"))
        assertTrue(finish.contains("visibleContacts"))
        // Invite and approve pages show the code without demanding a comparison first.
        val strings = File("src/main/res/values/pair.xml").readText()
        assertFalse(strings.contains("check the safety code.</string>"))
        assertFalse(strings.contains("Only approve if"))
    }
}
