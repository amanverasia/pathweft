package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.time.Instant
import java.time.ZoneId
import java.util.Locale

class NearbyAskModelTest {
    private val texts = NearbyXmlTexts
    private val zone = ZoneId.of("UTC")
    private val clock = NearbyClock(zone, true)
    private fun ms(text: String) = Instant.parse(text).toEpochMilli()
    private val baseMs = ms("2026-12-28T18:00:00Z")
    private val sixHoursMs = 6L * 3600 * 1000

    private fun row(
        id: String = "ask-1",
        direction: NearbyAskDirection = NearbyAskDirection.OUT,
        author: String = "a".repeat(64),
        name: String = "Juniper",
        signs: String = "TT4C",
        state: NearbyAskState = NearbyAskState.ASKED,
        dayEnded: Boolean = false,
        wasYesSent: Boolean = false,
        contact: String? = null,
        publicKey: String? = null,
        cardName: String? = null,
        contactSaved: Boolean = false,
    ) = NearbyAskRow(
        id = id,
        direction = direction,
        author = author,
        name = name,
        signs = signs,
        askedAtMs = baseMs,
        expiresAtMs = baseMs + sixHoursMs,
        state = state,
        dayEnded = dayEnded,
        wasYesSent = wasYesSent,
        contact = contact,
        publicKey = publicKey,
        cardName = cardName,
        contactSaved = contactSaved,
    )

    // 1. Every state's exact text (docs/ask-to-chat-contract.md & docs/nearby-design.md part F).

    @Test fun everyAskStateHasExactContractText() {
        assertEquals("Asked. No answer yet", NearbyAskModel.stateText(row(state = NearbyAskState.ASKED), texts))
        assertEquals("You can write to \u2068Juniper\u2069",
            NearbyAskModel.stateText(row(state = NearbyAskState.AGREED), texts))
        assertEquals("No answer", NearbyAskModel.stateText(row(state = NearbyAskState.NO_ANSWER), texts))
        assertEquals("No answer. Ask again when they write something new.",
            NearbyAskModel.stateText(row(state = NearbyAskState.NO_ANSWER, dayEnded = true), texts))

        val incoming = row(direction = NearbyAskDirection.IN, name = "Kite", signs = "K7QD", state = NearbyAskState.WAITING)
        assertEquals("\u2068Kite\u2069 K7QD asks to chat", NearbyAskModel.stateText(incoming, texts))
        assertEquals("Waiting for \u2068Kite\u2069 to finish. This needs them nearby.",
            NearbyAskModel.stateText(incoming.copy(state = NearbyAskState.YES_SENT), texts))
        assertEquals("You can write to \u2068Kite\u2069",
            NearbyAskModel.stateText(incoming.copy(state = NearbyAskState.AGREED), texts))
        assertNull(NearbyAskModel.stateText(incoming.copy(state = NearbyAskState.NOT_NOW), texts))
        // Plain expired incoming row is hidden; yes_sent that expires shows "did not finish".
        assertNull(NearbyAskModel.stateText(incoming.copy(state = NearbyAskState.EXPIRED), texts))
        assertEquals("\u2068Kite\u2069 did not finish. Ask them to ask again.",
            NearbyAskModel.stateText(incoming.copy(state = NearbyAskState.EXPIRED, wasYesSent = true), texts))
        assertEquals("\u2068Kite\u2069 did not finish. Ask them to ask again.",
            NearbyAskModel.stateText(incoming.copy(state = NearbyAskState.EXPIRED), texts, wasYesSentIds = setOf(incoming.id)))
    }

    @Test fun askingRequestAndAgreedSheetsMatchContractWordForWord() {
        val asking = NearbyAskModel.askingSheet("Juniper", "TT4C", "Kite", texts)
        assertEquals("Ask Juniper TT4C to chat?", asking.titleDescription)
        assertEquals("They see your name here, \u2068Kite\u2069, and can say yes or not answer.", asking.body1)
        assertEquals(
            "If they say yes, you both get each other’s contact card, with your permanent ID and the name on your card. You then know each other’s real contact, also after today.",
            asking.body2,
        )
        assertEquals("Ask", asking.askButton)
        assertEquals("Cancel", asking.cancelButton)

        val incoming = row(direction = NearbyAskDirection.IN, name = "Kite", signs = "K7QD", state = NearbyAskState.WAITING)
        val reqNamed = NearbyAskModel.requestSheet(
            incoming, ownCardName = "Dev", quoteText = "Is the food stall still open?",
            quoteTimeMs = ms("2026-12-28T18:02:00Z"), contactNames = emptyList(), clock = clock, texts = texts,
        )
        assertEquals("Kite K7QD asks to chat", reqNamed.titleDescription)
        assertEquals("From Nearby. Pathweft doesn’t know who this is.", reqNamed.intro)
        assertEquals("Is the food stall still open?", reqNamed.quoteText)
        assertEquals("What they wrote at 18:02", reqNamed.quoteTimeLine)
        assertEquals("If you say yes, they get your contact card, with your permanent ID and the name \u2068Dev\u2069. You get theirs.", reqNamed.cardText)
        assertTrue(reqNamed.canAnswer)
        assertNull(reqNamed.statusText)

        val reqUnnamed = NearbyAskModel.requestSheet(
            incoming, ownCardName = "", quoteText = null, quoteTimeMs = null,
            contactNames = listOf("Kite"), clock = clock, texts = texts,
        )
        assertEquals("If you say yes, they get your contact card, with your permanent ID. You get theirs.", reqUnnamed.cardText)
        assertEquals("This may not be your contact \u2068Kite\u2069. Names here are not checked.", reqUnnamed.contactWarning)

        val agreedRow = row(
            state = NearbyAskState.AGREED, name = "Juniper", signs = "TT4C",
            contact = "c".repeat(64), publicKey = "p".repeat(128), cardName = "Juniper",
        )
        val agreed = NearbyAskModel.agreedSheet(agreedRow, null, emptyList(), emptyMap(), "Dev", texts)
        assertEquals("You can write to \u2068Juniper\u2069", agreed.title)
        assertEquals(
            "You met in Nearby. Check that it is really them: meet and compare these digits. Until then, treat them as a stranger.",
            agreed.body,
        )
        assertEquals("Juniper", agreed.initialName)
        assertNull(agreed.conflictWarning)
        assertEquals("Open chat", agreed.openChatButton)
        assertEquals("Later", agreed.laterButton)
    }

