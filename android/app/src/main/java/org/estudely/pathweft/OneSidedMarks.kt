package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject

/** Contact node IDs and public keys (and pair completions) that prove traffic from exactly one key. */
internal data class ProvenTraffic(
    val contacts: Set<String> = emptySet(),
    val publicKeys: Set<String> = emptySet(),
) {
    val isEmpty: Boolean get() = contacts.isEmpty() && publicKeys.isEmpty()
    fun matches(publicKey: String, contact: String): Boolean =
        (publicKey.isNotEmpty() && publicKey in publicKeys) ||
            (contact.isNotEmpty() && contact in contacts)

    override fun toString(): String = "ProvenTraffic(contacts=${contacts.size}, publicKeys=${publicKeys.size})"
}

/**
 * Which events prove authenticated traffic from a contact. Uses only events NodeController already
 * receives; discovery or link-up alone is never enough.
 */
internal object OneSidedMarks {
    private fun nonEmpty(value: String?): String? = value?.takeIf { it.isNotEmpty() }
    private fun contact(id: String?) = setOfNotNull(nonEmpty(id))

    fun provenTraffic(event: JSONObject): ProvenTraffic {
        val details = event.optJSONObject("details") ?: return ProvenTraffic()
        return when (event.optString("event")) {
            // A received text: built-in chat or secure text carries the sender node ID.
            "text_received" -> ProvenTraffic(contacts = contact(details.optString("source")))
            // A receipt from them for one of our messages.
            "delivery_confirmed" -> ProvenTraffic(contacts = contact(details.optString("recipient")))
            // A secure link came up from their first flight (responder), or their restart was confirmed.
            "session_started" -> if (details.optString("role") == "responder")
                ProvenTraffic(contacts = contact(details.optString("contact"))) else ProvenTraffic()
            "session_restarted" -> ProvenTraffic(contacts = contact(details.optString("contact")))
            // A secure receipt request from them is authenticated traffic from that contact.
            "receipt_requested" -> if (details.optBoolean("secure", false))
                ProvenTraffic(contacts = contact(details.optString("requester"))) else ProvenTraffic()
            // Plain-after-secure text carries the sender contact, even for app-channel text.
            "plain_after_secure" -> ProvenTraffic(contacts = contact(details.optString("contact")))
            // Completing a new pairing is also proof; clear any old-card mark for that key.
            "pair_completed" -> ProvenTraffic(
                contacts = contact(details.optString("contact")),
                publicKeys = contact(details.optString("public_key")),
            )
            else -> ProvenTraffic()
        }
    }

    fun hasProvenTraffic(publicKey: String, contact: String, events: JSONArray?): Boolean {
        if (events == null) return false
        for (index in 0 until events.length()) {
            val event = events.optJSONObject(index) ?: continue
            if (provenTraffic(event).matches(publicKey, contact)) return true
        }
        return false
    }

    /** Mark a newly added old-card contact unless it already is a contact or already has proven traffic. */
    fun withMark(
        current: Map<String, String>,
        publicKey: String,
        contact: String,
        alreadyContact: Boolean,
        events: JSONArray?,
    ): Map<String, String> {
        if (publicKey.isEmpty() || alreadyContact) return current
        if (hasProvenTraffic(publicKey, contact, events)) return current
        return current + (publicKey to contact)
    }

    fun clearedBy(current: Map<String, String>, events: JSONArray?): Map<String, String> {
        if (current.isEmpty() || events == null) return current
        var next = current
        for (index in 0 until events.length()) {
            val event = events.optJSONObject(index) ?: continue
            val proven = provenTraffic(event)
            if (proven.isEmpty) continue
            next = next.filterNot { (key, contact) -> proven.matches(key, contact) }
        }
        return next
    }

    fun remove(current: Map<String, String>, publicKeys: Set<String> = emptySet(), contacts: Set<String> = emptySet()): Map<String, String> =
        current.filterNot { (key, contact) ->
            key in publicKeys || key in contacts || (contact.isNotEmpty() && contact in contacts)
        }

    /** Both sources give one and the same badge: an app mark from an old card, or native pair_status.one_sided. */
    fun isOneSided(
        publicKey: String?,
        contactId: String?,
        legacy: Map<String, String>,
        pairRows: List<OneSidedContact>,
    ): Boolean {
        val key = publicKey?.takeIf { it.isNotEmpty() }
        val id = contactId?.takeIf { it.isNotEmpty() }
        if (key != null && legacy.containsKey(key)) return true
        if (id != null && legacy.values.any { it == id }) return true
        return pairRows.any { row ->
            (key != null && row.publicKey == key) || (id != null && row.contact == id)
        }
    }

    /** Merge old-card marks into pair_status.one_sided rows for Add a person, without duplicates. */
    fun merge(
        legacy: Map<String, String>,
        pairRows: List<OneSidedContact>,
        names: Map<String, String>,
    ): List<OneSidedContact> {
        val out = LinkedHashMap<String, OneSidedContact>()
        fun present(key: String, contact: String) = out.values.any { row ->
            (key.isNotEmpty() && row.publicKey == key) || (contact.isNotEmpty() && row.contact == contact)
        }
        for (row in pairRows) {
            if (!present(row.publicKey, row.contact)) out[row.publicKey.ifEmpty { row.contact }] = row
        }
        for ((key, contact) in legacy.entries.sortedBy { it.key }) {
            if (present(key, contact)) continue
            out[key] = OneSidedContact(contact = contact.ifEmpty { key }, publicKey = key, name = names[key], since = 0)
        }
        return out.values.toList()
    }
}

/** Durable old-card marks in the app's own preferences; keys are public keys, values the contact node IDs. */
internal class LegacyOneSidedStore(private val store: KeyValueStore) {
    fun load(): Map<String, String> {
        val raw = store.getString(KEY, null)?.takeIf { it.isNotEmpty() } ?: return emptyMap()
        return try {
            val json = JSONObject(raw)
            val out = LinkedHashMap<String, String>()
            for (name in json.keys()) {
                val key = name.takeIf { it.isNotEmpty() } ?: continue
                val value = json.optString(name, "")
                out[key] = value
            }
            out
        } catch (_: Exception) { emptyMap() }
    }

    fun write(marks: Map<String, String>): Boolean =
        store.putString(KEY, JSONObject(marks as Map<*, *>).toString())

    fun add(publicKey: String, contact: String): Boolean {
        if (publicKey.isEmpty()) return false
        return write(load() + (publicKey to contact))
    }

    fun remove(publicKey: String? = null, contact: String? = null): Boolean {
        val current = load()
        val next = current.filterNot { (key, value) ->
            (publicKey != null && key == publicKey) ||
                (contact != null && (value == contact || key == contact))
        }
        if (next.size == current.size) return true
        return write(next)
    }

    companion object {
        const val KEY = "marks"
    }
}
