package org.estudely.pathweft.pocchat

import org.estudely.pathweft.client.PathweftClient
import org.estudely.pathweft.client.PathweftProviderVerifier
import org.estudely.pathweft.client.ProviderCheck
import org.estudely.pathweft.client.PathweftResult
import org.estudely.pathweft.client.PathweftTransport
import org.estudely.pathweft.client.RELEASE_PACKAGE
import org.estudely.pathweft.client.RELEASE_SIGNER_SHA256_HEX
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test

class ChatModelTest {
    // The library client over a scripted transport; the verifier trusts the fake provider.
    private fun client(transport: PathweftTransport): PathweftClient = PathweftClient(
        transport,
        PathweftProviderVerifier {
            ProviderCheck.Trusted(RELEASE_PACKAGE, "$RELEASE_PACKAGE.apps", setOf(RELEASE_SIGNER_SHA256_HEX))
        },
    )

    private class MemoryChatStore : ChatStore {
        var value: String? = null
        override fun getString(key: String): String? = if (key == ChatModel.STATE_KEY) value else null
        override fun putString(key: String, value: String): Boolean {
            if (key != ChatModel.STATE_KEY) return false
            this.value = value
            return true
        }
    }

    private class ScriptedTransport(
        private val inboxEntries: MutableList<JSONObject> = ArrayList(),
        private val bodies: MutableMap<String, String> = LinkedHashMap(),
        private val failingReads: Set<String> = emptySet(),
    ) : PathweftTransport {
        val methodsCalled = ArrayList<String>()
        var sendCounter = 0

        override fun call(method: String, fields: Map<String, Any>): String {
            methodsCalled.add(method)
            return when (method) {
                "access_status" -> JSONObject().put("ok", true).put(
                    "result",
                    JSONObject().put("status", "approved").put("protocol_version", 1)
                        .put("protocol_status", "preview")
                        .put("features", JSONArray(listOf("send", "inbox"))),
                ).toString()
                "inbox" -> JSONObject().put("ok", true)
                    .put("result", JSONObject().put("entries", JSONArray(inboxEntries))).toString()
                "inbox_read" -> {
                    val id = (fields.getValue("message_id") as String)
                    if (id in failingReads) {
                        JSONObject().put("ok", false).put("error", "corrupt entry").toString()
                    } else {
                        val entry = inboxEntries.first { it.getString("message_id") == id }
                        JSONObject().put("ok", true).put(
                            "result",
                            JSONObject(entry.toString()).put("text", bodies.getValue(id)),
                        ).toString()
                    }
                }
                "inbox_forget" -> JSONObject().put("ok", true)
                    .put("result", JSONObject().put("forgotten", (fields.getValue("message_id") as String))).toString()
                "send" -> {
                    sendCounter++
                    val id = "00000000-0000-4000-8000-%012x".format(sendCounter)
                    JSONObject().put("ok", true).put(
                        "result",
                        JSONObject()
                            .put("status", "delivered")
                            .put("message_id", id)
                            .put("recipient", (fields.getValue("to") as String))
                            .put("receipt_id", "ffffffff-0000-4000-8000-%012x".format(sendCounter)),
                    ).toString()
                }
                else -> JSONObject().put("ok", false).put("error", "unexpected $method").toString()
            }
        }
    }

    private val alice = "a".repeat(64)
    private val bob = "b".repeat(64)
    private val id1 = "11111111-1111-4111-8111-111111111111"
    private val id2 = "22222222-2222-4222-8222-222222222222"

    private fun inboxItem(id: String, source: String, ts: Long, plainAfterSecure: Boolean = false) =
        JSONObject()
            .put("message_id", id)
            .put("source", source)
            .put("received_at_ms", ts)
            .put("plain_after_secure", plainAfterSecure)

    @Test fun syncInboxDeduplicatesAndNeverForgetsAutomatically() {
        val store = MemoryChatStore()
        val transport = ScriptedTransport(
            inboxEntries = mutableListOf(inboxItem(id1, alice, 1000L, plainAfterSecure = true)),
            bodies = linkedMapOf(id1 to "Hello\u202E there\u0007\nLine two"),
        )
        val client = client(transport)
        val model = ChatModel(store)

        val first = model.syncInbox(client) as PathweftResult.Ok
        assertEquals(1, first.value.added)
        assertTrue(first.value.skippedErrors.isEmpty())
        assertFalse("inbox_forget must never be called during sync", "inbox_forget" in transport.methodsCalled)

        // Second sync skips already-read id1 without calling inbox_read again.
        transport.methodsCalled.clear()
        val second = model.syncInbox(client) as PathweftResult.Ok
        assertEquals(0, second.value.added)
        assertEquals(listOf("inbox"), transport.methodsCalled)

        val thread = model.messagesFor(alice)
        assertEquals(1, thread.size)
        assertEquals("Hello there\nLine two", thread.single().text)
        assertTrue(thread.single().plainAfterSecure)
        assertFalse(thread.single().forgottenFromPathweft)

        // Survives reload from store.
        val reloaded = ChatModel(store)
        assertEquals(thread, reloaded.messagesFor(alice))
    }