    @Test fun chatsLineAndContactPageMarkMatchContract() {
        val times = NetworkTimes(zone, Locale.ENGLISH, is24Hour = true)
        val snapshot = ChatInbox.Snapshot(emptyList(), emptyList(), 0, false)
        val one = ChatsModel.build(
            ChatsInput(true, snapshot, false, emptyMap(), null, emptyMap(), null, false, baseMs, times, nearbyAsksWaiting = 1),
            ChatsXmlTexts,
        )
        val need1 = one.items.filterIsInstance<ChatsItem.Need>().single { it.key == "nearby-asks" }
        assertEquals("1 person nearby asks to chat.", need1.text)
        assertEquals("Review", need1.button)
        assertEquals(ChatAction.REVIEW_NEARBY_ASKS, need1.action)

        val three = ChatsModel.build(
            ChatsInput(true, snapshot, false, emptyMap(), null, emptyMap(), null, false, baseMs, times, nearbyAsksWaiting = 3),
            ChatsXmlTexts,
        )
        val need3 = three.items.filterIsInstance<ChatsItem.Need>().single { it.key == "nearby-asks" }
        assertEquals("3 people nearby ask to chat.", need3.text)

        // Hidden while search is open, or when waiting == 0 and no notice.
        val hidden = ChatsModel.build(
            ChatsInput(true, snapshot, false, emptyMap(), null, emptyMap(), null, false, baseMs, times, nearbyAsksWaiting = 2, nearbyHidden = true),
            ChatsXmlTexts,
        )
        assertTrue(hidden.items.none { it.key == "nearby-asks" })

        // Contact page: "Safety code not compared yet. You met in Nearby."
        val personScreen = PersonModel.build(
            PersonInput(
                id = "1".repeat(64),
                known = PersonInput.Known("ab".repeat(64), "Juniper", blocked = false, metInNearby = true),
                running = true,
                code = PersonSafetyCode.Shown("40718 22953 61840 09376 55121 80467"),
                nowMs = baseMs,
                times = times,
            ),
            PersonXmlTexts,
            PageXmlTexts,
        )
        val nearbyNote = personScreen.items.filterIsInstance<PersonItem.Note>().single { it.key == "met-in-nearby" }
        assertEquals("Safety code not compared yet. You met in Nearby.", nearbyNote.text)
        assertEquals(PersonTone.ATTENTION, nearbyNote.tone)

        // Ordinary contact (not met in Nearby): no such note.
        val ordinary = PersonModel.build(
            PersonInput(
                id = "1".repeat(64),
                known = PersonInput.Known("ab".repeat(64), "Anna", blocked = false, metInNearby = false),
                running = true,
                nowMs = baseMs,
                times = times,
            ),
            PersonXmlTexts,
            PageXmlTexts,
        )
        assertTrue(ordinary.items.none { it.key == "met-in-nearby" })

        // Once the safety code is marked checked, the older Nearby note is hidden (one mark, not two).
        val checked = PersonModel.build(
            PersonInput(
                id = "1".repeat(64),
                known = PersonInput.Known("ab".repeat(64), "Juniper", blocked = false, metInNearby = true),
                running = true,
                code = PersonSafetyCode.Shown("40718 22953 61840 09376 55121 80467"),
                nowMs = baseMs,
                times = times,
                safetyCode = SafetyCodeMarks.State.CHECKED,
            ),
            PersonXmlTexts,
            PageXmlTexts,
        )
        assertTrue(checked.items.none { it.key == "met-in-nearby" })
        assertTrue(checked.items.filterIsInstance<PersonItem.SafetyCodeMark>().single().text == "Safety code checked")
    }

