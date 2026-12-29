package org.estudely.pathweft.client

import org.json.JSONArray
import org.json.JSONObject

/**
 * Turns the provider's JSON result object into typed values. Unknown fields are ignored
 * everywhere (protocol rule 4), and a state or feature this library does not know is passed
 * through raw instead of failing. Only a missing or mistyped field the protocol promises is
 * an [PathweftError.Kind.INVALID_RESPONSE].
 */
internal object PathweftParsing {
    private fun bad(what: String): PathweftResult.Err =
        PathweftResult.Err(PathweftError(PathweftError.Kind.INVALID_RESPONSE, "Invalid response from Pathweft: $what"))

    fun isValidNodeId(id: String): Boolean = Regex("[0-9a-f]{64}").matches(id)

    fun isValidUuid(id: String): Boolean =
        Regex("[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}").matches(id)

    private fun string(obj: JSONObject, key: String): String? =
        if (obj.isNull(key)) null else obj.opt(key) as? String

    private fun nonEmpty(obj: JSONObject, key: String): String? = string(obj, key)?.takeIf { it.isNotEmpty() }

    private fun longOrNull(obj: JSONObject, key: String): Long? =
        if (obj.isNull(key)) null else (obj.opt(key) as? Number)?.toLong()

    private fun strings(array: JSONArray?): List<String> {
        if (array == null) return emptyList()
        return List(array.length()) { array.opt(it) as? String }.filterNotNull()
    }

    private fun nextStart(obj: JSONObject): Long? = longOrNull(obj, "next_start")?.takeIf { it >= 0 }

    fun status(result: JSONObject): PathweftResult<AccessStatusInfo> {
        val status = when (nonEmpty(result, "status")) {
            "none" -> AccessStatus.NONE
            "pending" -> AccessStatus.PENDING
            "approved" -> AccessStatus.APPROVED
            else -> return bad("missing status")
        }
        val version = if (result.has("protocol_version") && !result.isNull("protocol_version")) {
            (result.opt("protocol_version") as? Number)?.toInt() ?: return bad("protocol_version")
        } else {
            null
        }
        return PathweftResult.Ok(
            AccessStatusInfo(
                status = status,
                protocolVersion = version,
                protocolStatus = nonEmpty(result, "protocol_status"),
                features = strings(result.optJSONArray("features")).toSet(),
            ),
        )
    }

    fun contacts(result: JSONObject): PathweftResult<List<String>> {
        val array = result.optJSONArray("contacts") ?: return bad("missing contacts")
        val contacts = ArrayList<String>(array.length())
        for (i in 0 until array.length()) {
            val id = array.opt(i) as? String
            if (id == null || !isValidNodeId(id)) return bad("invalid contact id")
            contacts.add(id)
        }
        return PathweftResult.Ok(contacts)
    }

    fun sendReceipt(result: JSONObject): PathweftResult<SendReceipt> {
        val messageId = nonEmpty(result, "message_id") ?: return bad("missing message_id")
        val recipient = nonEmpty(result, "recipient") ?: return bad("missing recipient")
        val receiptId = nonEmpty(result, "receipt_id") ?: return bad("missing receipt_id")
        return PathweftResult.Ok(SendReceipt(messageId, recipient, receiptId, nonEmpty(result, "first_flight")))
    }

    fun outboxEntry(obj: JSONObject): PathweftResult<OutboxEntry> {
        val messageId = nonEmpty(obj, "message_id") ?: return bad("missing message_id")
        val recipient = nonEmpty(obj, "recipient") ?: return bad("missing recipient")
        val state = nonEmpty(obj, "state") ?: return bad("missing state")
        return PathweftResult.Ok(
            OutboxEntry(
                messageId = messageId,
                recipient = recipient,
                state = state,
                createdAtMs = longOrNull(obj, "created_at_ms") ?: 0L,
                expiresAtMs = longOrNull(obj, "expires_at_ms") ?: 0L,
                hops = (longOrNull(obj, "hops") ?: 0L).toInt(),
                attempts = (longOrNull(obj, "attempts") ?: 0L).toInt(),
                lastAttemptMs = longOrNull(obj, "last_attempt_ms"),
                lastError = string(obj, "last_error"),
                receiptId = string(obj, "receipt_id"),
                receiptQueries = (longOrNull(obj, "receipt_queries") ?: 0L).toInt(),
                lastQueryError = string(obj, "last_query_error"),
                redeliveries = (longOrNull(obj, "redeliveries") ?: 0L).toInt(),
                lastRedeliveryError = string(obj, "last_redelivery_error"),
            ),
        )
    }

