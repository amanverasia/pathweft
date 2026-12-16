package org.estudely.pathweft.pocchat

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test

class PathweftClientTest {
    private class RecordingTransport(private val handler: (String, Map<String, String>) -> String?) : PathweftTransport {
        val calls = ArrayList<Pair<String, Map<String, String>>>()

        override fun call(method: String, fields: Map<String, String>): String? {
            calls.add(method to fields)
            return handler(method, fields)
        }
    }

    private val alice = "a".repeat(64)
    private val bob = "b".repeat(64)
    private val msgUuid = "11111111-2222-4333-8444-555555555555"
    private val rcptUuid = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee"

    @Test fun statusAndRequestAccessParseAllStates() {
        val responses = ArrayDeque(
            listOf(
                JSONObject().put("ok", true).put("result", JSONObject().put("status", "none")).toString(),
                JSONObject().put("ok", true).put("result", JSONObject().put("status", "pending")).toString(),
                JSONObject().put("ok", true).put("result", JSONObject().put("status", "approved")).toString(),
            ),
        )
        val transport = RecordingTransport { _, _ -> responses.removeFirst() }
        val client = PathweftClient(transport)

        assertEquals(PathweftResult.Ok(AccessStatus.NONE), client.accessStatus())
        assertEquals(PathweftResult.Ok(AccessStatus.PENDING), client.requestAccess())
        assertEquals(PathweftResult.Ok(AccessStatus.APPROVED), client.accessStatus())
        assertEquals(listOf("access_status", "request_access", "access_status"), transport.calls.map { it.first })
    }

    @Test fun contactsListParsesValidIdsAndRejectsMalformedOnes() {
        val okTransport = RecordingTransport { _, _ ->
            JSONObject().put("ok", true)
                .put("result", JSONObject().put("contacts", JSONArray(listOf(alice, bob))))
                .toString()
        }
        assertEquals(PathweftResult.Ok(listOf(alice, bob)), PathweftClient(okTransport).approvedContacts())

        val badTransport = RecordingTransport { _, _ ->
            JSONObject().put("ok", true)
                .put("result", JSONObject().put("contacts", JSONArray(listOf("not-hex"))))
                .toString()
        }
        assertTrue(PathweftClient(badTransport).approvedContacts() is PathweftResult.Err)
    }

    @Test fun sendValidatesRecipientAndUtf8LengthLocallyBeforeCallingTransport() {
        val transport = RecordingTransport { _, fields ->
            JSONObject().put("ok", true).put(
                "result",
                JSONObject()
                    .put("status", "delivered")
                    .put("message_id", msgUuid)
                    .put("recipient", fields["to"])
                    .put("receipt_id", rcptUuid),
            ).toString()
        }
        val client = PathweftClient(transport)

        assertTrue(client.send("short-id", "hi") is PathweftResult.Err)
        assertTrue(client.send(alice, "") is PathweftResult.Err)
        val tooLongMultiByte = "é".repeat(257) // 514 UTF-8 bytes
        assertTrue(client.send(alice, tooLongMultiByte) is PathweftResult.Err)
        assertTrue("invalid local inputs must not hit transport", transport.calls.isEmpty())

        val exact512Bytes = "é".repeat(256)
        val sent = client.send(alice, exact512Bytes)
        assertEquals(PathweftResult.Ok(SendReceipt(msgUuid, alice, rcptUuid)), sent)
        assertEquals(1, transport.calls.size)
        assertEquals("send", transport.calls.single().first)
    }

    @Test fun inboxReadAndForgetValidateUuidAndPreserveFlags() {
        val transport = RecordingTransport { method, _ ->
            when (method) {
                "inbox" -> JSONObject().put("ok", true).put(
                    "result",
                    JSONObject().put(
                        "entries",
                        JSONArray().put(
                            JSONObject()
                                .put("message_id", msgUuid)
                                .put("source", alice)
                                .put("received_at_ms", 1700000000000L)
                                .put("channel", "org.estudely.pathweft.pocchat")
                                .put("plain_after_secure", true),
                        ),
                    ),
                ).toString()
                "inbox_read" -> JSONObject().put("ok", true).put(
                    "result",
                    JSONObject()
                        .put("message_id", msgUuid)
                        .put("source", alice)
                        .put("received_at_ms", 1700000000000L)
                        .put("text", "Hello from Alice")
                        .put("channel", "org.estudely.pathweft.pocchat")
                        .put("plain_after_secure", true),
                ).toString()
                "inbox_forget" -> JSONObject().put("ok", true).put(
                    "result",
                    JSONObject().put("forgotten", msgUuid),
                ).toString()
                else -> error("unexpected method $method")
            }
        }
        val client = PathweftClient(transport)

        assertTrue(client.readMessage("not-a-uuid") is PathweftResult.Err)
        assertTrue(client.forgetMessage("not-a-uuid") is PathweftResult.Err)
        assertTrue(transport.calls.isEmpty())

        val listed = client.inbox() as PathweftResult.Ok
        assertEquals(1, listed.value.size)
        assertTrue(listed.value.single().plainAfterSecure)

        val read = client.readMessage(msgUuid) as PathweftResult.Ok
        assertEquals("Hello from Alice", read.value.text)
        assertTrue(read.value.plainAfterSecure)

        val forgot = client.forgetMessage(msgUuid)
        assertEquals(PathweftResult.Ok(msgUuid), forgot)
    }

    @Test fun nullMalformedAndErrorEnvelopesReturnErrWithoutThrowing() {
        val nullClient = PathweftClient(RecordingTransport { _, _ -> null })
        assertEquals(PathweftResult.Err("Pathweft did not answer"), nullClient.accessStatus())

        val garbageClient = PathweftClient(RecordingTransport { _, _ -> "not json{" })
        assertEquals(PathweftResult.Err("Invalid response from Pathweft"), garbageClient.inbox())

        val errorClient = PathweftClient(RecordingTransport { _, _ ->
            JSONObject().put("ok", false).put("error", "App access is not approved").toString()
        })
        assertEquals(PathweftResult.Err("App access is not approved"), errorClient.approvedContacts())
    }
}