    @Test fun syncInboxRecordsPartialReadFailureWhileKeepingReadableMessages() {
        val store = MemoryChatStore()
        val transport = ScriptedTransport(
            inboxEntries = mutableListOf(inboxItem(id1, alice, 1000L), inboxItem(id2, alice, 2000L)),
            bodies = linkedMapOf(id1 to "readable", id2 to "ignored"),
            failingReads = setOf(id2),
        )
        val model = ChatModel(store)
        val report = (model.syncInbox(client(transport)) as PathweftResult.Ok).value
        assertEquals(1, report.added)
        assertEquals(1, report.skippedErrors.size)
        assertEquals(listOf("readable"), model.messagesFor(alice).map { it.text })
    }

    @Test fun explicitForgetCallsPathweftAndKeepsLocalCopyFlagged() {
        val store = MemoryChatStore()
        val transport = ScriptedTransport(
            inboxEntries = mutableListOf(inboxItem(id1, alice, 1000L)),
            bodies = linkedMapOf(id1 to "keep locally"),
        )
        val client = client(transport)
        val model = ChatModel(store)
        model.syncInbox(client)

        assertEquals(PathweftResult.Ok(Unit), model.forgetIncoming(client, id1, alice))
        assertTrue("inbox_forget" in transport.methodsCalled)
        val msg = ChatModel(store).messagesFor(alice).single()
        assertEquals("keep locally", msg.text)
        assertTrue(msg.forgottenFromPathweft)
    }

    /** Answers like the node since S-21: an id two senders used needs `source`, any other must not need it. */
    private class SharedIdTransport(private val entries: List<JSONObject>) : PathweftTransport {
        val calls = ArrayList<Pair<String, Map<String, Any>>>()

        override fun call(method: String, fields: Map<String, Any>): String {
            calls.add(method to fields)
            if (method == "access_status") {
                return JSONObject().put("ok", true).put(
                    "result",
                    JSONObject().put("status", "approved").put("protocol_version", 1)
                        .put("protocol_status", "preview")
                        .put("features", JSONArray(listOf("send", "inbox"))),
                ).toString()
            }
            if (method == "inbox") {
                return JSONObject().put("ok", true)
                    .put("result", JSONObject().put("entries", JSONArray(entries))).toString()
            }
            val id = (fields.getValue("message_id") as String)
            val matches = entries.filter {
                it.getString("message_id") == id && (fields["source"] ?: it.getString("source")) == it.getString("source")
            }
            if (matches.size != 1) {
                return JSONObject().put("ok", false).put("error", "two senders used this message id").toString()
            }
            val entry = matches.single()
            return when (method) {
                "inbox_read" -> JSONObject().put("ok", true).put(
                    "result",
                    JSONObject(entry.toString()).put("text", "from " + entry.getString("source").take(1)),
                ).toString()
                else -> JSONObject().put("ok", true).put("result", JSONObject().put("forgotten", id)).toString()
            }
        }
    }

    @Test fun oneIdFromTwoSendersIsTwoMessagesAndOnlyItNamesTheSender() {
        val store = MemoryChatStore()
        val transport = SharedIdTransport(
            listOf(inboxItem(id1, alice, 1000L), inboxItem(id1, bob, 1001L), inboxItem(id2, alice, 1002L)),
        )
        val client = client(transport)
        val model = ChatModel(store)
        val report = (model.syncInbox(client) as PathweftResult.Ok).value
        assertEquals(3, report.added)
        assertEquals(emptyList<String>(), report.skippedErrors)
        assertEquals(listOf("from a", "from a"), model.messagesFor(alice).map { it.text })
        assertEquals(listOf("from b"), model.messagesFor(bob).map { it.text })
        val reads = transport.calls.filter { it.first == "inbox_read" }.map { it.second }
        assertEquals(setOf(alice, bob), reads.filter { it["message_id"] == id1 }.map { it["source"] }.toSet())
        assertFalse("source" in reads.single { it["message_id"] == id2 })
        // A second sync adds nothing: both senders' copies of id1 are known.
        assertEquals(0, (model.syncInbox(client) as PathweftResult.Ok).value.added)

        assertEquals(PathweftResult.Ok(Unit), model.forgetIncoming(client, id1, bob))
        assertEquals(bob, transport.calls.last().second["source"])
        assertTrue(model.messagesFor(bob).single().forgottenFromPathweft)
        assertFalse(model.messagesFor(alice).any { it.forgottenFromPathweft })
        assertEquals(PathweftResult.Ok(Unit), model.forgetIncoming(client, id2, alice))
        assertFalse("source" in transport.calls.last().second)
    }

