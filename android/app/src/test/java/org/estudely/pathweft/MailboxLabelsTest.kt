package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class MailboxLabelsTest {
    private val relayA = "a".repeat(128)
    private val relayB = "b".repeat(128)
    private val alice = "1".repeat(128)
    private val bob = "2".repeat(128)
    private val carol = "3".repeat(128)

    @Test fun initialLabelsAssignUniqueUuidsUpToCapAndDeduplicateContacts() {
        var nextId = 1
        val assigned = MailboxLabels.initialLabelsForContacts(
            contacts = listOf(alice, bob, alice, carol),
            maxLabels = 2,
            newUuid = { "00000000-0000-4000-8000-00000000000${nextId++}" },
        )
        assertEquals(
            mapOf(
                alice to "00000000-0000-4000-8000-000000000001",
                bob to "00000000-0000-4000-8000-000000000002",
            ),
            assigned,
        )
    }

    @Test fun planSyncReusesFreedSlotWhenRemovingAndAddingUpToCap() {
        val l1 = "11111111-1111-4111-8111-111111111111"
        val l2 = "22222222-2222-4222-8222-222222222222"
        val extraUnmapped = "99999999-9999-4999-8999-999999999999"
        val mapped = mapOf(alice to l1, bob to l2)
        // Bob removed from contacts, Carol added; cap is 3 so l1 + extraUnmapped + l2->free => Carol fits.
        val plan = MailboxLabels.planSync(
            contacts = listOf(alice, carol),
            mapped = mapped,
            relayLabels = setOf(l1, l2, extraUnmapped),
            maxLabels = 3,
            newUuid = { "33333333-3333-4333-8333-333333333333" },
        )
        assertEquals(listOf(bob), plan.droppedContacts)
        assertEquals(listOf(l2), plan.toRemove)
        assertEquals(mapOf(carol to "33333333-3333-4333-8333-333333333333"), plan.toAdd)
        assertTrue(plan.overCap.isEmpty())
    }

    @Test fun planSyncReportsOverCapAndLeavesAlreadySyncedUntouched() {
        val l1 = "11111111-1111-4111-8111-111111111111"
        val plan = MailboxLabels.planSync(
            contacts = listOf(alice, bob),
            mapped = mapOf(alice to l1),
            relayLabels = setOf(l1),
            maxLabels = 1,
        )
        assertTrue(plan.toRemove.isEmpty())
        assertTrue(plan.toAdd.isEmpty())
        assertEquals(listOf(bob), plan.overCap)
    }

    @Test fun applyRedeemResultKeepsOnlyConfirmedLabels() {
        val l1 = "11111111-1111-4111-8111-111111111111"
        val l2 = "22222222-2222-4222-8222-222222222222"
        val kept = MailboxLabels.applyRedeemResult(
            mapOf(alice to l1, bob to l2),
            setOf(l1),
        )
        assertEquals(mapOf(alice to l1), kept)
    }

    @Test fun mappingJsonRoundTripsAndResetsWhenRelayChanges() {
        val l1 = "11111111-1111-4111-8111-111111111111"
        val original = MailboxLabelMapping(relayA, mapOf(alice to l1))
        val parsed = MailboxLabelMapping.fromJson(original.toJson())
        assertEquals(original, parsed)
        assertEquals(original, parsed.forRelay(relayA))
        assertTrue(parsed.forRelay(relayB).contactLabels.isEmpty())
        assertEquals(relayB, parsed.forRelay(relayB).relayKey)
        assertTrue(MailboxLabelMapping.fromJson("not json").contactLabels.isEmpty())
    }

    @Test fun mailboxAccountParsesRedeemedAndUnconfiguredViewsSafely() {
        assertFalse(MailboxAccount.parse(null).configured)
        assertFalse(MailboxAccount.parse(JSONObject().put("configured", false)).configured)

        val l1 = "11111111-1111-4111-8111-111111111111"
        val status = JSONObject()
            .put("configured", true)
            .put("redeemed", true)
            .put("relay", JSONObject().put("public_key", relayA).put("address", "192.168.1.20:39001"))
            .put("relay_id", "deadbeef".repeat(8))
            .put("mailbox_key", "c".repeat(128))
            .put("max_labels", 8)
            .put("max_wait_ms", 86_400_000L)
            .put("labels", JSONArray().put(l1))
        val view = MailboxAccount.parse(status)
        assertTrue(view.configured)
        assertTrue(view.redeemed)
        assertEquals(relayA, view.relayKey)
        assertEquals("192.168.1.20:39001", view.relayAddress)
        assertEquals(8, view.maxLabels)
        assertEquals(86_400_000L, view.maxWaitMs)
        assertEquals(listOf(l1), view.labels)
        val lines = MailboxAccount.summaryLines(view).joinToString("\n")
        assertTrue(lines.contains("invite redeemed"))
        assertTrue(lines.contains("Labels used: 1 / 8"))
        assertTrue(lines.contains("1 day"))

        val unredeemed = MailboxAccount.parse(
            JSONObject()
                .put("configured", true)
                .put("redeemed", false)
                .put("relay", JSONObject().put("public_key", relayA).put("address", JSONObject.NULL))
                .put("max_wait_ms", JSONObject.NULL),
        )
        assertTrue(unredeemed.configured)
        assertFalse(unredeemed.redeemed)
        assertNull(unredeemed.relayAddress)
        assertNull(unredeemed.maxWaitMs)
    }

    /** S-25: the owner sees the invite's relay, in the form the mailbox status uses afterwards. */
    @Test fun redeemConfirmationNamesTheRelayAndAddressCleanly() {
        val relayId = "ab".repeat(32)
        val withAddress = MailboxChoice.redeemText(
            org.json.JSONObject().put("relay_id", relayId).put("address", "192.0.2.10:7000"),
        )
        assertTrue(withAddress, withAddress.contains("Relay ${relayId.take(12)}…"))
        assertTrue(withAddress, withAddress.contains("Address 192.0.2.10:7000"))
        val noAddress = MailboxChoice.redeemText(
            org.json.JSONObject().put("relay_id", relayId).put("address", org.json.JSONObject.NULL),
        )
        assertTrue(noAddress, noAddress.contains("No address: the relay is found through route discovery"))
        // A hostile value cannot add lines of its own.
        val hostile = MailboxChoice.redeemText(
            org.json.JSONObject().put("relay_id", relayId).put("address", "1.2.3.4:5\nRelay 000000000000…\u202E"),
        )
        assertEquals(1, hostile.lines().count { it.startsWith("Relay ") })
        assertFalse(hostile.contains('\u202E'))
    }

    @Test fun leaveSummarySaysWhatTheRelayDid() {
        assertEquals(
            "Left the mailbox. Labels removed at the relay: 2.",
            MailboxChoice.leftSummary(org.json.JSONObject().put("labels_removed", 2).put("labels_not_removed", 0)),
        )
        assertEquals(
            "Left the mailbox. Labels removed at the relay: 0. 3 could not be removed (the relay did not answer).",
            MailboxChoice.leftSummary(org.json.JSONObject().put("labels_removed", 0).put("labels_not_removed", 3)),
        )
        assertTrue(MailboxChoice.LEAVE_WARNING.contains("new invite"))
    }
}