    // 2. Save order, restart recovery, double events, never over owner's name, busy/failing node.

    private class MemoryContactStore(
        val contacts: MutableList<String> = mutableListOf(),
        val names: MutableMap<String, String> = mutableMapOf(),
        var own: String? = "Dev",
        var addOk: Boolean = true,
        var ackOk: Boolean = true,
        var saveNameOk: Boolean = true,
        var markMetOk: Boolean = true,
        var deferAdd: Boolean = false,
        var deferAck: Boolean = false,
    ) : NearbyContactStore {
        val log = mutableListOf<String>()
        val metInNearby = mutableSetOf<Pair<String, String>>()
        val remembered = mutableMapOf<String, Triple<String, String, String?>>()
        private val pendingAdds = mutableListOf<() -> Unit>()
        private val pendingAcks = mutableListOf<() -> Unit>()

        override fun savedContactKeys(): List<String> = contacts.toList()

        override fun addContact(publicKey: String, done: (Boolean) -> Unit) {
            log += "addContact:$publicKey"
            val finish = {
                if (addOk && publicKey !in contacts) contacts += publicKey
                done(addOk)
            }
            if (deferAdd) pendingAdds += finish else finish()
        }

        override fun contactNames(): Map<String, String> = names.toMap()
        override fun ownName(): String? = own

        override fun saveContactName(publicKey: String, name: String): Boolean {
            log += "saveName:$publicKey:$name"
            if (!saveNameOk) return false
            names[publicKey] = name
            return true
        }

        override fun markMetInNearby(publicKey: String, contactId: String): Boolean {
            log += "markMet:$publicKey:$contactId"
            if (!markMetOk) return false
            metInNearby += publicKey to contactId
            return true
        }

        override fun rememberAsk(id: String, contact: String, publicKey: String, cardName: String?) {
            remembered[id] = Triple(contact, publicKey, cardName)
        }

        override fun askSaved(id: String, done: (Boolean) -> Unit) {
            log += "askSaved:$id"
            val finish = { done(ackOk) }
            if (deferAck) pendingAcks += finish else finish()
        }

        fun flushAdds() { val copy = pendingAdds.toList(); pendingAdds.clear(); copy.forEach { it() } }
        fun flushAcks() { val copy = pendingAcks.toList(); pendingAcks.clear(); copy.forEach { it() } }
    }

    @Test fun saveOrderIsAddContactThenNameAndMarkThenAskSaved() {
        val store = MemoryContactStore()
        val saver = NearbyAskSaver(store)
        val agreed = row(
            id = "ask-42", state = NearbyAskState.AGREED, name = "Juniper",
            contact = "cid-1", publicKey = "pk-1", cardName = "JuniperCard", contactSaved = false,
        )
        var status: NearbyAskSaveStatus? = null
        saver.saveIfNeeded(agreed) { status = it }
        assertEquals(NearbyAskSaveStatus.SAVED, status)
        assertEquals(
            listOf("addContact:pk-1", "saveName:pk-1:Juniper", "markMet:pk-1:cid-1", "askSaved:ask-42"),
            store.log,
        )
        assertEquals("Juniper", store.names["pk-1"])
        assertTrue(("pk-1" to "cid-1") in store.metInNearby)
    }

    @Test fun savingAgreedAskRemembersCardFieldsForScreensOpenedAfterNodeClearsThem() {
        val store = MemoryContactStore()
        val saver = NearbyAskSaver(store)
        val agreed = row(id = "ask-42", state = NearbyAskState.AGREED, name = "Juniper",
            contact = "cid-1", publicKey = "pk-1", cardName = "JuniperCard", contactSaved = false)
        saver.saveIfNeeded(agreed) {}
        assertEquals(Triple("cid-1", "pk-1", "JuniperCard"), store.remembered["ask-42"])
    }

    @Test fun savedAgreedRowKeepsItsContactSoAgreedSheetDoesNotConflictWithItself() {
        // The node clears contact/public_key/card_name once nearby_ask_saved confirms the contact.
        val stripped = row(id = "ask-saved", state = NearbyAskState.AGREED, name = "Juniper", signs = "TT4C",
            contact = null, publicKey = null, cardName = null, contactSaved = true)
        val card = NearbyPrefs.SavedAskCard("c".repeat(64), "p".repeat(128), "Juniper")
        val restored = NearbyAskModel.withRememberedCard(stripped, card.contact, card.publicKey, card.cardName)
        assertEquals("c".repeat(64), restored.contact)
        assertEquals("p".repeat(128), restored.publicKey)
        assertEquals("Juniper", restored.cardName)

        val keys = listOf("p".repeat(128))
        val names = mapOf("p".repeat(128) to "Juniper")
        val sheet = NearbyAskModel.agreedSheet(restored, null, keys, names, "Dev", texts)
        assertEquals("Juniper", sheet.initialName)
        assertNull(sheet.conflictWarning)
        val (label, conflict) = NearbyAskModel.checkTypedContactName(
            "Juniper", restored.publicKey.orEmpty(), "Juniper", keys, names, "Dev", texts)
        assertEquals("Juniper", label)
        assertNull(conflict)

        // Rows not agreed, or with no remembered card, stay as they are.
        assertEquals(stripped.copy(), NearbyAskModel.withRememberedCard(stripped, null, null, null))
        assertEquals(stripped.copy(state = NearbyAskState.ASKED),
            NearbyAskModel.withRememberedCard(stripped.copy(state = NearbyAskState.ASKED), card.contact, card.publicKey, card.cardName))
    }

