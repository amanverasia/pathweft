package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.w3c.dom.Element
import java.io.File
import java.time.ZoneId
import java.util.Locale
import javax.xml.parsers.DocumentBuilderFactory

class OneSidedMarksTest {
    private class FakeStore : KeyValueStore {
        val values = HashMap<String, String>()
        var fail = false
        override fun getString(key: String, default: String?): String? = values[key] ?: default
        override fun putString(key: String, value: String): Boolean {
            if (fail) return false
            values[key] = value
            return true
        }
        override fun putStrings(entries: Map<String, String>): Boolean {
            if (fail) return false
            values.putAll(entries)
            return true
        }
    }

    private val key = "a".repeat(128)
    private val otherKey = "b".repeat(128)
    private val contact = "c".repeat(64)
    private val otherContact = "d".repeat(64)
    private val unrelatedContact = "e".repeat(64)

    private fun event(name: String, details: JSONObject) = JSONObject().put("event", name).put("details", details)

    private fun marks(vararg pairs: Pair<String, String>) = linkedMapOf(*pairs)

    @Test fun setPersistsAcrossRestartAndIsRedactedInToString() {
        val backing = FakeStore()
        val store = LegacyOneSidedStore(backing)
        assertTrue(store.add(key, contact))
        assertEquals(mapOf(key to contact), store.load())
        // Restart: a new store over the same preferences sees the mark.
        val restarted = LegacyOneSidedStore(backing)
        assertEquals(mapOf(key to contact), restarted.load())
        assertTrue(OneSidedMarks.isOneSided(key, contact, restarted.load(), emptyList()))
        assertTrue(OneSidedMarks.isOneSided(null, contact, restarted.load(), emptyList()))
        assertFalse(OneSidedMarks.isOneSided(otherKey, otherContact, restarted.load(), emptyList()))
        assertFalse(store.toString().contains(key))
    }

    @Test fun existingContactsAreNotMarkedAndTrafficBeforeTheMarkWins() {
        val fresh = emptyMap<String, String>()
        assertEquals(fresh, OneSidedMarks.withMark(fresh, key, contact, alreadyContact = true, events = JSONArray()))
        // An existing contact after update: marks are not backfilled; load stays empty.
        val store = LegacyOneSidedStore(FakeStore())
        assertTrue(store.load().isEmpty())
        // Traffic already seen from this key before adding the old card: never gets the mark.
        val seen = JSONArray().put(event("text_received", JSONObject().put("source", contact)))
        assertEquals(fresh, OneSidedMarks.withMark(fresh, key, contact, alreadyContact = false, events = seen))
        // A fresh old-card add gets the mark.
        assertEquals(mapOf(key to contact), OneSidedMarks.withMark(fresh, key, contact, alreadyContact = false, events = JSONArray()))
    }

    @Test fun authenticatedEventsClearTheMarkOnlyForExactlyThatKey() {
        val current = marks(key to contact, otherKey to otherContact)
        // Text from someone else leaves both marks.
        assertEquals(current, OneSidedMarks.clearedBy(current,
            JSONArray().put(event("text_received", JSONObject().put("source", unrelatedContact)))))
        // Received text from this contact clears it.
        assertTrue(OneSidedMarks.clearedBy(current,
            JSONArray().put(event("text_received", JSONObject().put("source", contact)))).isEmpty().not())
        assertEquals(mapOf(otherKey to otherContact), OneSidedMarks.clearedBy(current,
            JSONArray().put(event("text_received", JSONObject().put("source", contact)))))
        // Receipt from them clears it.
        assertEquals(mapOf(otherKey to otherContact), OneSidedMarks.clearedBy(current,
            JSONArray().put(event("delivery_confirmed", JSONObject().put("recipient", contact)))))
        // A secure link up as responder clears it; an initiator session does not.
        assertEquals(current, OneSidedMarks.clearedBy(current,
            JSONArray().put(event("session_started", JSONObject().put("contact", contact).put("role", "initiator")))))
        assertEquals(mapOf(otherKey to otherContact), OneSidedMarks.clearedBy(current,
            JSONArray().put(event("session_started", JSONObject().put("contact", contact).put("role", "responder")))))
        // A confirmed restart clears it too.
        assertEquals(mapOf(otherKey to otherContact), OneSidedMarks.clearedBy(current,
            JSONArray().put(event("session_restarted", JSONObject().put("contact", contact)))))
        // A secure receipt request and plain-after-secure text prove traffic; non-secure does not.
        assertEquals(current, OneSidedMarks.clearedBy(current,
            JSONArray().put(event("receipt_requested", JSONObject().put("requester", contact).put("secure", false)))))
        assertEquals(mapOf(otherKey to otherContact), OneSidedMarks.clearedBy(current,
            JSONArray().put(event("receipt_requested", JSONObject().put("requester", contact).put("secure", true)))))
        assertEquals(mapOf(otherKey to otherContact), OneSidedMarks.clearedBy(current,
            JSONArray().put(event("plain_after_secure", JSONObject().put("contact", contact)))))
        // Pair completion clears by public key.
        assertEquals(mapOf(otherKey to otherContact), OneSidedMarks.clearedBy(current,
            JSONArray().put(event("pair_completed", JSONObject().put("public_key", key).put("contact", "")))))
        // Discovery, link-up and app-channel text without a contact never guess traffic.
        for (name in listOf("adapter_link_up", "lan_link", "route_found", "app_text_received", "session_restart_pending",
                "hello_ignored", "secure_ignored", "contact_added", "group_message_received")) {
            val details = JSONObject().put("message_id", "m").put("contact", contact).put("source", contact)
            if (name == "app_text_received") details.remove("source"); details.remove("contact")
            assertEquals("$name must not clear", current, OneSidedMarks.clearedBy(current, JSONArray().put(event(name, details))))
        }
    }

