package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test

class SavedMessagesTest {
    private fun entry(state: String) = OutgoingEntry(
        id = "0123456789abcdef0123456789abcdef",
        recipient = "fedcba9876543210fedcba9876543210",
        state = state,
        attempts = 2,
        receiptQueries = 1,
        redeliveries = 3,
        lastError = "receipt_timeout",
    )

    @Test fun outgoingActionsMatchEveryDeliveryState() {
        val expected = mapOf(
            "queued" to Pair(true, false),
            "in_flight" to Pair(false, false),
            "unconfirmed" to Pair(false, true),
            "delivered" to Pair(false, true),
            "expired" to Pair(false, true),
            "cancelled" to Pair(false, true),
            "unexpected" to Pair(false, false),
        )
        for ((state, actions) in expected) {
            val entry = entry(state)
            assertEquals(state, actions.first, entry.canCancel)
            assertEquals(state, actions.second, entry.canForget)
        }
    }

    @Test fun outgoingLabelsContainOnlyPublicMetadata() {
        val entry = entry("unconfirmed")
        assertEquals("Unconfirmed · 0123456789ab…", entry.headline())
        assertEquals(
            "To fedcba987654…\nAttempts 2 · Queries 1 · Redeliveries 3\nLast error: receipt timeout",
            entry.details(),
        )
        assertEquals("In flight", SavedMessages.stateLabel("in_flight"))
    }

    @Test fun incomingLabelsShortenIdentifiersWithoutNeedingText() {
        val entry = IncomingEntry("0123456789abcdef", "fedcba9876543210")
        assertEquals("From fedcba987654…\nMessage 0123456789ab…", entry.headline())
        assertEquals("short", SavedMessages.shortId("short"))
    }

    @Test fun relayStorageIsDisplayedSeparatelyFromDelivery() {
        val stored = entry("unconfirmed").copy(mailboxResult = "stored")
        val retired = stored.copy(mailboxResult = "retired")
        assertEquals(stored.headline(), retired.headline())
        assertTrue(stored.details().contains("Relay accepted a stored copy"))
        assertTrue(retired.details().contains("Relay retired its copy"))
        assertTrue(stored.copy(mailboxResult = "").details().contains("Relay storage unconfirmed"))
    }

    @Test fun incomingEntriesSurfacePlainAfterSecureWarningOnlyWhenTrue() {
        val normal = IncomingEntry("0123456789abcdef", "fedcba9876543210")
        assertFalse(normal.headline().contains(SavedMessages.PLAIN_AFTER_SECURE_WARNING))
        assertEquals("hello", SavedMessages.formatIncomingBody("hello", plainAfterSecure = false))

        val downgraded = IncomingEntry("0123456789abcdef", "fedcba9876543210", plainAfterSecure = true)
        assertTrue(downgraded.headline().contains(SavedMessages.PLAIN_AFTER_SECURE_WARNING))
        assertEquals(
            "${SavedMessages.PLAIN_AFTER_SECURE_WARNING}\n\nhello",
            SavedMessages.formatIncomingBody("hello", plainAfterSecure = true),
        )

        val entries = JSONArray()
            .put(JSONObject.NULL)
            .put("bad")
            .put(JSONObject().put("message_id", "m1").put("source", "alice").put("plain_after_secure", true))
            .put(JSONObject().put("message_id", "m2").put("source", "bob").put("plain_after_secure", "true"))
            .put(JSONObject().put("message_id", "").put("source", "carol"))
        val parsed = SavedMessages.parseIncoming(entries)
        assertEquals(2, parsed.size)
        assertEquals("m1", parsed[0].id)
        assertTrue(parsed[0].plainAfterSecure)
        assertEquals("m2", parsed[1].id)
        assertFalse(parsed[1].plainAfterSecure)
    }

    @Test fun onlyAnIdTwoSendersUsedNeedsTheSender() {
        val entries = listOf(
            IncomingEntry("shared", "a".repeat(64)),
            IncomingEntry("shared", "b".repeat(64)),
            IncomingEntry("alone", "a".repeat(64)),
        )
        assertEquals(setOf("shared"), SavedMessages.sharedIds(entries))
        assertEquals(emptySet<String>(), SavedMessages.sharedIds(entries.drop(1)))
    }
}