    @Test fun failingAddContactNeverCallsAskSavedAndRetriesCleanly() {
        val store = MemoryContactStore(addOk = false)
        val saver = NearbyAskSaver(store)
        val agreed = row(id = "ask-busy", state = NearbyAskState.AGREED, contact = "cid-1", publicKey = "pk-1")
        var status: NearbyAskSaveStatus? = null
        saver.saveIfNeeded(agreed) { status = it }
        assertEquals(NearbyAskSaveStatus.FAILED_ADD_CONTACT, status)
        assertEquals(listOf("addContact:pk-1"), store.log)
        assertTrue(store.contacts.isEmpty())
        assertTrue(store.names.isEmpty())
        assertFalse(saver.isCompleted("ask-busy"))

        // Node stops being busy: next poll saves in order.
        store.addOk = true
        saver.saveIfNeeded(agreed) { status = it }
        assertEquals(NearbyAskSaveStatus.SAVED, status)
        assertEquals(
            listOf("addContact:pk-1", "addContact:pk-1", "saveName:pk-1:Juniper", "markMet:pk-1:cid-1", "askSaved:ask-busy"),
            store.log,
        )
    }

    @Test fun restartRetriesUnsavedRowsWithoutDuplicatingContactOrOverwritingOwnerName() {
        // First run: addContact succeeds, name & mark saved, then crash / busy before askSaved succeeds.
        val store = MemoryContactStore(ackOk = false)
        val firstRun = NearbyAskSaver(store)
        val agreed1 = row(id = "ask-1", state = NearbyAskState.AGREED, name = "Juniper", contact = "cid-1", publicKey = "pk-1", contactSaved = false)
        val agreed2 = row(id = "ask-2", state = NearbyAskState.AGREED, name = "Moss", contact = "cid-2", publicKey = "pk-2", contactSaved = false)
        val alreadySaved = row(id = "ask-done", state = NearbyAskState.AGREED, name = "Reed", contact = "cid-3", publicKey = "pk-3", contactSaved = true)

        var firstStatus: NearbyAskSaveStatus? = null
        firstRun.saveIfNeeded(agreed1) { firstStatus = it }
        assertEquals(NearbyAskSaveStatus.FAILED_ACK_SAVED, firstStatus)
        assertEquals(listOf("pk-1"), store.contacts)
        assertEquals("Juniper", store.names["pk-1"])

        // Owner renames pk-1 to "My Friend" before restart.
        store.names["pk-1"] = "My Friend"
        store.log.clear()
        store.ackOk = true

        // After restart (brand-new NearbyAskSaver), node returns both contact_saved: false rows and one true row.
        val afterRestart = NearbyAskSaver(store)
        val results = mutableMapOf<String, NearbyAskSaveStatus>()
        afterRestart.saveAllUnsaved(listOf(agreed1, agreed2, alreadySaved)) { id, st -> results[id] = st }

        assertEquals(mapOf("ask-1" to NearbyAskSaveStatus.SAVED, "ask-2" to NearbyAskSaveStatus.SAVED), results)
        // ask-1 did NOT call addContact twice and did NOT overwrite "My Friend"!
        assertEquals("My Friend", store.names["pk-1"])
        assertEquals("Moss", store.names["pk-2"])
        assertEquals(listOf("pk-1", "pk-2"), store.contacts)
        assertEquals(
            listOf("markMet:pk-1:cid-1", "askSaved:ask-1", "addContact:pk-2", "saveName:pk-2:Moss",
                "markMet:pk-2:cid-2", "askSaved:ask-2"),
            store.log,
        )
    }

    @Test fun failedNameSaveOrMetMarkNeverAcknowledgesAndRetriesDurably() {
        val store = MemoryContactStore(saveNameOk = false)
        val saver = NearbyAskSaver(store)
        val agreed = row(id = "ask-namefail", state = NearbyAskState.AGREED, name = "Juniper",
            contact = "cid-1", publicKey = "pk-1", contactSaved = false)
        var status: NearbyAskSaveStatus? = null
        saver.saveIfNeeded(agreed) { status = it }
        assertEquals(NearbyAskSaveStatus.FAILED_SAVE_CONTACT, status)
        assertFalse(store.log.any { it.startsWith("askSaved:") })
        assertFalse(saver.isCompleted("ask-namefail"))
        assertEquals(listOf("pk-1"), store.contacts)
        assertNull(store.names["pk-1"])

        // Disk works again: the row is still unsaved in the node, retry saves name/mark and acks.
        store.saveNameOk = true
        store.markMetOk = false
        store.log.clear()
        saver.saveIfNeeded(agreed) { status = it }
        assertEquals(NearbyAskSaveStatus.FAILED_SAVE_CONTACT, status)
        assertFalse(store.log.any { it.startsWith("askSaved:") })
        assertEquals("Juniper", store.names["pk-1"])

        store.markMetOk = true
        store.log.clear()
        saver.saveIfNeeded(agreed) { status = it }
        assertEquals(NearbyAskSaveStatus.SAVED, status)
        assertTrue(("pk-1" to "cid-1") in store.metInNearby)
        assertEquals(listOf("markMet:pk-1:cid-1", "askSaved:ask-namefail"), store.log)
    }

