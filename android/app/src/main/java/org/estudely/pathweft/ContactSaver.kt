package org.estudely.pathweft

import org.json.JSONObject

/** One local pairing record that still needs saving by the app before `pair_saved`. */
internal data class ContactSaveRow(
    val publicKey: String,
    val name: String?,
    val contactSaved: Boolean,
    /** True only for a name the owner typed or confirmed; a claimed name fills an empty name only. */
    val explicit: Boolean = false,
) {
    override fun toString(): String = "ContactSaveRow(contactSaved=$contactSaved, redacted)"

    companion object {
        fun from(status: PairStatus): List<ContactSaveRow> =
            (status.finishing.map { ContactSaveRow(it.publicKey, it.name, it.contactSaved) } +
                status.completed.map { ContactSaveRow(it.publicKey, it.name, it.contactSaved) } +
                status.oneSided.map { ContactSaveRow(it.publicKey, it.name, it.contactSaved) })
                .filter { it.publicKey.isNotEmpty() && !it.contactSaved }

        fun fromEvent(key: String, details: JSONObject): ContactSaveRow = ContactSaveRow(
            publicKey = key,
            name = details.optString("name").takeIf { it.isNotBlank() },
            contactSaved = false,
        )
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
        // Fresh service rows carry the claimed name; they add an unqueued row or fill a missing name.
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
    fun save(publicKey: String, name: String?, explicit: Boolean = false): Boolean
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
        // One attempt per key, keeping the first non-empty name and any explicit choice.
        val byKey = LinkedHashMap<String, Pair<String?, Boolean>>()
        for (row in pending) {
            val old = byKey[row.publicKey]
            byKey[row.publicKey] = if (old == null) {
                row.name to row.explicit
            } else {
                val name = if (!old.first.isNullOrEmpty()) old.first else row.name
                name to (old.second || row.explicit)
            }
        }
        var saved = 0
        var acknowledged = 0
        var failed = 0
        for ((key, choice) in byKey) {
            val (name, explicit) = choice
            val savedOk = runCatching { store.save(key, name, explicit) }.getOrDefault(false)
            if (!savedOk) { failed++; continue }
            saved++
            val ackOk = runCatching { store.acknowledge(key) }.getOrDefault(false)
            if (ackOk) acknowledged++ else failed++
        }
        return SaveOutcome(byKey.size, saved, acknowledged, failed)
    }

    /** Phone B after Confirm & add, or a completed row: save one key and then acknowledge it. */
    fun saveOne(publicKey: String, name: String?, explicit: Boolean = false): SaveOutcome {
        if (publicKey.isEmpty()) return SaveOutcome(0, 0, 0, 0)
        val row = ContactSaveRow(publicKey, name, contactSaved = false, explicit = explicit)
        return savePending(listOf(row))
    }
}
