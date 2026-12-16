package org.estudely.pathweft

import org.json.JSONObject

/** Display models for the scoped group page and the owner's separate personal chat page. */
internal object GroupChat {
    const val MAX_BYTES = 512

    fun nameProblem(name: String): String? = when {
        name.length !in 1..48 || name.any { it !in ' '..'~' } ->
            "Use 1–48 characters: English letters, numbers, spaces or printable ASCII symbols."
        name != name.trim() || "  " in name -> "Use single spaces between words only."
        else -> null
    }

    fun textProblem(text: String): String? = when {
        '\u0000' in text -> "Remove the NUL character."
        text.toByteArray().size > MAX_BYTES -> "Shorten your message to $MAX_BYTES UTF-8 bytes."
        FeedText.clean(text, MAX_BYTES).isBlank() -> "Enter a message."
        else -> null
    }

    fun contact(id: String, names: Map<String, String>): String {
        val name = names[id]?.let { FeedText.clean(it, GroupsUse.NAME_CAP) }.orEmpty()
        val short = SavedMessages.shortId(id)
        return if (name.isBlank()) short else "$name · $short"
    }

    data class Copy(val member: String, val state: String)

    fun stateLabel(state: String): String = when (state) {
        "queued" -> "Queued"
        "in_flight" -> "Awaiting receipt"
        "unconfirmed" -> "Delivery unconfirmed"
        "delivered" -> "Delivered"
        "expired" -> "Expired"
        "cancelled" -> "Cancelled"
        "cancelled_removed" -> "No longer a member"
        "skipped" -> "Skipped"
        else -> "Status unavailable"
    }

    fun deliverySummary(copies: List<Copy>?): String {
        if (copies == null) return "Delivery history unavailable"
        if (copies.isEmpty()) return "Saved here only"
        val confirmed = copies.count { it.state == "delivered" }
        val skipped = copies.count { it.state == "skipped" }
        val summary = "Delivered to $confirmed of ${copies.size}"
        return if (skipped > 0) "$summary · $skipped skipped" else summary
    }

    data class Message(
        val id: String, val author: String, val timeMs: Long, val text: String?, val canRetract: Boolean,
        val deliveries: List<Copy>? = null, val state: String? = null, val warnings: List<String> = emptyList(),
    )
    data class Page(val messages: List<Message>, val older: Int?)

    fun page(result: JSONObject, start: Int): Page {
        val rows = result.getJSONArray("messages")
        val messages = (0 until rows.length()).mapNotNull { index ->
            val row = rows.getJSONObject(index)
            val text = when (row.optString("kind")) {
                "message" -> FeedText.clean(row.getString("text"), MAX_BYTES, keepLines = true)
                "retracted" -> null
                else -> return@mapNotNull null
            }
            val copies = if (text == null) null else row.optJSONArray("deliveries")?.let { entries ->
                List(entries.length()) {
                    val copy = entries.getJSONObject(it)
                    Copy(copy.getString("member"), copy.getString("state"))
                }
            }
            Message(row.getString("message_id"), row.getString("author"), row.optLong("received_at_ms"),
                text, text != null && row.optBoolean("can_retract"), copies, row.opt("state") as? String,
                SavedMessages.markers(row.optBoolean("plain_after_secure"), row.optBoolean("unconfirmed")))
        }
        val older = result.optInt("next_start", -1).takeIf { it > start }
        return Page(messages, older)
    }

    data class Outcome(val queued: Boolean, val note: String)

    fun personalOutcome(reply: JSONObject): Outcome {
        val saved = reply.optBoolean("ok") && !reply.optJSONObject("result")?.optString("message_id").isNullOrBlank()
        if (saved) return Outcome(true, "")
        val error = reply.optString("error", "Could not save the message.")
        // Delivered messages make room by themselves, so these are messages that still wait.
        return Outcome(false, if (error.startsWith("outbox full"))
            "Not saved: too many messages are still waiting to be delivered. Try again when one of your contacts is nearby."
            else error)
    }

    fun outcome(reply: JSONObject, retract: Boolean): Outcome {
        val result = reply.optJSONObject("result")
        if (!reply.optBoolean("ok") || result == null) {
            return Outcome(false, reply.optString("error", "Could not save the message."))
        }
        if (!result.optBoolean("queued")) {
            val reason = result.optString("deferred").ifEmpty { result.optString("refused") }
            return Outcome(false, when (reason) {
                "not_authorised" -> "Only the author or an admin can retract this message."
                "not_a_member", "not_member" -> "You are no longer a member of this group."
                "no_history", "no_view", "incomplete_evidence" -> "Waiting for group history. Try again later."
                else -> "Not queued: ${reason.replace('_', ' ').ifBlank { "try again later" }}."
            })
        }
        val item = if (retract) "Retraction" else "Message"
        val count = result.getInt("fanout_copies")
        val skipped = result.optInt("skipped_count")
        val saved = when (count) {
            0 -> "$item saved here only. No copies queued."
            1 -> "$item queued for 1 member."
            else -> "$item queued for $count members."
        }
        return Outcome(true, saved + if (skipped > 0) " Skipped: $skipped. Check group details." else "")
    }
}
