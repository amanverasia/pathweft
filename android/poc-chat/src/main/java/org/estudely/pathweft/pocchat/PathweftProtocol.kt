package org.estudely.pathweft.pocchat

import org.json.JSONArray
import org.json.JSONObject

sealed class PathweftResult<out T> {
    data class Ok<T>(val value: T) : PathweftResult<T>()
    data class Err(val message: String) : PathweftResult<Nothing>()
}

enum class AccessStatus {
    NONE,
    PENDING,
    APPROVED,
}

data class InboxItem(
    val messageId: String,
    val source: String,
    val receivedAtMs: Long,
    val channel: String?,
    val plainAfterSecure: Boolean,
)

data class InboxMessage(
    val messageId: String,
    val source: String,
    val receivedAtMs: Long,
    val text: String,
    val channel: String?,
    val plainAfterSecure: Boolean,
)

data class SendReceipt(
    val messageId: String,
    val recipient: String,
    val receiptId: String,
)

interface PathweftTransport {
    fun call(method: String, fields: Map<String, String> = emptyMap()): String?
}

object PathweftProtocol {
    const val MAX_MESSAGE_UTF8_BYTES = 512
    private val nodeIdPattern = Regex("[0-9a-f]{64}")
    private val uuidPattern = Regex("[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}")

    fun isValidNodeId(id: String): Boolean = nodeIdPattern.matches(id)

    fun isValidUuid(id: String): Boolean = uuidPattern.matches(id)

    fun validateOutgoingMessage(message: String): String? = when {
        message.isEmpty() -> "Message cannot be empty"
        message.toByteArray(Charsets.UTF_8).size > MAX_MESSAGE_UTF8_BYTES ->
            "Message exceeds $MAX_MESSAGE_UTF8_BYTES UTF-8 bytes"
        else -> null
    }

    private fun unwrap(raw: String?): PathweftResult<JSONObject> {
        if (raw.isNullOrBlank()) return PathweftResult.Err("Pathweft did not answer")
        val envelope = try {
            JSONObject(raw)
        } catch (_: Exception) {
            return PathweftResult.Err("Invalid response from Pathweft")
        }
        if (!envelope.optBoolean("ok")) {
            val error = nonEmptyString(envelope, "error") ?: "Pathweft request failed"
            return PathweftResult.Err(error)
        }
        val result = envelope.optJSONObject("result")
            ?: return PathweftResult.Err("Missing result from Pathweft")
        return PathweftResult.Ok(result)
    }

    private fun nonEmptyString(obj: JSONObject, key: String): String? {
        if (obj.isNull(key)) return null
        return (obj.opt(key) as? String)?.takeIf { it.isNotEmpty() }
    }

    private fun nullableString(obj: JSONObject, key: String): String? {
        if (obj.isNull(key)) return null
        return obj.opt(key) as? String
    }

    private fun nonNegativeLong(obj: JSONObject, key: String): Long? {
        if (!obj.has(key) || obj.isNull(key)) return null
        val value = obj.opt(key) as? Number ?: return null
        val longValue = value.toLong()
        return longValue.takeIf { it >= 0L }
    }

    fun parseStatus(raw: String?): PathweftResult<AccessStatus> = when (val res = unwrap(raw)) {
        is PathweftResult.Err -> res
        is PathweftResult.Ok -> when (nonEmptyString(res.value, "status")) {
            "none" -> PathweftResult.Ok(AccessStatus.NONE)
            "pending" -> PathweftResult.Ok(AccessStatus.PENDING)
            "approved" -> PathweftResult.Ok(AccessStatus.APPROVED)
            else -> PathweftResult.Err("Unknown access status from Pathweft")
        }
    }

    fun parseContacts(raw: String?): PathweftResult<List<String>> {
        return when (val res = unwrap(raw)) {
            is PathweftResult.Err -> res
            is PathweftResult.Ok -> {
                val array = res.value.optJSONArray("contacts")
                    ?: return PathweftResult.Err("Missing contacts list from Pathweft")
                val contacts = ArrayList<String>(array.length())
                for (i in 0 until array.length()) {
                    val id = array.opt(i) as? String
                    if (id == null || !isValidNodeId(id)) {
                        return PathweftResult.Err("Invalid contact ID from Pathweft")
                    }
                    contacts.add(id)
                }
                PathweftResult.Ok(contacts)
            }
        }
    }

    fun parseSend(raw: String?): PathweftResult<SendReceipt> = when (val res = unwrap(raw)) {
        is PathweftResult.Err -> res
        is PathweftResult.Ok -> {
            val messageId = nonEmptyString(res.value, "message_id")
            val recipient = nonEmptyString(res.value, "recipient")
            val receiptId = nonEmptyString(res.value, "receipt_id")
            if (messageId == null || recipient == null || receiptId == null) {
                PathweftResult.Err("Incomplete delivery confirmation from Pathweft")
            } else {
                PathweftResult.Ok(SendReceipt(messageId, recipient, receiptId))
            }
        }
    }

    fun parseInbox(raw: String?): PathweftResult<List<InboxItem>> {
        return when (val res = unwrap(raw)) {
            is PathweftResult.Err -> res
            is PathweftResult.Ok -> {
                val entries = res.value.optJSONArray("entries")
                    ?: return PathweftResult.Err("Missing inbox entries from Pathweft")
                val items = ArrayList<InboxItem>(entries.length())
                for (i in 0 until entries.length()) {
                    val entry = entries.optJSONObject(i)
                        ?: return PathweftResult.Err("Invalid inbox entry from Pathweft")
                    val id = nonEmptyString(entry, "message_id")
                    val source = nonEmptyString(entry, "source")
                    val receivedAt = nonNegativeLong(entry, "received_at_ms")
                    if (id == null || source == null || receivedAt == null) {
                        return PathweftResult.Err("Incomplete inbox entry from Pathweft")
                    }
                    items.add(
                        InboxItem(
                            messageId = id,
                            source = source,
                            receivedAtMs = receivedAt,
                            channel = nonEmptyString(entry, "channel"),
                            plainAfterSecure = entry.optBoolean("plain_after_secure", false),
                        ),
                    )
                }
                PathweftResult.Ok(items)
            }
        }
    }

    fun parseInboxRead(raw: String?): PathweftResult<InboxMessage> = when (val res = unwrap(raw)) {
        is PathweftResult.Err -> res
        is PathweftResult.Ok -> {
            val obj = res.value
            val id = nonEmptyString(obj, "message_id")
            val source = nonEmptyString(obj, "source")
            val receivedAt = nonNegativeLong(obj, "received_at_ms")
            val text = nullableString(obj, "text")
            if (id == null || source == null || receivedAt == null || text == null) {
                PathweftResult.Err("Incomplete message body from Pathweft")
            } else {
                PathweftResult.Ok(
                    InboxMessage(
                        messageId = id,
                        source = source,
                        receivedAtMs = receivedAt,
                        text = text,
                        channel = nonEmptyString(obj, "channel"),
                        plainAfterSecure = obj.optBoolean("plain_after_secure", false),
                    ),
                )
            }
        }
    }

    fun parseForget(raw: String?): PathweftResult<String> {
        return when (val res = unwrap(raw)) {
            is PathweftResult.Err -> res
            is PathweftResult.Ok -> {
                val forgotten = nonEmptyString(res.value, "forgotten")
                    ?: return PathweftResult.Err("Missing forgotten message ID from Pathweft")
                PathweftResult.Ok(forgotten)
            }
        }
    }
}