    @Test fun sendEnforcesApprovedContactsAndPersistsOutgoingMessage() {
        val store = MemoryChatStore()
        val transport = ScriptedTransport()
        val client = client(transport)
        var now = 5000L
        val model = ChatModel(store) { now }

        val blocked = model.sendMessage(client, listOf(alice), bob, "should not send")
        assertTrue(blocked is PathweftResult.Err)
        assertTrue(transport.methodsCalled.isEmpty())

        val ok = model.sendMessage(client, listOf(alice), alice, "hi alice") as PathweftResult.Ok
        assertEquals(Direction.OUTGOING, ok.value.direction)
        assertEquals(5000L, ok.value.timestampMs)
        assertEquals("hi alice", ChatModel(store).messagesFor(alice).single().text)
    }

    @Test fun nicknamesSanitizeAndPersistAndRevokedContactsStayInKnownPeers() {
        val store = MemoryChatStore()
        val transport = ScriptedTransport(
            inboxEntries = mutableListOf(inboxItem(id1, bob, 1000L)),
            bodies = linkedMapOf(id1 to "from bob"),
        )
        val client = client(transport)
        val model = ChatModel(store)
        model.syncInbox(client)
        model.setNickname(bob, "  Bob\u202E\nDev  ")

        val reloaded = ChatModel(store)
        assertEquals("Bob Dev", reloaded.nickname(bob))
        assertEquals("Bob Dev (${bob.take(12)}…)", reloaded.displayName(bob))
        assertEquals(listOf(bob), reloaded.knownPeers())

        // Clearing nickname reverts to short node ID.
        reloaded.setNickname(bob, "   ")
        assertNull(ChatModel(store).nickname(bob))
        assertEquals("${bob.take(12)}…", ChatModel(store).displayName(bob))
    }

    @Test fun localHistoryIsCappedAt500NewestMessages() {
        val store = MemoryChatStore()
        val transport = ScriptedTransport()
        val client = client(transport)
        var now = 1L
        val model = ChatModel(store) { now++ }

        for (i in 1..505) {
            assertTrue(model.sendMessage(client, listOf(alice), alice, "m-$i") is PathweftResult.Ok)
        }
        val reloaded = ChatModel(store).messagesFor(alice)
        assertEquals(ChatModel.MAX_MESSAGES, reloaded.size)
        assertEquals("m-6", reloaded.first().text)
        assertEquals("m-505", reloaded.last().text)
    }

    @Test fun clearConversationRemovesOnlyTargetPeerLocallyAndKeepsNicknames() {
        val store = MemoryChatStore()
        val transport = ScriptedTransport(
            inboxEntries = mutableListOf(inboxItem(id1, bob, 1000L)),
            bodies = linkedMapOf(id1 to "from bob"),
        )
        val client = client(transport)
        var now = 2000L
        val model = ChatModel(store) { now++ }
        model.syncInbox(client)
        model.setNickname(alice, "Alice")
        model.setNickname(bob, "Bob")
        assertTrue(model.sendMessage(client, listOf(alice, bob), alice, "hi alice") is PathweftResult.Ok)
        assertTrue(model.sendMessage(client, listOf(alice, bob), bob, "hi bob") is PathweftResult.Ok)

        transport.methodsCalled.clear()
        assertEquals(2, model.clearConversation(bob))
        assertEquals(0, model.clearConversation(bob))
        assertTrue("clearConversation must never call Pathweft", transport.methodsCalled.isEmpty())

        val reloaded = ChatModel(store)
        assertTrue(reloaded.messagesFor(bob).isEmpty())
        assertEquals("Bob", reloaded.nickname(bob))
        assertEquals("Alice", reloaded.nickname(alice))
        assertEquals(listOf("hi alice"), reloaded.messagesFor(alice).map { it.text })
    }
}