    @Test fun doubleEventsAndConcurrentPollNeverSaveTwice() {
        val store = MemoryContactStore(deferAdd = true)
        val saver = NearbyAskSaver(store)
        val agreed = row(id = "ask-dup", state = NearbyAskState.AGREED, contact = "cid-1", publicKey = "pk-1")
        val statuses = mutableListOf<NearbyAskSaveStatus>()
        // Event 1 starts addContact (still in flight).
        saver.saveIfNeeded(agreed) { statuses += it }
        // Event 2 arrives + poll sees the same row while Event 1 is still in flight.
        saver.saveIfNeeded(agreed) { statuses += it }
        saver.saveAllUnsaved(listOf(agreed)) { _, st -> statuses += st }
        assertEquals(listOf(NearbyAskSaveStatus.ALREADY_IN_PROGRESS_OR_DONE, NearbyAskSaveStatus.ALREADY_IN_PROGRESS_OR_DONE), statuses)
        assertEquals(listOf("addContact:pk-1"), store.log)

        // Now Event 1 completes.
        store.flushAdds()
        assertEquals(NearbyAskSaveStatus.SAVED, statuses.last())
        // A late duplicate event after completion is ignored too.
        saver.saveIfNeeded(agreed) { statuses += it }
        assertEquals(NearbyAskSaveStatus.ALREADY_IN_PROGRESS_OR_DONE, statuses.last())
        assertEquals(1, store.log.count { it.startsWith("addContact:") })
        assertEquals(1, store.log.count { it.startsWith("askSaved:") })
    }

    @Test fun lookalikeAndOwnNameAreNotAutoSavedAndWarnInAgreedSheet() {
        val store = MemoryContactStore(
            contacts = mutableListOf("pk-existing"),
            names = mutableMapOf("pk-existing" to "Alice"),
            own = "Dev",
        )
        val saver = NearbyAskSaver(store)
        // Stranger named "A1ice" (look-alike for existing contact "Alice").
        val lookalike = row(id = "ask-la", state = NearbyAskState.AGREED, name = "A1ice", contact = "cid-la", publicKey = "pk-la")
        saver.saveIfNeeded(lookalike) {}
        assertTrue("pk-la" in store.contacts)
        assertNull("look-alike name must not be auto-saved", store.names["pk-la"])

        val agreedUi = NearbyAskModel.agreedSheet(lookalike, null, store.contacts, store.names, store.own, texts)
        assertEquals("", agreedUi.initialName)
        assertEquals("This name looks like your contact \u2068Alice\u2069. Choose another name.", agreedUi.conflictWarning)

        // Typed edit check blocks look-alike and own-name clash, allows distinct name.
        val (_, conflict) = NearbyAskModel.checkTypedContactName("AL_ICE", "pk-la", null, store.contacts, store.names, "Dev", texts)
        assertNotNull(conflict)
        val (_, ownClash) = NearbyAskModel.checkTypedContactName("D3v".replace('3', 'e'), "pk-la", null, store.contacts, store.names, "Dev", texts)
        assertEquals("This looks like your own name. Choose another name.", ownClash)
        val (okLabel, noErr) = NearbyAskModel.checkTypedContactName("Juniper", "pk-la", null, store.contacts, store.names, "Dev", texts)
        assertEquals("Juniper", okLabel)
        assertNull(noErr)

        // Fake-signs name is also rejected for auto-suggestion.
        val fakeSigns = row(id = "ask-fs", state = NearbyAskState.AGREED, name = "Kite K7QD", contact = "cid-fs", publicKey = "pk-fs")
        assertEquals(SuggestedContactName.None, NearbyAskModel.suggestContactName(fakeSigns, emptyList(), emptyMap(), "Dev"))
    }

    // 3. Revision check, lost events, older node, busy node, error codes.

