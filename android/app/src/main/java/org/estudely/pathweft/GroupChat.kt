package org.estudely.pathweft

import org.json.JSONObject

/** Display models for the scoped group page and the owner's separate personal chat page. */
internal object GroupChat {
    const val MAX_BYTES = 512
    /** D-54: as long as the node allows. The chat's personal sends and a notice reply queue with the same lifetime. */
    const val PERSONAL_TTL_MS = 7 * 24 * 60 * 60 * 1_000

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

    /**
     * When and how an own message was first sent (D-56): `left` of a personal row or of one entry of `deliveries`. It
     * is the first send that may have happened; the copy that arrived may have left later and another way (a first
     * write that failed, a text sealed again). [over] is "bluetooth", "lan", "other", "fixed" or "mailbox"; [fewest]
     * and [most] are the hops of that path, an estimate, and missing for a fixed route and a mailbox. Every part can be
     * missing: missing means "not known".
     */
    data class Left(val atMs: Long?, val over: String?, val fewest: Int?, val most: Int?)

    /** One member's copy of an own group message. [left] and [confirmedMs] are null when the node does not say. */
    data class Copy(val member: String, val state: String, val left: Left? = null, val confirmedMs: Long? = null)

    private fun long(from: JSONObject, key: String): Long? = if (from.has(key) && !from.isNull(key)) from.optLong(key) else null

