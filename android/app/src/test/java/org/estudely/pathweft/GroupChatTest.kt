package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test

class GroupChatTest {
    @Test fun nameAndTextHaveDifferentWireLimits() {
        assertNull(GroupChat.nameProblem("Team 1"))
        for (bad in listOf("", "One  two", " Three", "Four ", "Café", "X".repeat(49))) {
            assertNotNull(bad, GroupChat.nameProblem(bad))
        }
        assertNull(GroupChat.textProblem("🌱".repeat(128)))
        assertNotNull(GroupChat.textProblem("🌱".repeat(128) + "a"))
        assertNotNull(GroupChat.textProblem("hello\u0000"))
        assertNotNull(GroupChat.textProblem("  \n\u202e"))
    }

    @Test fun hiddenRowsAndRetractedTextDoNotReachTheScreen() {
        val rows = JSONArray()
        for (kind in listOf("message", "hidden", "retract", "pending_retract", "retracted")) {
            rows.put(JSONObject().put("kind", kind).put("author", "author").put("message_id", kind)
                .put("text", if (kind == "message") "he\u202ello" else "gone").put("can_retract", true))
        }
        val page = GroupChat.page(JSONObject().put("messages", rows).put("next_start", 32), 0)
        assertEquals(listOf("hello", null), page.messages.map { it.text })
        assertEquals(listOf(true, false), page.messages.map { it.canRetract })
        assertEquals(32, page.older)
    }

    @Test fun onlyAQueuedWriteClearsTheDraftAndQueueingDoesNotClaimDelivery() {
        fun result(body: String) = GroupChat.outcome(JSONObject().put("ok", true).put("result", JSONObject(body)), false)
        assertFalse(result("""{"queued":false,"deferred":"no_history"}""").queued)
        assertFalse(result("""{"queued":false,"refused":"not_authorised"}""").queued)
        val sent = result("""{"queued":true,"fanout_copies":2,"skipped_count":1}""")
        assertTrue(sent.queued)
        assertTrue(sent.note.contains("queued for 2 members"))
        assertTrue(sent.note.contains("Skipped: 1"))
        assertFalse(sent.note.contains("delivered", ignoreCase = true))
        assertTrue(result("""{"queued":true,"fanout_copies":0}""").note.contains("here only"))
    }

    @Test fun deliveryCountsOnlyConfirmedCopiesAndKeepsUnknownHistoryDistinct() {
        val states = listOf("delivered", "in_flight", "queued", "unconfirmed", "expired", "cancelled",
            "cancelled_removed", "skipped", "unknown")
        val copies = JSONArray(states.mapIndexed { i, state ->
            JSONObject().put("member", "peer$i").put("state", state)
        })
        val row = JSONObject("""{"kind":"message","author":"me","message_id":"one","text":"hello"}""")
            .put("deliveries", copies)
        fun message() = GroupChat.page(JSONObject().put("messages", JSONArray().put(row)), 0).messages.single()
        val deliveries = message().deliveries!!
        assertEquals(states, deliveries.map { it.state })
        assertEquals("peer3", deliveries[3].member)
        assertEquals("Delivered to 1 of 9 · 1 skipped", GroupChat.deliverySummary(deliveries))
        assertEquals("Delivery unconfirmed", GroupChat.stateLabel(deliveries[3].state))
        assertEquals("Status unavailable", GroupChat.stateLabel(deliveries.last().state))
        assertEquals("Saved here only", GroupChat.deliverySummary(emptyList()))
        assertEquals("Delivery history unavailable", GroupChat.deliverySummary(null))
        row.put("kind", "retracted")
        assertNull(message().deliveries)
    }

    @Test fun personalQueueRequiresASavedIdAndPersonalHistoryKeepsSecurityWarnings() {
        val full = GroupChat.personalOutcome(JSONObject("""{"ok":false,"error":"outbox full; forget terminal entries first"}"""))
        assertFalse(full.queued)
        assertTrue(full.note, full.note.contains("still waiting") && "terminal" !in full.note)
        assertFalse(GroupChat.personalOutcome(JSONObject("""{"ok":true,"result":{}}""")).queued)
        assertTrue(GroupChat.personalOutcome(JSONObject("""{"ok":true,"result":{"message_id":"one"}}""")).queued)
        val page = GroupChat.page(JSONObject("""{"messages":[
            {"kind":"message","message_id":"one","author":"me","text":"hi","state":"in_flight"},
            {"kind":"message","message_id":"one","author":"peer","text":"hello",
                "plain_after_secure":true,"unconfirmed":true}]}"""), 0)
        assertEquals("in_flight", page.messages[0].state)
        assertEquals(SavedMessages.markers(true, true), page.messages[1].warnings)
        assertFalse(page.messages.any { it.canRetract })
    }
}