    @Test fun revisionSyncAndEventParsing() {
        // Initial open (loaded < 0) always refreshes.
        assertTrue(NearbyAskModel.shouldRefresh(-1, -1, 0, 1000, 15_000))
        // Same revision within poll window skips.
        assertFalse(NearbyAskModel.shouldRefresh(5, 5, 1000, 2000, 15_000))
        // Event bumped revision -> refreshes right away.
        assertTrue(NearbyAskModel.shouldRefresh(5, 6, 1000, 2000, 15_000))
        // Force (onResume) always refreshes even if revision unchanged.
        assertTrue(NearbyAskModel.shouldRefresh(5, 5, 1000, 2000, 15_000, force = true))
        // Lost event: poll interval elapsed -> refreshes even if eventRevision stayed old.
        assertTrue(NearbyAskModel.shouldRefresh(5, 5, 1000, 16_000, 15_000))

        val changed = NearbyAskModel.parseEvent(JSONObject().put("event", "nearby_asks_changed")
            .put("details", JSONObject().put("revision", 9)))
        assertEquals(NearbyAskEvent.Changed(9), changed)

        val received = NearbyAskModel.parseEvent(JSONObject().put("event", "nearby_ask_received")
            .put("details", JSONObject().put("id", "r1").put("name", "Ki\u202Ete").put("signs", "k7qd")))
        assertEquals(NearbyAskEvent.Received("r1", "Kite", "K7QD"), received)

        val agreed = NearbyAskModel.parseEvent(JSONObject().put("event", "nearby_ask_agreed")
            .put("details", JSONObject().put("id", "a1").put("contact", "c1").put("public_key", "pk1")
                .put("card_name", "Juniper").put("name", "Juni").put("signs", "TT4C")))
        assertEquals(NearbyAskEvent.Agreed("a1", "c1", "pk1", "Juniper", "Juni", "TT4C"), agreed)
        assertNull(NearbyAskModel.parseEvent(JSONObject().put("event", "text_received")))
    }

    @Test fun olderNodeShowsNoAskToChatAtAll() {
        // An older node's nearby_status lacks `asks_allowed` and `asks_waiting`.
        val oldStatus = NearbyStatus.parse(JSONObject().put("on", true).put("name", "Kite").put("signs", "K7QD"))!!
        assertFalse(oldStatus.asksSupported)
        assertFalse(oldStatus.asksAllowed)
        assertEquals(0, oldStatus.asksWaiting)
        assertEquals(PersonAskView.Hidden,
            NearbyAskModel.personAskView(oldStatus.asksSupported, oldStatus.asksAllowed, "auth", emptyList(), texts))

        val newStatus = NearbyStatus.parse(JSONObject().put("on", true).put("name", "Kite").put("signs", "K7QD")
            .put("asks_allowed", true).put("asks_waiting", 2))!!
        assertTrue(newStatus.asksSupported)
        assertTrue(newStatus.asksAllowed)
        assertEquals(2, newStatus.asksWaiting)
        assertEquals(PersonAskView.CanAsk,
            NearbyAskModel.personAskView(newStatus.asksSupported, newStatus.asksAllowed, "auth", emptyList(), texts))

        // Older FakeNearbyNode refuses every ask command definitively.
        val oldFake = FakeNearbyNode(asksSupported = false)
        var failed: NearbyAnswer.Failed? = null
        oldFake.asks { failed = it as NearbyAnswer.Failed }
        assertTrue(failed!!.definitive)
        oldFake.ask("a") { assertTrue((it as NearbyAnswer.Failed).definitive) }
        oldFake.setAsksAllowed(false) { assertTrue((it as NearbyAnswer.Failed).definitive) }
    }

    @Test fun errorPrefixesAndTextsMatchContract() {
        assertEquals(NearbyError.ASK_UNKNOWN, NearbyError.of("nearby_ask_unknown: not seen"))
        assertEquals(NearbyError.ASK_OWN, NearbyError.of("nearby_ask_own"))
        assertEquals(NearbyError.ASK_BLOCKED, NearbyError.of("nearby_ask_blocked"))
        assertEquals(NearbyError.ASK_AGAIN, NearbyError.of("nearby_ask_again: already open"))
        assertEquals(NearbyError.ASK_TOO_MANY, NearbyError.of("nearby_ask_too_many"))
        assertEquals(NearbyError.ASK_FULL, NearbyError.of("nearby_ask_full"))
        assertEquals(NearbyError.ASK_NOT_FOUND, NearbyError.of("nearby_ask_not_found"))
        assertEquals(NearbyError.ASK_WRONG_STATE, NearbyError.of("nearby_ask_wrong_state"))
        assertEquals(NearbyError.BLOCK_FULL, NearbyError.of("BlockListFull"))
        assertEquals("Already asked. No answer yet", NearbyAskModel.askErrorText(NearbyError.ASK_AGAIN, texts))
        assertEquals("You asked many people. Try again in an hour.", NearbyAskModel.askErrorText(NearbyError.ASK_TOO_MANY, texts))
        assertEquals("Block list is full on this phone.", NearbyAskModel.askErrorText(NearbyError.BLOCK_FULL, texts))
    }