    private fun left(row: JSONObject): Left? = row.optJSONObject("left")?.let { found ->
        val hops = found.optJSONArray("hops")
        fun hop(index: Int) = hops?.takeIf { it.length() > index && !it.isNull(index) }?.optInt(index, 0)?.takeIf { it >= 1 }
        val over = if (found.has("over") && !found.isNull("over")) found.optString("over").ifEmpty { null } else null
        Left(long(found, "at_ms"), over, hop(0), hop(1))
    }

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
        /** Of an own personal message: when and how it left, and when the person's device confirmed it. */
        val left: Left? = null, val confirmedMs: Long? = null,
        /** Of an own personal message: sent, and its lifetime ended without a receipt (`gave_up`, D-56). */
        val gaveUp: Boolean = false,
        /** In a group: one of the [Page.earlier] messages (E-72). */
        val earlier: Boolean = false,
    )

    /**
     * One page, in the order of writing in a group (E-72). [lastArrived]: the message on the chat's pages that arrived
     * last, which the next read passes as `since`. [earlier]: with `since`, how many messages of others arrived after
     * it and stand above a message that was there already (a message fetched later stands just above the first
     * message that had seen it); null when there was no `since` or it names no message any more. [earlierIds]: the IDs
     * of those messages, on any page; null from a node that does not send them.
     */
    data class Page(
        val messages: List<Message>, val older: Int?, val lastArrived: String? = null, val earlier: Int? = null,
        val earlierIds: Set<String>? = null,
        /** Before this message index, or at the end. Consecutive returns can share an index. */
        val returnGaps: List<Int> = emptyList(),
    )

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
                    Copy(copy.getString("member"), copy.getString("state"), left(copy), long(copy, "confirmed_ms"))
                }
            }
            Message(row.getString("message_id"), row.getString("author"), row.optLong("received_at_ms"),
                text, text != null && row.optBoolean("can_retract"), copies, row.opt("state") as? String,
                SavedMessages.markers(row.optBoolean("plain_after_secure"), row.optBoolean("unconfirmed")),
                if (text == null) null else left(row), if (text == null) null else long(row, "confirmed_ms"),
                text != null && row.optBoolean("gave_up"), text != null && row.optBoolean("earlier"))
        }
        val older = result.optInt("next_start", -1).takeIf { it > start }
        val lastArrived = result.optString("last_arrived").takeIf { result.has("last_arrived") && it.isNotEmpty() }
        val earlier = if (result.has("earlier") && !result.isNull("earlier")) result.optInt("earlier", 0).coerceAtLeast(0) else null
        val earlierIds = if (earlier == null) null else result.optJSONArray("earlier_ids")?.let { ids ->
            (0 until ids.length()).mapNotNull { ids.optString(it).ifEmpty { null } }.toSet()
        }
        val gaps = result.optJSONArray("return_gaps")?.let { positions ->
            List(positions.length()) { positions.optInt(it, -1) }.filter { it in 0..messages.size }
        }.orEmpty()
        return Page(messages, older, lastArrived, earlier, earlierIds, gaps)
    }

    /**
     * "2 earlier messages arrived above" (E-72): messages of others that arrived while the chat was open and stand above
     * messages that were there already, maybe out of sight. The node counts them from [since]; this keeps which of them
     * were on screen. With none left to see, the count starts again from the message that arrived last, so that a later
     * one is counted from what was there when it came.
     */
    class Earlier(since: String? = null, seen: Collection<String> = emptyList()) {
        /** What a read passes as `since`; null until a page with messages was read. */
        var since: String? = since
            private set
        private val seen = seen.toMutableSet()
        private var counted = 0

        /** The counted messages that were not on screen yet. */
        val unseen: Int get() = (counted - seen.size).coerceAtLeast(0)

        /** The counted messages that were on screen, to keep when Android builds the screen again. */
        val seenIds: Set<String> get() = seen

        /** After a page was read; [shown] holds the messages that were on screen. */
        fun read(page: Page, shown: Set<String>) {
            val count = page.earlier
            if (since == null || count == null) {
                restart(page)
                return
            }
            counted = count
            // One that is no longer counted (retracted, pruned, its author blocked) is no longer seen. The node lists
            // every counted message, also on other pages; an older node only marks those on this page.
            page.earlierIds?.let { seen.retainAll(it) }
            seen.removeAll(page.messages.filter { !it.earlier }.map { it.id }.toSet())
            seen += page.messages.filter { it.earlier && it.id in shown }.map { it.id }
            if (unseen == 0) restart(page)
        }

        /** Messages of [page] came on screen. True when the number still to see changed. */
        fun viewed(page: Page?, ids: Collection<String>): Boolean {
            val before = unseen
            page?.messages?.filter { it.earlier && it.id in ids }?.forEach { seen += it.id }
            return unseen != before
        }

        /** The first counted message of [page] that was not on screen yet. */
        fun next(page: Page?): Message? = page?.messages?.firstOrNull { it.earlier && it.id !in seen }

        private fun restart(page: Page) {
            since = page.lastArrived
            seen.clear()
            counted = 0
        }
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

    /** What [NodeController.ask] answers when its worker queue is full. */
    const val BUSY = "Pathweft is busy. Try again."

    /** How long a post waits for the number check (D-43): past the node's 45-second collection, which can start a
     * little after the send, and the node's own 60-second limit. */
    const val NUMBER_WAIT_MS = 62_000L

    enum class NumberStep { POLL, RESUBMIT, FAIL, STOP }

    /** After one `group_reach` poll while a post waits for the number check: ask again, send the post once more,
     * give up with the waiting text, or stop with the node's own error. A full worker queue is asked again. */
    fun numberStep(reply: JSONObject, now: Long, until: Long): NumberStep {
        if (now >= until) return NumberStep.FAIL
        val result = reply.optJSONObject("result")
        if (!reply.optBoolean("ok") || result == null)
            return if (reply.optString("error") == BUSY) NumberStep.POLL else NumberStep.STOP
        if (result.optBoolean("checking_numbers")) return NumberStep.POLL
        if (result.has("checking_numbers")) return NumberStep.FAIL
        return NumberStep.RESUBMIT
    }

    fun checkingNumbers(reply: JSONObject): Boolean {
        val result = reply.optJSONObject("result") ?: return false
        return reply.optBoolean("ok") && !result.optBoolean("queued") &&
            result.optString("deferred") == "checking_numbers"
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