    @Test fun clearingPersistsAcrossRestart() {
        val backing = FakeStore()
        val store = LegacyOneSidedStore(backing)
        assertTrue(store.add(key, contact))
        val cleared = OneSidedMarks.clearedBy(store.load(),
            JSONArray().put(event("delivery_confirmed", JSONObject().put("recipient", contact))))
        assertTrue(store.write(cleared))
        assertTrue(LegacyOneSidedStore(backing).load().isEmpty())
        // A failed write keeps the in-memory mark; a later write succeeds.
        assertTrue(store.add(key, contact))
        backing.fail = true
        assertFalse(store.write(emptyMap()))
        assertEquals(mapOf(key to contact), LegacyOneSidedStore(backing).load())
        backing.fail = false
        assertTrue(store.write(emptyMap()))
        assertTrue(LegacyOneSidedStore(backing).load().isEmpty())
    }

    @Test fun deletionRemovesOnlyThatContactAndPersists() {
        val backing = FakeStore()
        val store = LegacyOneSidedStore(backing)
        assertTrue(store.write(marks(key to contact, otherKey to otherContact)))
        assertTrue(store.remove(publicKey = key, contact = contact))
        assertEquals(mapOf(otherKey to otherContact), LegacyOneSidedStore(backing).load())
        assertTrue(store.remove(contact = otherContact))
        assertTrue(LegacyOneSidedStore(backing).load().isEmpty())
        // Removing an unknown key changes nothing and still succeeds.
        assertTrue(store.remove(publicKey = key, contact = contact))
    }

    @Test fun joinsOldCardMarksAndNativeOneSidedRowsIntoOneBadge() {
        val native = listOf(OneSidedContact(contact = otherContact, publicKey = otherKey, name = "Maya", since = 10))
        assertTrue(OneSidedMarks.isOneSided(key, contact, marks(key to contact), native))
        assertTrue(OneSidedMarks.isOneSided(otherKey, otherContact, emptyMap(), native))
        assertTrue(OneSidedMarks.isOneSided(null, otherContact, emptyMap(), native))
        assertFalse(OneSidedMarks.isOneSided("e".repeat(128), "f".repeat(64), marks(key to contact), native))
        val merged = OneSidedMarks.merge(marks(key to contact, otherKey to otherContact), native, mapOf(key to "Ravi"))
        assertEquals(2, merged.size)
        assertTrue(merged.any { it.publicKey == key && it.name == "Ravi" })
        assertTrue(merged.any { it.publicKey == otherKey && it.name == "Maya" })
        // The badge text is exactly the same in pair.xml and person.xml.
        assertEquals(oneString("pair.xml", "pair_one_sided_badge"), oneString("person.xml", "person_one_sided_badge"))
        assertEquals("One-sided until they scan you", oneString("person.xml", "person_one_sided_badge"))
    }

    private fun oneString(file: String, name: String): String {
        val root = DocumentBuilderFactory.newInstance().newDocumentBuilder()
            .parse(File("src/main/res/values/$file")).documentElement
        for (i in 0 until root.childNodes.length) {
            val node = root.childNodes.item(i) as? Element ?: continue
            if (node.tagName == "string" && node.getAttribute("name") == name) return node.textContent
        }
        error("Datasource missing $file $name")
    }

    @Test fun personPageAndContactListShowTheSameBadge() {
        val times = NetworkTimes(ZoneId.of("UTC"), Locale.ENGLISH, is24Hour = true)
        val id = "1".repeat(64)
        val input = PersonInput(
            id = id, known = PersonInput.Known(key, "Ravi", blocked = false), running = false,
            nowMs = 0L, times = times, oneSided = true,
        )
        val screen = PersonModel.build(input, PersonXmlTexts)
        val note = screen.items.filterIsInstance<PersonItem.Note>().single { it.key == "one_sided" }
        assertEquals("One-sided until they scan you", note.text)
        assertEquals(PersonTone.ATTENTION, note.tone)
        val sections = ContactBlocks.Sections(listOf(ContactBlocks.Entry(id, key, "Ravi", false, false)), emptyList())
        val items = PersonModel.people(sections, null, PersonXmlTexts, flow = { k, c ->
            ContactFlow.status(k, c, marks(key to contact), PairStatus(null, false, null, null, emptyList(), emptyList(),
                listOf(OneSidedContact(otherContact, otherKey, "Maya", 1)), emptyList()))
        })
        val person = items.filterIsInstance<PersonModel.PeopleItem.Person>().single()
        assertEquals("One-sided until they scan you", person.text)
        assertTrue(person.attention)
        assertTrue(person.description.contains("One-sided until they scan you"))
        val plain = PersonModel.people(sections, null, PersonXmlTexts).filterIsInstance<PersonModel.PeopleItem.Person>().single()
        assertEquals(null, plain.text)
        assertFalse(plain.attention)
    }
}
