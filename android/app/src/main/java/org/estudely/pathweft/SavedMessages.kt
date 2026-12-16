package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject

/** Platform-independent presentation and mutation rules for saved-message controls. */
data class OutgoingEntry(
    val id: String,
    val recipient: String,
    val state: String,
    val attempts: Int,
    val receiptQueries: Int,
    val redeliveries: Int,
    val lastError: String?,
    val mailboxResult: String? = null,
) {
    val canCancel: Boolean get() = state == "queued"
    val canForget: Boolean get() = state in terminalStates

    fun headline(): String = "${SavedMessages.stateLabel(state)} · ${SavedMessages.shortId(id)}"

    fun details(): String = buildString {
        append("To ${SavedMessages.shortId(recipient)}")
        append("\nAttempts $attempts · Queries $receiptQueries · Redeliveries $redeliveries")
        mailboxResult?.let {
            append(when (it) {
                "stored" -> "\nRelay accepted a stored copy"
                "retired" -> "\nRelay retired its copy"
                else -> "\nRelay storage unconfirmed"
            })
        }
        lastError?.takeIf { it.isNotBlank() }?.let {
            append("\nLast error: ${it.replace('_', ' ')}")
        }
    }

    private companion object {
        val terminalStates = setOf("delivered", "unconfirmed", "expired", "cancelled")
    }
}

data class IncomingEntry(
    val id: String,
    val source: String,
    val plainAfterSecure: Boolean = false,
    /** The node's own record: the message arrived on a restart session that was not yet confirmed. */
    val unconfirmed: Boolean = false,
) {
    fun headline(): String = (listOf("From ${SavedMessages.shortId(source)}\nMessage ${SavedMessages.shortId(id)}") +
        SavedMessages.markers(plainAfterSecure, unconfirmed)).joinToString("\n")
}

/**
 * The ordinary messages found in an `outbox` listing, in node order. Entries the node queues for itself
 * (forward-secrecy `hello` key offers, `reset` recovery) and entries of an unknown kind are not here:
 * they are neither listed nor counted, and [hidden] only records how many there were.
 */
data class OutgoingList(val entries: List<OutgoingEntry>, val hidden: Int = 0, val malformed: Int = 0) {
    /** Messages the person queued, whatever their state. */
    val count: Int get() = entries.size

    /** Messages still waiting to be delivered (queued or in flight). */
    val pending: Int get() = entries.count { it.state == "queued" || it.state == "in_flight" }
}

object SavedMessages {
    /**
     * Only an absent `kind` (an older node) or `"message"` marks an entry the person queued. Anything else,
     * including `null`, a number or a kind this app has never heard of, is hidden: showing a key offer as a
     * cancellable message is worse than hiding a message of a future kind.
     */
    fun isMessage(entry: JSONObject): Boolean = !entry.has("kind") || entry.opt("kind") == "message"

    /** Parses an `outbox` listing's `entries`. Never throws: a hidden entry is not read beyond its kind. */
    fun parseOutgoing(entries: JSONArray?): OutgoingList {
        val shown = ArrayList<OutgoingEntry>()
        var hidden = 0
        var malformed = 0
        for (index in 0 until (entries?.length() ?: 0)) {
            val json = entries?.optJSONObject(index)
            if (json == null) { malformed++; continue }
            if (!isMessage(json)) { hidden++; continue }
            val entry = outgoingEntry(json)
            if (entry == null) malformed++ else shown.add(entry)
        }
        return OutgoingList(shown, hidden, malformed)
    }

    private fun outgoingEntry(json: JSONObject): OutgoingEntry? {
        val id = text(json, "message_id")
        val recipient = text(json, "recipient")
        val state = text(json, "state")
        if (id == null || recipient == null || state == null) return null
        return OutgoingEntry(
            id = id,
            recipient = recipient,
            state = state,
            attempts = json.optInt("attempts"),
            receiptQueries = json.optInt("receipt_queries"),
            redeliveries = json.optInt("redeliveries"),
            lastError = recoveryError(json),
            mailboxResult = json.optJSONObject("mailbox")?.optString("relay_result", ""),
        )
    }

    /** A non-empty string field, or null when it is absent, JSON null or empty. */
    private fun text(json: JSONObject, key: String): String? =
        if (json.isNull(key)) null else json.optString(key, "").takeIf { it.isNotEmpty() }

    private fun recoveryError(json: JSONObject): String? = listOf(
        "last_error", "last_query_error", "last_redelivery_error",
    ).map { json.optString(it, "") }
        .filter { it.isNotBlank() && it != "null" }
        .joinToString(", ")
        .takeIf { it.isNotEmpty() }

    fun shortId(value: String): String = if (value.length > 12) "${value.take(12)}…" else value

    const val PLAIN_AFTER_SECURE_WARNING = "Warning: sent without forward secrecy after a secure session"

    /**
     * The message ids that two senders used (S-21). Only these need the sender named on read and
     * forget; every other request stays as before, so it also works with an older native library.
     */
    fun sharedIds(entries: List<IncomingEntry>): Set<String> =
        entries.groupingBy { it.id }.eachCount().filterValues { it > 1 }.keys

    /** The `unconfirmed` flag is read from each row (the node keeps it with the saved message, E-1). */
    fun parseIncoming(entries: JSONArray?): List<IncomingEntry> {
        val shown = ArrayList<IncomingEntry>()
        for (index in 0 until (entries?.length() ?: 0)) {
            val json = entries?.optJSONObject(index) ?: continue
            val id = text(json, "message_id") ?: continue
            val source = text(json, "source") ?: continue
            shown.add(IncomingEntry(id, source, json.opt("plain_after_secure") == true,
                json.opt("unconfirmed") == true))
        }
        return shown
    }

    /** The lines shown above a received message, most serious first. */
    fun markers(plainAfterSecure: Boolean, unconfirmed: Boolean): List<String> = listOfNotNull(
        PLAIN_AFTER_SECURE_WARNING.takeIf { plainAfterSecure },
        RestartWording.UNCONFIRMED_MARKER.takeIf { unconfirmed },
    )

    fun formatIncomingBody(text: String, plainAfterSecure: Boolean, unconfirmed: Boolean = false): String =
        (markers(plainAfterSecure, unconfirmed).joinToString("\n").takeIf { it.isNotEmpty() }?.let { "$it\n\n" } ?: "") + text

    fun stateLabel(state: String): String = state.replace('_', ' ')
        .replaceFirstChar { if (it.isLowerCase()) it.titlecase() else it.toString() }
}
