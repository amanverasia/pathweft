package org.estudely.pathweft.client

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class PathweftOutboxInboxTest {
    private fun clientWith(answers: Map<String, String>): Pair<PathweftClient, FakeTransport> {
        val transport = FakeTransport { method, _ ->
            if (method == "access_status") FakeJson.status() else answers.getValue(method)
        }
        return fakeClient(transport) to transport
    }

    @Test fun queueParsesEntryAndPassesLifetimeAndHops() {
        val (client, transport) = clientWith(mapOf("queue" to FakeJson.ok(FakeJson.outboxEntry())))
        val entry = client.queue(FakeJson.alice, "hello later", lifetimeMs = 60_000L, hops = 3).okValue()
        assertEquals(FakeJson.msgUuid, entry.messageId)
        assertEquals(FakeJson.alice, entry.recipient)
        assertEquals("queued", entry.state)
        assertEquals(1700000000000L, entry.createdAtMs)
        assertEquals(1700086400000L, entry.expiresAtMs)
        assertEquals(8, entry.hops)
        assertEquals(2, entry.attempts)
        assertEquals(1700000001000L, entry.lastAttemptMs)
        assertEquals("no route yet", entry.lastError)
        assertNull(entry.receiptId)
        assertEquals(0, entry.receiptQueries)

        val fields = transport.calls.single { it.first == "queue" }.second
        assertEquals(60_000L, fields["lifetime_ms"])
        assertEquals(3, fields["hops"])
        assertEquals(FakeJson.alice, fields["to"])
    }

    @Test fun queueDefaultsOmitOptionalFields() {
        val (client, transport) = clientWith(mapOf("queue" to FakeJson.ok(FakeJson.outboxEntry())))
        client.queue(FakeJson.alice, "hello").okValue()
        val fields = transport.calls.single { it.first == "queue" }.second
        assertEquals("hello", fields["message"])
        assertTrue("lifetime_ms" !in fields)
        assertTrue("hops" !in fields)
    }

    @Test fun outboxListsEntriesAndCancelForgetRoundTrip() {
        val (client, transport) = clientWith(
            mapOf(
                "outbox" to FakeJson.ok(
                    JSONObject().put(
                        "entries",
                        JSONArray(listOf(FakeJson.outboxEntry(), FakeJson.outboxEntry("delivered", "22222222-2222-4222-8222-222222222222"))),
                    ),
                ),
                "outbox_cancel" to FakeJson.ok(FakeJson.outboxEntry("cancelled")),
                "outbox_forget" to FakeJson.ok(JSONObject().put("forgotten", FakeJson.msgUuid)),
            ),
        )
        val entries = client.outbox().okValue()
        assertEquals(2, entries.size)
        assertEquals("delivered", entries[1].state)

        val cancelled = client.outboxCancel(FakeJson.msgUuid).okValue()
        assertEquals("cancelled", cancelled.state)
        assertEquals(FakeJson.msgUuid, client.outboxForget(FakeJson.msgUuid).okValue())
        assertEquals(listOf("access_status", "outbox", "outbox_cancel", "outbox_forget"), transport.methods())
    }

    private fun inboxEntryJson(): JSONObject = JSONObject()
        .put("message_id", FakeJson.msgUuid)
        .put("source", FakeJson.alice)
        .put("received_at_ms", 1700000000000L)
        .put("channel", "org.example.chat")
        .put("plain_after_secure", true)
        .put("future_field", 1)

    @Test fun inboxPageParsesEntriesAndExpiredCount() {
        val (client, _) = clientWith(
            mapOf("inbox" to FakeJson.ok(JSONObject().put("entries", JSONArray(listOf(inboxEntryJson()))).put("expired", 3))),
        )
        val page = client.inbox().okValue()
        assertEquals(3, page.expired)
        val item = page.entries.single()
        assertEquals(FakeJson.msgUuid, item.messageId)
        assertEquals(FakeJson.alice, item.source)
        assertEquals(1700000000000L, item.receivedAtMs)
        assertEquals("org.example.chat", item.channel)
        assertTrue(item.plainAfterSecure)
    }

    @Test fun inboxReadAndForgetPassSourceOnlyWhenNamed() {
        val (client, transport) = clientWith(
            mapOf(
                "inbox_read" to FakeJson.ok(JSONObject(inboxEntryJson().toString()).put("text", "Hello from Alice")),
                "inbox_forget" to FakeJson.ok(JSONObject().put("forgotten", FakeJson.msgUuid)),
            ),
        )
        val message = client.inboxRead(FakeJson.msgUuid).okValue()
        assertEquals("Hello from Alice", message.text)
        assertTrue(message.plainAfterSecure)
        assertTrue("source" !in transport.calls.single { it.first == "inbox_read" }.second)

        client.inboxRead(FakeJson.msgUuid, FakeJson.alice).okValue()
        assertEquals(
            FakeJson.alice,
            transport.calls.last { it.first == "inbox_read" }.second["source"],
        )
        assertEquals(FakeJson.msgUuid, client.inboxForget(FakeJson.msgUuid, FakeJson.alice).okValue())
    }

    @Test fun unknownMessageAndFullOutboxStayRefusedWithWords() {
        val (client, _) = clientWith(
            mapOf(
                "inbox_read" to FakeJson.err("unknown retained message"),
                "queue" to FakeJson.err("outbox full; forget terminal entries first"),
            ),
        )
        val unknown = client.inboxRead(FakeJson.msgUuid)
        assertEquals(PathweftError.Kind.REFUSED, unknown.errKind())
        assertEquals("unknown retained message", unknown.errMessage())
        assertEquals(PathweftError.Kind.REFUSED, client.queue(FakeJson.alice, "hi").errKind())
    }
}