    @Test fun newNodeErrorsHaveTheirOwnWords() {
        assertEquals(NearbyError.ASK_OFF, NearbyError.of("nearby_ask_off"))
        assertEquals(NearbyError.ASK_CONTACTS_FULL, NearbyError.of("nearby_ask_contacts_full"))
        assertEquals(NearbyError.BAD_NAME, NearbyError.of("nearby_bad_name"))
        assertEquals(NearbyError.NOT_SAVED, NearbyError.of("nearby_not_saved"))
        assertEquals(NearbyError.BLOCK_FULL, NearbyError.of("Block list is full on this phone."))
        fun said(error: NearbyError) = NearbyAskModel.askErrorText(error, texts)
        assertEquals("Turn on \u201CLet people ask to chat\u201D first.", said(NearbyError.ASK_OFF))
        assertEquals("Your contact list is full. Delete a contact first.", said(NearbyError.ASK_CONTACTS_FULL))
        assertEquals("Today\u2019s name can pass for someone\u2019s signs. Choose another.", said(NearbyError.BAD_NAME))
        assertEquals("This could not be saved yet. It is sent once it is saved.", said(NearbyError.NOT_SAVED))
        assertEquals("Too many open requests. Try again later.", said(NearbyError.ASK_FULL))
    }

    @Test fun aFullContactListIsSaidAndNothingIsSaved() {
        for (direction in listOf("in", "out")) {
            val parsed = NearbyAskRow.parse(JSONObject()
                .put("id", "n1").put("direction", direction).put("author", "a1").put("name", "Juniper")
                .put("signs", "TT4C").put("asked_at_ms", baseMs).put("expires_at_ms", baseMs + sixHoursMs)
                .put("state", "no_room"))!!
            assertEquals(NearbyAskState.NO_ROOM, parsed.state)
            val line = "Your contact list is full. Delete a contact to add \u2068Juniper\u2069."
            assertEquals(line, NearbyAskModel.stateText(parsed, texts))
            assertEquals(listOf(parsed), NearbyAskModel.reviewRows(listOf(parsed)))
            assertEquals(parsed, NearbyAskModel.rowForAuthor(listOf(parsed), "a1"))
            var status: NearbyAskSaveStatus? = null
            NearbyAskSaver(MemoryContactStore()).saveIfNeeded(parsed) { status = it }
            assertEquals(NearbyAskSaveStatus.NOT_NEEDED, status)
        }
    }

    @Test fun anOpenSheetFollowsItsRowByIdAndElseByAuthor() {
        fun row(id: String, author: String, at: Long) = NearbyAskRow(id, NearbyAskDirection.IN, author, "Kite",
            "K7QD", at, at + sixHoursMs, NearbyAskState.WAITING)
        val mine = row("old", "a1", baseMs)
        val other = row("x", "a2", baseMs + 5)
        assertEquals(mine, NearbyAskModel.rowForSheet(listOf(other, mine), "old", "a1"))
        val newer = row("new", "a1", baseMs + 9)
        assertEquals(newer, NearbyAskModel.rowForSheet(listOf(other, newer), "old", "a1"))
        assertNull(NearbyAskModel.rowForSheet(listOf(other), "old", "a1"))
    }

    // 4. Silent notification throttle (10 min, no name, suppressed when answered/ended/off/open).

    @Test fun silentAskNoticeThrottleAndRemovalRules() {
        val t0 = 1_000_000L
        val tenMin = 10L * 60 * 1000
        assertTrue(NearbyAskModel.mayNotifyAsk(true, true, 1, false, 0, t0))
        assertFalse(NearbyAskModel.mayNotifyAsk(true, true, 1, false, t0, t0 + tenMin - 1))
        assertTrue(NearbyAskModel.mayNotifyAsk(true, true, 1, false, t0, t0 + tenMin))
        assertFalse(NearbyAskModel.mayNotifyAsk(true, true, 0, false, 0, t0)) // none waiting
        assertFalse(NearbyAskModel.mayNotifyAsk(true, true, 1, true, 0, t0))  // review sheet already open
        assertFalse(NearbyAskModel.mayNotifyAsk(true, false, 1, false, 0, t0)) // asks_allowed off
        assertFalse(NearbyAskModel.mayNotifyAsk(false, true, 1, false, 0, t0)) // nearby off
        assertTrue(NearbyAskModel.mayNotifyAsk(true, true, 1, false, t0, t0 - 1)) // clock jumped back
        val title = texts.text(NearbyMsg.ASK_NOTIFICATION_TITLE)
        assertEquals("Someone nearby asks to chat", title)
        assertFalse(title.contains("Kite") || title.contains("Juniper"))
    }

    // 5. Hostile names and report text.

    @Test fun hostileNamesAreCleanedAndIsolatedAndFakeSignsReplaced() {
        val raw = JSONObject()
            .put("id", "h1").put("direction", "in").put("author", "bad-auth")
            .put("name", "Ki\u202Ete\u200B" + "A".repeat(40))
            .put("signs", "k7\u202Eqd99")
            .put("asked_at_ms", baseMs).put("expires_at_ms", baseMs + sixHoursMs)
            .put("state", "waiting")
        val parsed = NearbyAskRow.parse(raw)!!
        assertFalse(parsed.name.any { it.code == 0x202E || it.code == 0x200B })
        assertTrue(parsed.name.length <= NearbySafe.MAX_NAME_CHARS + 1)
        assertEquals("K7QD", parsed.signs)

        // Ending in fake signs falls back to Someone.
        val fakeRow = row(direction = NearbyAskDirection.IN, name = "Kite K7QD", signs = "M3XA", state = NearbyAskState.WAITING)
        assertEquals("Someone", fakeRow.displayName("Someone"))
        val req = NearbyAskModel.requestSheet(fakeRow, "Dev", null, null, emptyList(), clock, texts)
        assertEquals("Someone M3XA asks to chat", req.titleDescription)

        // Report text contains only name, signs, asked_at_ms and optional note.
        val report = NearbyAskReport.parse(
            JSONObject().put("name", "Kite").put("signs", "M3XA").put("asked_at_ms", ms("2026-12-28T18:11:00Z")),
            id = "r1",
        )!!
        assertEquals(
            "Name: Kite M3XA\n\nTime: 18:11\n\nRequest to chat in Nearby\n\nWhat is wrong:\nSpam",
            report.toMailText("Spam", "18:11"),
        )
        assertFalse(report.toMailText("", "").contains("Time:"))
    }

