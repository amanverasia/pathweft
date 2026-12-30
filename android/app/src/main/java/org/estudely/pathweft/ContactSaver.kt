package org.estudely.pathweft

/** One local pairing record that still needs saving by the app before `pair_saved`. */
internal data class ContactSaveRow(
    val publicKey: String,
    val name: String?,
    val contactSaved: Boolean,
) {
    override fun toString(): String = "ContactSaveRow(contactSaved=$contactSaved, redacted)"

    companion object {
        fun from(status: PairStatus): List<ContactSaveRow> =
            (status.finishing.map { ContactSaveRow(it.publicKey, null, it.contactSaved) } +
                status.completed.map { ContactSaveRow(it.publicKey, null, it.contactSaved) } +
                status.oneSided.map { ContactSaveRow(it.publicKey, null, it.contactSaved) })
                .filter { it.publicKey.isNotEmpty() && !it.contactSaved }
    }
}

/** Rows still owed after a retry: only what the fresh pair_status still lists (deleted/blocked rows vanish). */
internal object PairSaveRetry {
    fun rowsToRetry(status: PairStatus, queued: List<ContactSaveRow>): List<ContactSaveRow> {
        val live = (status.finishing.map { it.publicKey } + status.completed.map { it.publicKey } +
            status.oneSided.map { it.publicKey } + status.finishingInternet.map { it.publicKey })
            .filter { it.isNotEmpty() }.toSet()
        val rows = LinkedHashMap<String, ContactSaveRow>()
        for (row in queued) if (row.publicKey in live && !row.contactSaved) rows[row.publicKey] = row
        // Fresh service rows carry no name; they only add a row not queued, or fill a missing name.
        for (row in ContactSaveRow.from(status)) {
            val queuedRow = rows[row.publicKey]
            if (queuedRow == null || queuedRow.name.isNullOrEmpty()) {
                rows[row.publicKey] = row.copy(name = queuedRow?.name ?: row.name)
            }
        }
        return rows.values.toList()
    }
}

/**
 * The app's own storage of a contact: its key in the saved settings and its name. Both writes must
 * be durable and safe to repeat before the node is told with `pair_saved`.
 */
internal interface PairContactStore {
    /** Save the key and name; false when the write failed. Must be idempotent. */
    fun save(publicKey: String, name: String?): Boolean
    /** Call `pair_saved {"public_key": ...}`; false when it did not answer ok. */
    fun acknowledge(publicKey: String): Boolean
}

internal data class SaveOutcome(val rows: Int, val saved: Int, val acknowledged: Int, val failed: Int) {
    val ok: Boolean get() = failed == 0
}

/**
 * Saves every finishing/completed row that still has `contact_saved:false`, then acknowledges it.
 * A failed save never calls `pair_saved`. If the app dies after saving and before acknowledging,
 * the row stays `contact_saved:false`, so the next pass saves again (idempotent) and acknowledges.
 */
internal class PairContactSaver(private val store: PairContactStore) {
    fun savePending(rows: List<ContactSaveRow>): SaveOutcome {
        val pending = rows.filter { !it.contactSaved && it.publicKey.isNotEmpty() }
        if (pending.isEmpty()) return SaveOutcome(0, 0, 0, 0)
        // One attempt per key, keeping the first non-empty name.
        val byKey = LinkedHashMap<String, String?>()
        for (row in pending) {
            if (row.publicKey !in byKey || byKey[row.publicKey].isNullOrEmpty()) byKey[row.publicKey] = row.name
        }
        var saved = 0
        var acknowledged = 0
        var failed = 0
        for ((key, name) in byKey) {
            val savedOk = runCatching { store.save(key, name) }.getOrDefault(false)
            if (!savedOk) { failed++; continue }
            saved++
            val ackOk = runCatching { store.acknowledge(key) }.getOrDefault(false)
            if (ackOk) acknowledged++ else failed++
        }
        return SaveOutcome(byKey.size, saved, acknowledged, failed)
    }

    /** Phone B after Confirm & add, or a completed row: save one key and then acknowledge it. */
    fun saveOne(publicKey: String, name: String?): SaveOutcome {
        if (publicKey.isEmpty()) return SaveOutcome(0, 0, 0, 0)
        val row = ContactSaveRow(publicKey, name, contactSaved = false)
        return savePending(listOf(row))
    }
}
