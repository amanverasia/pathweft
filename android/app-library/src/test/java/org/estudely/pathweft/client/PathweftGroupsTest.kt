package org.estudely.pathweft.client

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class PathweftGroupsTest {
    private fun clientWith(answers: Map<String, String>): Pair<PathweftClient, FakeTransport> {
        val transport = FakeTransport { method, _ ->
            if (method == "access_status") FakeJson.status() else answers.getValue(method)
        }
        return fakeClient(transport) to transport
    }

    private fun messageRow(retracted: Boolean = false): JSONObject {
        val row = JSONObject()
            .put("message_id", FakeJson.groupMsg)
            .put("author", FakeJson.alice)
            .put("seq", 7)
            .put("received_at_ms", 1700000000000L)
            .put("future_field", "ignored")
        return if (retracted) {
            row.put("kind", "retracted")
        } else {
            row.put("kind", "message").put("text", "Hello group").put("can_retract", true)
                .put("deliveries", JSONArray().put(JSONObject().put("member", FakeJson.bob).put("state", "delivered")))
        }
    }

    @Test fun groupStatusParsesPageAndNextStart() {
        val (client, _) = clientWith(
            mapOf(
                "group_status" to FakeJson.ok(
                    JSONObject()
                        .put(
                            "groups",
                            JSONArray().put(
                                JSONObject().put("group", FakeJson.group).put("name", "Hiking club")
                                    .put("owner_is_member", true).put("key_approval_needed", false)
                                    .put("future_field", 1),
                            ),
                        )
                        .put("next_start", 4),
                ),
            ),
        )
        val page = client.groupStatus().okValue()
        assertEquals(4L, page.nextStart)
        val summary = page.groups.single()
        assertEquals(FakeJson.group, summary.group)
        assertEquals("Hiking club", summary.name)
        assertTrue(summary.ownerIsMember)
        assertFalse(summary.keyApprovalNeeded)
    }

    @Test fun groupStatusRefusedWithoutGroupsSwitchKeepsWords() {
        val (client, _) = clientWith(mapOf("group_status" to FakeJson.err("app has no groups permission")))
        val refused = client.groupStatus()
        assertEquals(PathweftError.Kind.REFUSED, refused.errKind())
        assertEquals("app has no groups permission", refused.errMessage())
    }

    @Test fun groupsFeatureMissingRefusesLocally() {
        val transport = FakeTransport { method, _ ->
            if (method == "access_status") FakeJson.status(features = FakeJson.allFeatures - "groups") else error("unexpected $method")
        }
        assertEquals(PathweftError.Kind.FEATURE_UNAVAILABLE, fakeClient(transport).groupStatus().errKind())
    }

    @Test fun createAndAddParseTheirAnswers() {
        val (client, transport) = clientWith(
            mapOf(
                "group_create" to FakeJson.ok(JSONObject().put("group", FakeJson.group)),
                "group_add" to FakeJson.ok(JSONObject().put("invited", true)),
            ),
        )
        assertEquals(FakeJson.group, client.groupCreate("Hiking club").okValue())
        assertTrue(client.groupAdd(FakeJson.group, FakeJson.bob).okValue())
        assertEquals(FakeJson.bob, transport.calls.single { it.first == "group_add" }.second["contact"])
    }

    @Test fun groupMessagesParseTextRetractedAndDeliveries() {
        val (client, _) = clientWith(
            mapOf(
                "group_messages" to FakeJson.ok(
                    JSONObject().put("messages", JSONArray(listOf(messageRow(), messageRow(retracted = true)))).put("next_start", JSONObject.NULL),
                ),
                "group_message_read" to FakeJson.ok(messageRow()),
            ),
        )
        val page = client.groupMessages(FakeJson.group).okValue()
        assertNull(page.nextStart)
        val text = page.messages[0]
        assertEquals("message", text.kind)
        assertEquals("Hello group", text.text)
        assertTrue(text.canRetract)
        assertEquals(7L, text.seq)
        assertEquals(listOf(GroupDelivery(FakeJson.bob, "delivered")), text.deliveries)

        val placeholder = page.messages[1]
        assertEquals("retracted", placeholder.kind)
        assertNull(placeholder.text)
        assertFalse(placeholder.canRetract)
        assertTrue(placeholder.deliveries.isEmpty())

        assertEquals(FakeJson.groupMsg, client.groupMessageRead(FakeJson.group, FakeJson.groupMsg).okValue().messageId)
    }

    @Test fun groupSendAndRetractParseQueuedAndDeferred() {
        val transport = FakeTransport { method, _ ->
            when (method) {
                "access_status" -> FakeJson.status()
                "group_send" -> FakeJson.ok(
                    JSONObject().put("queued", true).put("msg_id", FakeJson.groupMsg).put("seq", 9)
                        .put("fanout_copies", 3).put("skipped_count", 1)
                        .put("skipped_pending_keys", JSONArray(listOf(FakeJson.bob)))
                        .put("first_flight_members", JSONArray()),
                )
                "group_retract" -> FakeJson.ok(JSONObject().put("queued", false).put("deferred", "checking_numbers"))
                else -> error("unexpected $method")
            }
        }
        val queuedClient = fakeClient(transport)
        val sent = queuedClient.groupSend(FakeJson.group, "Hello group", lifetimeMs = 60_000L, hops = 2).okValue()
        assertTrue(sent.queued)
        assertEquals(FakeJson.groupMsg, sent.msgId)
        assertEquals(9L, sent.seq)
        assertEquals(3, sent.fanoutCopies)
        assertEquals(1, sent.skippedCount)
        assertEquals(listOf(FakeJson.bob), sent.skippedPendingKeys)
        assertNull(sent.reason)

        val deferred = queuedClient.groupRetract(FakeJson.group, FakeJson.groupMsg).okValue()
        assertFalse(deferred.queued)
        assertEquals("checking_numbers", deferred.reason)
        assertNull(deferred.msgId)
        val fields = transport.calls.single { it.first == "group_send" }.second
        assertEquals(60_000L, fields["lifetime_ms"])
        assertEquals(2, fields["hops"])
    }

    @Test fun groupForgetOutboxCancelAndForgetParse() {
        val (client, _) = clientWith(
            mapOf(
                "group_message_forget" to FakeJson.ok(JSONObject().put("forgotten", true)),
                "group_outbox" to FakeJson.ok(
                    JSONObject().put(
                        "records",
                        JSONArray().put(
                            JSONObject().put("message_id", FakeJson.groupMsg).put("kind", "message").put("seq", 9)
                                .put("created_at_ms", 1700000000000L).put("expires_at_ms", 1700086400000L)
                                .put("fanout_copies", 2)
                                .put("deliveries", JSONArray().put(JSONObject().put("member", FakeJson.bob).put("state", "queued")))
                                .put(
                                    "first_flight_members",
                                    JSONArray().put(JSONObject().put("member", FakeJson.alice).put("first_flight", "hello")),
                                ),
                        ),
                    ).put("next_start", JSONObject.NULL),
                ),
                "group_outbox_cancel" to FakeJson.ok(JSONObject().put("cancelled", 2)),
                "group_outbox_forget" to FakeJson.ok(JSONObject().put("forgotten", true)),
            ),
        )
        assertTrue(client.groupMessageForget(FakeJson.group, FakeJson.groupMsg).okValue())
        val record = client.groupOutbox(FakeJson.group).okValue().records.single()
        assertEquals(FakeJson.groupMsg, record.messageId)
        assertEquals("message", record.kind)
        assertEquals(9L, record.seq)
        assertEquals(2, record.fanoutCopies)
        assertEquals(listOf(GroupDelivery(FakeJson.bob, "queued")), record.deliveries)
        assertEquals(listOf(FakeJson.alice), record.firstFlightMembers)
        assertEquals(2, client.groupOutboxCancel(FakeJson.group, FakeJson.groupMsg).okValue())
        assertTrue(client.groupOutboxForget(FakeJson.group, FakeJson.groupMsg).okValue())
    }

    @Test fun unavailableGroupStaysRefusedWithWords() {
        val (client, _) = clientWith(mapOf("group_messages" to FakeJson.err("group unavailable to this app")))
        val refused = client.groupMessages(FakeJson.group)
        assertEquals(PathweftError.Kind.REFUSED, refused.errKind())
        assertEquals("group unavailable to this app", refused.errMessage())
    }
}