    // 6. FakeNearbyNode stand-in covers full Ask to chat contract.

    @Test fun fakeNodeHandlesAskAnswerCrossedBlockAndSwitchOff() {
        val fake = FakeNearbyNode(
            messages = mutableListOf(
                NearbyMessage("m1", 1, "auth-j", "Juniper", "TT4C", "Bus at 22:40", baseMs, 0, false, null, null),
                NearbyMessage("m2", 2, "auth-k", "Kite", "K7QD", "Food stall open?", baseMs, 0, false, null, null),
            ),
        )
        // Outgoing ask
        var created: NearbyAskCreated? = null
        fake.ask("auth-j") { created = (it as NearbyAnswer.Ok).value }
        assertEquals("asked", created!!.state)
        // Asking again -> nearby_ask_again
        fake.ask("auth-j") { assertEquals(NearbyError.ASK_AGAIN, (it as NearbyAnswer.Failed).error) }

        // Incoming waiting ask from auth-k: tapping ask acts as yes -> agreed!
        fake.asksList.add(0, row(id = "in-k", direction = NearbyAskDirection.IN, author = "auth-k", name = "Kite", signs = "K7QD", state = NearbyAskState.WAITING))
        var crossed: NearbyAskCreated? = null
        fake.ask("auth-k") { crossed = (it as NearbyAnswer.Ok).value }
        assertEquals("agreed", crossed!!.state)

        // Incoming waiting ask answered yes -> yes_sent; switch off keeps yes_sent, ends out asked & other waiting!
        fake.asksList.add(0, row(id = "in-1", direction = NearbyAskDirection.IN, author = "auth-1", name = "Moss", signs = "92HF", state = NearbyAskState.WAITING))
        fake.asksList.add(0, row(id = "in-2", direction = NearbyAskDirection.IN, author = "auth-2", name = "Reed", signs = "44AB", state = NearbyAskState.WAITING))
        fake.askAnswer("in-1", "yes") { assertEquals("yes_sent", (it as NearbyAnswer.Ok).value) }

        fake.setAsksAllowed(false) { assertEquals(false, (it as NearbyAnswer.Ok).value) }
        assertEquals(NearbyAskState.NO_ANSWER, fake.asksList.first { it.author == "auth-j" }.state)
        assertEquals(NearbyAskState.NOT_NOW, fake.asksList.first { it.id == "in-2" }.state)
        assertEquals(NearbyAskState.YES_SENT, fake.asksList.first { it.id == "in-1" }.state)

        // Block removes incoming rows for that author.
        fake.block("auth-1") { assertTrue(it is NearbyAnswer.Ok) }
        assertTrue(fake.asksList.none { it.author == "auth-1" })

        // With asks switched off, nearby_ask answers nearby_ask_wrong_state.
        fake.ask("auth-j") { assertEquals(NearbyError.ASK_OFF, (it as NearbyAnswer.Failed).error) }
    }

    @Test fun crossedAsksLargerDayKeyShowsWaitingToFinishOnPersonAndReview() {
        val fake = FakeNearbyNode(
            messages = mutableListOf(
                NearbyMessage("m1", 1, "auth-j", "Juniper", "TT4C", "Bus at 22:40", baseMs, 0, false, null, null),
            ),
            crossedAsLargerKey = true,
        )
        fake.asksList.add(0, row(id = "in-j", direction = NearbyAskDirection.IN, author = "auth-j",
            name = "Juniper", signs = "TT4C", state = NearbyAskState.WAITING))
        var res: NearbyAskCreated? = null
        fake.ask("auth-j") { res = (it as NearbyAnswer.Ok).value }
        assertEquals("yes_sent", res!!.state)
        val row = fake.asksList.single()
        assertEquals(NearbyAskDirection.IN, row.direction)
        assertEquals(NearbyAskState.YES_SENT, row.state)
        val view = NearbyAskModel.personAskView(true, true, "auth-j", fake.asksList, texts) as PersonAskView.Status
        assertEquals("Waiting for \u2068Juniper\u2069 to finish. This needs them nearby.", view.text)
        assertEquals(listOf(row), NearbyAskModel.reviewRows(fake.asksList))
    }
}