    fun outboxList(result: JSONObject): PathweftResult<List<OutboxEntry>> =
        entries(result, "entries") { outboxEntry(it) }

    private fun <T> entries(
        result: JSONObject,
        key: String,
        parse: (JSONObject) -> PathweftResult<T>,
    ): PathweftResult<List<T>> {
        val array = result.optJSONArray(key) ?: return bad("missing $key")
        val out = ArrayList<T>(array.length())
        for (i in 0 until array.length()) {
            val row = array.optJSONObject(i) ?: return bad("invalid row in $key")
            when (val parsed = parse(row)) {
                is PathweftResult.Ok -> out.add(parsed.value)
                is PathweftResult.Err -> return parsed
            }
        }
        return PathweftResult.Ok(out)
    }

    fun forgottenId(result: JSONObject): PathweftResult<String> =
        nonEmpty(result, "forgotten")?.let { PathweftResult.Ok(it) } ?: bad("missing forgotten")

    fun forgottenFlag(result: JSONObject): PathweftResult<Boolean> =
        if (result.optBoolean("forgotten", false)) PathweftResult.Ok(true) else bad("missing forgotten")

    fun inboxPage(result: JSONObject): PathweftResult<InboxPage> =
        when (val listed = entries(result, "entries") { entryCommon(it) }) {
            is PathweftResult.Err -> listed
            is PathweftResult.Ok -> PathweftResult.Ok(
                InboxPage(
                    listed.value.map { InboxItem(it.messageId, it.source, it.receivedAtMs, it.channel, it.plainAfterSecure) },
                    (longOrNull(result, "expired") ?: 0L).toInt().coerceAtLeast(0),
                ),
            )
        }

    private fun entryCommon(obj: JSONObject): PathweftResult<InboxItemLike> {
        val messageId = nonEmpty(obj, "message_id") ?: return bad("missing message_id")
        val source = nonEmpty(obj, "source") ?: return bad("missing source")
        val receivedAt = longOrNull(obj, "received_at_ms")?.takeIf { it >= 0 } ?: return bad("missing received_at_ms")
        return PathweftResult.Ok(
            InboxItemLike(messageId, source, receivedAt, nonEmpty(obj, "channel"), obj.optBoolean("plain_after_secure", false)),
        )
    }

    private data class InboxItemLike(
        val messageId: String,
        val source: String,
        val receivedAtMs: Long,
        val channel: String?,
        val plainAfterSecure: Boolean,
    )

    fun inboxRead(result: JSONObject): PathweftResult<InboxMessage> =
        when (val common = entryCommon(result)) {
            is PathweftResult.Err -> common
            is PathweftResult.Ok -> {
                val text = string(result, "text") ?: return bad("missing text")
                val c = common.value
                PathweftResult.Ok(InboxMessage(c.messageId, c.source, c.receivedAtMs, text, c.channel, c.plainAfterSecure))
            }
        }

    fun groupStatus(result: JSONObject): PathweftResult<GroupStatusPage> =
        when (val rows = entries(result, "groups") { row ->
            val group = nonEmpty(row, "group") ?: return@entries bad("missing group")
            val name = string(row, "name") ?: return@entries bad("missing name")
            PathweftResult.Ok(
                GroupSummary(group, name, row.optBoolean("owner_is_member", false), row.optBoolean("key_approval_needed", false)),
            )
        }) {
            is PathweftResult.Err -> rows
            is PathweftResult.Ok -> PathweftResult.Ok(GroupStatusPage(rows.value, nextStart(result)))
        }

    fun groupId(result: JSONObject): PathweftResult<String> =
        nonEmpty(result, "group")?.let { PathweftResult.Ok(it) } ?: bad("missing group")

    fun invited(result: JSONObject): PathweftResult<Boolean> =
        if (result.optBoolean("invited", false)) PathweftResult.Ok(true) else bad("missing invited")

