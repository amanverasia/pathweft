package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class ContactSaverTest {
    private class FakeStore : PairContactStore {
        val saved = LinkedHashMap<String, String?>()
        val acked = mutableListOf<String>()
        var failSave = false
        var failAck = false
        var saveCalls = 0

        override fun save(publicKey: String, name: String?, explicit: Boolean): Boolean {
            saveCalls++
            if (failSave) return false
            saved.putIfAbsent(publicKey, name)
            return true
        }

        override fun acknowledge(publicKey: String): Boolean {
            if (failAck) return false
            acked += publicKey
            return true
        }
    }

    private val key = "a".repeat(128)
    private val other = "b".repeat(128)

    @Test fun rowsComeFromFinishingCompletedAndOneSidedWhenNotSaved() {
        val status = PairStatus.parse(JSONObject()
            .put("finishing", JSONArray()
                .put(JSONObject().put("public_key", key).put("name", "Maya").put("contact_saved", false))
                .put(JSONObject().put("public_key", other).put("name", "Ravi").put("contact_saved", true)))
            .put("completed", JSONArray().put(JSONObject().put("public_key", "c".repeat(128)).put("name", "Sam")))
            .put("one_sided", JSONArray()
                .put(JSONObject().put("public_key", "d".repeat(128)).put("name", "Lee"))
                .put(JSONObject().put("public_key", "e".repeat(128)).put("name", "Uma").put("contact_saved", false))
                .put(JSONObject().put("public_key", "f".repeat(128)).put("name", "Nia").put("contact_saved", true))))
        val rows = ContactSaveRow.from(status)
        assertEquals(4, rows.size)
        assertTrue(rows.any { it.publicKey == key && !it.contactSaved })
        assertTrue(rows.any { it.publicKey == "c".repeat(128) && !it.contactSaved })
        assertTrue(rows.any { it.publicKey == "d".repeat(128) && !it.contactSaved })
        assertTrue(rows.any { it.publicKey == "e".repeat(128) && !it.contactSaved })
        assertFalse(rows.any { it.publicKey == other })
        assertFalse(rows.any { it.publicKey == "f".repeat(128) })
        // The claimed names travel with every row; toString stays redacted.
        assertFalse(rows.joinToString().contains("Maya"))
        assertFalse(rows.joinToString().contains(key.take(8)))
        assertEquals("Maya", rows.single { it.publicKey == key }.name)
        assertEquals("Sam", rows.single { it.publicKey == "c".repeat(128) }.name)
        assertEquals("Lee", rows.single { it.publicKey == "d".repeat(128) }.name)
    }

    @Test fun failedSaveNeverCallsPairSavedAndIsTriedAgainLater() {
        val store = FakeStore().apply { failSave = true }
        val saver = PairContactSaver(store)
        val rows = listOf(ContactSaveRow(key, "Maya", false))
        val first = saver.savePending(rows)
        assertEquals(0, first.saved)
        assertEquals(0, first.acknowledged)
        assertEquals(1, first.failed)
        assertTrue(store.acked.isEmpty())
        // The node still shows contact_saved:false, so the next pass tries again.
        store.failSave = false
        val second = saver.savePending(rows)
        assertTrue(second.ok)
        assertEquals(1, second.acknowledged)
        assertEquals(listOf(key), store.acked)
        assertEquals("Maya", store.saved[key])
    }

    @Test fun deathBetweenSaveAndAckRepeatsSafely() {
        val store = FakeStore().apply { failAck = true }
        val saver = PairContactSaver(store)
        val rows = listOf(ContactSaveRow(key, "Maya", false))
        val first = saver.savePending(rows)
        assertEquals(1, first.saved)
        assertEquals(0, first.acknowledged)
        assertEquals(1, first.failed)
        assertTrue("contact was saved before the crash", store.saved.containsKey(key))
        assertTrue(store.acked.isEmpty())
        // Next start: row is still contact_saved:false; save is idempotent and ack happens now.
        store.failAck = false
        val second = saver.savePending(rows)
        assertTrue(second.ok)
        assertEquals(1, second.acknowledged)
        assertEquals(2, store.saveCalls)
        assertEquals(listOf(key), store.acked)
        // A later pass with contact_saved:true does nothing.
        val done = saver.savePending(listOf(ContactSaveRow(key, "Maya", true)))
        assertEquals(0, done.rows)
        assertEquals(2, store.saveCalls)
    }

    @Test fun confirmAndAddSavesOneKeyAndAckAndIsIdempotent() {
        val store = FakeStore()
        val saver = PairContactSaver(store)
        val first = saver.saveOne(key, "Maya")
        assertTrue(first.ok)
        assertEquals(listOf(key), store.acked)
        val again = saver.saveOne(key, "Maya")
        assertTrue(again.ok)
        assertEquals(listOf(key, key), store.acked)
        assertEquals("Maya", store.saved[key])
        // Empty key is a no-op (no pair_saved call).
        val none = saver.saveOne("", "Maya")
        assertEquals(0, none.rows)
        assertEquals(2, store.acked.size)
    }

    @Test fun duplicateRowsForOneKeySaveOnceWithTheFirstNonEmptyName() {
        val store = FakeStore()
        val saver = PairContactSaver(store)
        val outcome = saver.savePending(listOf(
            ContactSaveRow(key, "", false),
            ContactSaveRow(key, "Maya", false),
            ContactSaveRow(key, "Other", false),
        ))
        assertEquals(1, outcome.saved)
        assertEquals(1, outcome.acknowledged)
        assertEquals(1, store.saveCalls)
        assertEquals("Maya", store.saved[key])
    }
}
