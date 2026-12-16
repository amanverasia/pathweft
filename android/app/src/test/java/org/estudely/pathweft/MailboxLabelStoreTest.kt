package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

/** The contact-to-label map lives in the node; this covers reading it and the one-off hand-over. */
class MailboxLabelStoreTest {
    private val relayA = "a".repeat(128)
    private val relayB = "b".repeat(128)
    private val keyAlice = "1".repeat(128)
    private val keyBob = "2".repeat(128)
    private val keyGone = "3".repeat(128)
    private val idAlice = "a1".repeat(32)
    private val idBob = "b2".repeat(32)
    private val l1 = "00000000-0000-4000-8000-000000000001"
    private val l2 = "00000000-0000-4000-8000-000000000002"
    private val keyToId = mapOf(keyAlice to idAlice, keyBob to idBob)

    private fun legacy(relay: String, vararg pairs: Pair<String, String>) =
        MailboxLabelMapping(relay, mapOf(*pairs)).toJson()

    @Test fun nodeMapAndPendingListAreReadAndOddEntriesAreSkipped() {
        val result = JSONObject()
            .put("contact_labels", JSONArray()
                .put(JSONObject().put("contact", idAlice).put("label", l1))
                .put(JSONObject().put("contact", "").put("label", l2))
                .put("junk"))
            .put("pending_removals", JSONArray().put(l2).put(""))
        assertEquals(mapOf(idAlice to l1), MailboxLabelStore.parseNodeMap(result))
        assertEquals(listOf(l2), MailboxLabelStore.parsePending(result))
        assertTrue(MailboxLabelStore.parseNodeMap(null).isEmpty())
        assertTrue(MailboxLabelStore.parsePending(JSONObject()).isEmpty())
    }

    @Test fun screensGetTheMapByContactKeyForKnownContactsOnly() {
        val byKey = MailboxLabelStore.byKey(mapOf(idAlice to l1, "ff".repeat(32) to l2), keyToId)
        assertEquals(mapOf(keyAlice to l1), byKey)
    }

    @Test fun entriesAreSentToTheNodeAsContactAndLabelObjects() {
        val array = MailboxLabelStore.entriesJson(mapOf(idAlice to l1))
        assertEquals(1, array.length())
        assertEquals(idAlice, array.getJSONObject(0).getString("contact"))
        assertEquals(l1, array.getJSONObject(0).getString("label"))
    }

    @Test fun nothingSavedMeansNothingToDo() {
        assertEquals(MailboxLabelStore.HandOver.None, MailboxLabelStore.handOver(null, relayA, keyToId))
        assertEquals(MailboxLabelStore.HandOver.None, MailboxLabelStore.handOver("  ", relayA, keyToId))
    }

    @Test fun theSavedMapWaitsUntilAnAccountIsActive() {
        val raw = legacy(relayA, keyAlice to l1)
        assertEquals(MailboxLabelStore.HandOver.Wait, MailboxLabelStore.handOver(raw, null, keyToId))
        assertEquals(MailboxLabelStore.HandOver.Wait, MailboxLabelStore.handOver(raw, "", keyToId))
    }

    @Test fun aMapFromAnotherRelayOrOfUnknownContactsIsDiscarded() {
        assertEquals(MailboxLabelStore.HandOver.Discard,
            MailboxLabelStore.handOver(legacy(relayA, keyAlice to l1), relayB, keyToId))
        assertEquals(MailboxLabelStore.HandOver.Discard,
            MailboxLabelStore.handOver(legacy(relayA, keyGone to l1), relayA, keyToId))
        assertEquals(MailboxLabelStore.HandOver.Discard,
            MailboxLabelStore.handOver("not json", relayA, keyToId))
    }

    @Test fun theMapOfTheActiveRelayIsHandedOverByNodeIdDroppingFormerContacts() {
        val raw = legacy(relayA, keyAlice to l1, keyBob to l2, keyGone to "00000000-0000-4000-8000-000000000003")
        val plan = MailboxLabelStore.handOver(raw, relayA, keyToId)
        assertEquals(MailboxLabelStore.HandOver.Send(mapOf(idAlice to l1, idBob to l2)), plan)
    }
}