    private fun deliveries(obj: JSONObject, key: String = "deliveries"): List<GroupDelivery> {
        val array = obj.optJSONArray(key) ?: return emptyList()
        return List(array.length()) { i ->
            val row = array.optJSONObject(i) ?: return@List null
            val member = nonEmpty(row, "member") ?: return@List null
            val state = nonEmpty(row, "state") ?: return@List null
            GroupDelivery(member, state)
        }.filterNotNull()
    }

    private fun firstFlightMembers(obj: JSONObject): List<String> {
        val array = obj.optJSONArray("first_flight_members") ?: return emptyList()
        return List(array.length()) { i ->
            when (val item = array.opt(i)) {
                is String -> item.takeIf { it.isNotEmpty() }
                is JSONObject -> nonEmpty(item, "member")
                else -> null
            }
        }.filterNotNull()
    }

    private fun groupRow(obj: JSONObject): PathweftResult<GroupMessageRow> {
        val messageId = nonEmpty(obj, "message_id") ?: return bad("missing message_id")
        val author = nonEmpty(obj, "author") ?: return bad("missing author")
        val seq = longOrNull(obj, "seq") ?: return bad("missing seq")
        val receivedAt = longOrNull(obj, "received_at_ms") ?: return bad("missing received_at_ms")
        return PathweftResult.Ok(
            GroupMessageRow(
                messageId = messageId,
                author = author,
                seq = seq,
                receivedAtMs = receivedAt,
                kind = nonEmpty(obj, "kind") ?: "message",
                text = string(obj, "text"),
                canRetract = obj.optBoolean("can_retract", false),
                deliveries = deliveries(obj),
            ),
        )
    }

    fun groupMessages(result: JSONObject): PathweftResult<GroupMessagesPage> =
        when (val rows = entries(result, "messages") { groupRow(it) }) {
            is PathweftResult.Err -> rows
            is PathweftResult.Ok -> PathweftResult.Ok(GroupMessagesPage(rows.value, nextStart(result)))
        }

    fun groupMessage(result: JSONObject): PathweftResult<GroupMessageRow> = groupRow(result)

    fun groupSend(result: JSONObject): PathweftResult<GroupSendResult> {
        val reason = listOf("reason", "deferred", "refused").firstNotNullOfOrNull { nonEmpty(result, it) }
        return PathweftResult.Ok(
            GroupSendResult(
                queued = result.optBoolean("queued", false),
                msgId = nonEmpty(result, "msg_id"),
                seq = longOrNull(result, "seq"),
                fanoutCopies = (longOrNull(result, "fanout_copies") ?: 0L).toInt(),
                skippedCount = (longOrNull(result, "skipped_count") ?: 0L).toInt(),
                skippedPendingKeys = strings(result.optJSONArray("skipped_pending_keys")),
                firstFlightMembers = firstFlightMembers(result),
                reason = reason,
            ),
        )
    }

    fun groupOutbox(result: JSONObject): PathweftResult<GroupOutboxPage> =
        when (val rows = entries(result, "records") { row ->
            val messageId = nonEmpty(row, "message_id") ?: return@entries bad("missing message_id")
            PathweftResult.Ok(
                GroupOutboxRecord(
                    messageId = messageId,
                    kind = nonEmpty(row, "kind") ?: "message",
                    seq = longOrNull(row, "seq") ?: 0L,
                    createdAtMs = longOrNull(row, "created_at_ms") ?: 0L,
                    expiresAtMs = longOrNull(row, "expires_at_ms") ?: 0L,
                    fanoutCopies = (longOrNull(row, "fanout_copies") ?: 0L).toInt(),
                    deliveries = deliveries(row),
                    firstFlightMembers = firstFlightMembers(row),
                ),
            )
        }) {
            is PathweftResult.Err -> rows
            is PathweftResult.Ok -> PathweftResult.Ok(GroupOutboxPage(rows.value, nextStart(result)))
        }

    fun cancelledCount(result: JSONObject): PathweftResult<Int> {
        val value = longOrNull(result, "cancelled") ?: return bad("missing cancelled")
        return PathweftResult.Ok(value.toInt().coerceAtLeast(0))
    }
}
