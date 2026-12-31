package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test

/** The outbox listing may now hold entries the node queued for itself; the person must only see messages. */
class OutgoingListTest {
    private fun entry(id: String, state: String = "queued", kind: String? = null, extra: JSONObject.() -> Unit = {}) =
        JSONObject().put("message_id", id).put("recipient", "fedcba9876543210fedcba9876543210")
            .put("state", state).put("attempts", 1).put("receipt_queries", 0).put("redeliveries", 0)
            .also { if (kind != null) it.put("kind", kind) }.apply(extra)

    private fun list(vararg entries: JSONObject) = SavedMessages.parseOutgoing(JSONArray(entries.toList()))

    @Test fun onlyMessagesAreListedFromAMixedListing() {
        val parsed = list(
            entry("m1", kind = "message"),
            entry("h1", kind = "hello"),
            entry("r1", kind = "reset"),
            entry("x1", kind = "from_the_future"),
            entry("m2", state = "delivered", kind = "message"),
        )
        assertEquals(listOf("m1", "m2"), parsed.entries.map { it.id })
        assertEquals(3, parsed.hidden)
        assertEquals(0, parsed.malformed)
    }

    @Test fun countsAndPendingExcludeOtherKinds() {
        val parsed = list(
            entry("m1", state = "queued", kind = "message"),
            entry("h1", state = "queued", kind = "hello"),
            entry("h2", state = "in_flight", kind = "hello"),
            entry("r1", state = "queued", kind = "reset"),
            entry("x1", state = "in_flight", kind = "mystery"),
            entry("m2", state = "in_flight", kind = "message"),
            entry("m3", state = "delivered", kind = "message"),
            entry("m4", state = "queued"),
        )
        assertEquals(3, parsed.count)
        assertEquals(2, parsed.pending)
        assertEquals(5, parsed.hidden)
    }

    @Test fun aMissingKindIsHidden() {
        val parsed = list(entry("old1"), entry("old2", state = "unconfirmed"))
        assertTrue(parsed.entries.isEmpty())
        assertEquals(2, parsed.hidden)
    }

    @Test fun anUnusualKindIsHiddenNotShown() {
        val odd = listOf<Any?>(JSONObject.NULL, "", "Message", "MESSAGE", " message", 7, true, JSONObject(), JSONArray())
        for (kind in odd) {
            val json = entry("e1").put("kind", kind)
            val parsed = list(json)
            assertTrue("kind $kind", parsed.entries.isEmpty())
            assertEquals("kind $kind", 1, parsed.hidden)
        }
    }

    @Test fun aHiddenEntryIsNeverReadBeyondItsKind() {
        // No message_id, recipient or state at all: still just hidden, and nothing throws.
        val parsed = list(JSONObject().put("kind", "hello"), JSONObject().put("kind", "reset").put("state", 5))
        assertTrue(parsed.entries.isEmpty())
        assertEquals(2, parsed.hidden)
        assertEquals(0, parsed.malformed)
    }

    @Test fun newFieldsOnAMessageAreIgnored() {
        // Additive `message_id` change in the node: the id shown is the message id; extra fields are harmless.
        val parsed = list(entry("inner-id", kind = "message") {
            put("packet_id", "envelope-id"); put("first_flight", "hello"); put("new_future_field", JSONObject().put("a", 1))
        })
        assertEquals(1, parsed.count)
        assertEquals("inner-id", parsed.entries.single().id)
    }

    @Test fun malformedMessagesAreSkippedAndCountedWithoutThrowing() {
        val broken = JSONArray().put(JSONObject.NULL).put("text").put(JSONObject().put("state", "queued"))
            .put(entry("good", kind = "message"))
            .put(JSONObject().put("message_id", JSONObject.NULL).put("recipient", "r").put("state", "queued").put("kind", "message"))
        val parsed = SavedMessages.parseOutgoing(broken)
        assertEquals(listOf("good"), parsed.entries.map { it.id })
        assertEquals(3, parsed.malformed)
        assertEquals(1, parsed.hidden)
        assertEquals(0, SavedMessages.parseOutgoing(null).count)
        assertEquals(0, SavedMessages.parseOutgoing(JSONArray()).count)
    }

    @Test fun messageFieldsAreMappedAsBefore() {
        val parsed = list(entry("m1", state = "unconfirmed", kind = "message") {
            put("attempts", 2); put("receipt_queries", 1); put("redeliveries", 3)
            put("last_error", "receipt_timeout"); put("last_query_error", JSONObject.NULL)
            put("mailbox", JSONObject().put("relay_result", "stored"))
        })
        val entry = parsed.entries.single()
        assertEquals(2, entry.attempts)
        assertEquals(1, entry.receiptQueries)
        assertEquals(3, entry.redeliveries)
        assertEquals("receipt_timeout", entry.lastError)
        assertEquals("stored", entry.mailboxResult)
        assertTrue(entry.canForget)
    }

    @Test fun nodeOutboxJsonWithAllKindsParsesFromText() {
        val text = """{"entries":[
            {"message_id":"a1","recipient":"r","state":"queued","kind":"message"},
            {"message_id":"b2","recipient":"r","state":"queued","kind":"hello"},
            {"message_id":"c3","recipient":"r","state":"queued","kind":"reset"},
            {"message_id":"d4","recipient":"r","state":"queued"}]}"""
        val parsed = SavedMessages.parseOutgoing(JSONObject(text).optJSONArray("entries"))
        assertEquals(listOf("a1"), parsed.entries.map { it.id })
        assertEquals(3, parsed.hidden)
    }
}
