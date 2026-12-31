package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** Names from scanned codes, requests and links, kept whichever way a pairing finishes. */
class ScannerNameTest {
    private val scannerKey = "a".repeat(128)
    private val showerKey = "b".repeat(128)
    private val code = "48213 90577 16342 70951 38826 05417"

    private class PolicyStore(
        val contacts: MutableList<String> = mutableListOf(),
        val names: MutableMap<String, String> = mutableMapOf(),
        val ownName: String? = "Maya",
    ) : PairContactStore {
        val savedNames = mutableListOf<String?>()
        override fun save(publicKey: String, name: String?, explicit: Boolean): Boolean {
            if (publicKey !in contacts) contacts += publicKey
            val existing = names[publicKey]?.takeIf { it.isNotBlank() }
            if (!name.isNullOrBlank() && (explicit || existing == null)) {
                val safe = PairNames.safeNameToSave(name, publicKey, contacts, names, ownName)
                if (safe != null) names[publicKey] = safe
            }
            savedNames += name
            return true
        }
        override fun acknowledge(publicKey: String): Boolean = true
    }

    private fun row(publicKey: String, name: String?, saved: Boolean = false) = JSONObject()
        .put("state", "completed").put("invite_id", "1".repeat(64))
        .put("public_key", publicKey).put("contact", "c".repeat(64))
        .put("name", name ?: JSONObject.NULL).put("code", code)
        .put("contact_saved", saved).put("also_internet", false)
        .put("req_hash_count", 1).put("expires_in_ms", 86400000L)

    private fun status(vararg rows: JSONObject) = PairStatus.parse(JSONObject()
        .put("refresh", false).put("incoming", JSONObject.NULL).put("outgoing", JSONObject.NULL)
        .put("completed", JSONArray().apply { rows.forEach(::put) })
        .put("finishing", JSONArray()).put("one_sided", JSONArray())
        .put("finishing_internet", JSONArray()).put("saved_names", JSONArray()))

    @Test fun aScannerKeepsTheNameFromTheScannedCodeInBackgroundSave() {
        val status = status(row(scannerKey, "Sam"))
        val rows = ContactSaveRow.from(status)
        assertEquals(listOf(scannerKey), rows.map { it.publicKey })
        assertEquals("Sam", rows.single().name)
        assertFalse(rows.single().explicit)
        val store = PolicyStore()
        val outcome = PairContactSaver(store).savePending(rows)
        assertTrue(outcome.ok)
        assertEquals(listOf(scannerKey), store.contacts)
        assertEquals("Sam", store.names[scannerKey])
    }

    @Test fun bBothPhonesScanningEachOtherKeepBothNamesFromCodeAndRequest() {
        // Scanner side: the card code carries Sam. Shower side: the request carries Ravi.
        val scanner = PolicyStore()
        PairContactSaver(scanner).savePending(ContactSaveRow.from(status(row(scannerKey, "Sam"))))
        assertEquals("Sam", scanner.names[scannerKey])
        val finishing = PairStatus.parse(JSONObject()
            .put("finishing", JSONArray().put(JSONObject().put("public_key", showerKey).put("name", "Ravi")
                .put("contact_saved", false))))
        val shower = PolicyStore()
        PairContactSaver(shower).savePending(ContactSaveRow.from(finishing))
        assertEquals("Ravi", shower.names[showerKey])
        // Request approval falls back to the claimed request name; a typed name is an explicit choice.
        assertEquals("Ravi" to false, PairNames.incomingSavingName(null, " Ravi "))
        assertEquals("Ravi" to true, PairNames.incomingSavingName(" Ravi ", "Someone"))
        assertEquals(null to false, PairNames.incomingSavingName("", " "))
    }

    @Test fun cInternetOnOrOffStillKeepsTheClaimedName() {
        for (alsoInternet in listOf(true, false)) {
            val json = row(scannerKey, "Sam").put("also_internet", alsoInternet)
            val rows = ContactSaveRow.from(status(json))
            assertEquals("Sam", rows.single().name)
            val store = PolicyStore()
            PairContactSaver(store).savePending(rows)
            assertEquals("Sam", store.names[scannerKey])
        }
    }

    @Test fun dNoNameIsSavedEmptyAndALaterRepeatScanFillsItWithoutOverwritingAnOwnName() {
        val empty = PolicyStore()
        PairContactSaver(empty).savePending(ContactSaveRow.from(status(row(scannerKey, ""))))
        assertEquals(listOf(scannerKey), empty.contacts)
        assertTrue(empty.names.isEmpty())
        // A repeat scan with the newly set name fills the saved contact that had no name.
        PairContactSaver(empty).savePending(ContactSaveRow.from(status(row(scannerKey, "Sam"))))
        assertEquals("Sam", empty.names[scannerKey])
        // The owner's own saved name is never overwritten by a later claim.
        val owner = PolicyStore(contacts = mutableListOf(scannerKey), names = mutableMapOf(scannerKey to "My Sam"))
        PairContactSaver(owner).savePending(ContactSaveRow.from(status(row(scannerKey, "Sam"))))
        assertEquals("My Sam", owner.names[scannerKey])
        // A name typed by the owner on the approval sheet may replace it.
        PairContactSaver(owner).saveOne(scannerKey, "Sam", explicit = true)
        assertEquals("Sam", owner.names[scannerKey])
    }

    @Test fun eRescanAfterDeleteOrLostNameSavesTheNameAgain() {
        // Lost name: contact still saved, name missing.
        val lost = PolicyStore(contacts = mutableListOf(scannerKey), names = mutableMapOf())
        PairContactSaver(lost).savePending(ContactSaveRow.from(status(row(scannerKey, "Sam"))))
        assertEquals("Sam", lost.names[scannerKey])
        // Deleted and added again by scanning: the key and name both come back.
        val again = PolicyStore()
        PairContactSaver(again).savePending(ContactSaveRow.from(status(row(scannerKey, "Sam"))))
        assertEquals(listOf(scannerKey), again.contacts)
        assertEquals("Sam", again.names[scannerKey])
    }

    @Test fun fBackgroundEventAndStatusBothCarryTheName() {
        val event = JSONObject().put("public_key", scannerKey).put("contact", "c".repeat(64))
            .put("name", "Sam").put("also_internet", true).put("role", "a").put("kind", "local")
        val fromEvent = ContactSaveRow.fromEvent(scannerKey, event)
        assertEquals("Sam", fromEvent.name)
        assertFalse(fromEvent.explicit)
        val eventStore = PolicyStore()
        PairContactSaver(eventStore).savePending(listOf(fromEvent))
        assertEquals("Sam", eventStore.names[scannerKey])
        // A service status row saved while no screen was open also carries its name.
        val statusStore = PolicyStore()
        PairContactSaver(statusStore).savePending(ContactSaveRow.from(status(row(scannerKey, "Sam"))))
        assertEquals("Sam", statusStore.names[scannerKey])
    }

    @Test fun legacySavedNameFromNodeFillsAnUnnamedContactOnly() {
        val status = PairStatus.parse(JSONObject().put("saved_names", JSONArray().put(JSONObject()
            .put("public_key", scannerKey).put("name", "Sam"))))
        assertEquals(listOf(PairSavedName(scannerKey, "Sam")), status.savedNames)
        val store = PolicyStore(contacts = mutableListOf(scannerKey))
        val claim = status.savedNames.single().name
        val safe = PairNames.safeNameToSave(claim.orEmpty(), scannerKey, store.contacts, store.names, store.ownName)
        assertEquals("Sam", safe)
        // A contact that already has an owner-given name is left alone.
        val named = PolicyStore(contacts = mutableListOf(scannerKey), names = mutableMapOf(scannerKey to "My Sam"))
        val keep = PairNames.safeNameToSave(claim.orEmpty(), scannerKey, named.contacts, named.names, named.ownName)
        assertEquals("Sam", keep)
        assertTrue(named.names[scannerKey] == "My Sam") // caller only writes when no name exists
        assertNull(PairNames.safeNameToSave("", scannerKey, named.contacts, named.names, named.ownName))
    }
}
