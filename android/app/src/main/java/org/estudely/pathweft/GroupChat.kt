package org.estudely.pathweft

import android.content.Context
import org.json.JSONObject

/** Display models for the scoped group page and the owner's separate personal chat page. */
internal object GroupChat {
    /** The longest text the composer takes: the node sends it as several ordinary messages. */
    const val MAX_BYTES = 4000
    /** One ordinary message: every part the node sends, and every message shown, is at most this. */
    const val PART_BYTES = 512
    /** The byte counter appears from this many bytes. */
    const val COUNTER_FROM_BYTES = 400
    /** From this many bytes the counter warns that the limit is near. */
    const val NEAR_LIMIT_BYTES = 3500

    /** What the composer counter shows for a text of [size] UTF-8 bytes. */
    enum class CounterMode { HIDDEN, BYTES, PARTS, NEAR_LIMIT, TOO_LONG }

    fun counterMode(size: Int): CounterMode = when {
        size > MAX_BYTES -> CounterMode.TOO_LONG
        size < COUNTER_FROM_BYTES -> CounterMode.HIDDEN
        size >= NEAR_LIMIT_BYTES -> CounterMode.NEAR_LIMIT
        size <= PART_BYTES -> CounterMode.BYTES
        else -> CounterMode.PARTS
    }
    /** A line-end or space cut is only taken at or after this byte of the node's window. */
    const val MIN_CUT_BYTES = 384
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

    fun utf8Bytes(text: String): Int = text.toByteArray(Charsets.UTF_8).size

    /** How many ordinary messages [text] goes as: the node's split, counted here for the composer note. */
    fun partCount(text: String): Int = splitParts(text).size

    /**
     * The node's split of a longer text into parts of at most [PART_BYTES] UTF-8 bytes (mirrors
     * `text_split.rs` in the node; keep the two together). Each part but the last is cut at the
     * last line end at or after [MIN_CUT_BYTES] of the window (that line end dropped, a CRLF pair
     * whole), else the last space there (that one space dropped), else a character boundary moved
     * back out of a combined character or emoji sequence when that fits. A part of only whitespace
     * is dropped, as the node drops it; a text of only whitespace keeps its parts here only so the
     * counter has a number to show — the node refuses it and [textProblem] refuses it in the
     * composer, as before.
     */
    fun splitParts(text: String): List<String> {
        val bytes = text.toByteArray(Charsets.UTF_8)
        if (bytes.size <= PART_BYTES) return listOf(text)
        val parts = ArrayList<String>()
        var start = 0
        while (bytes.size - start > PART_BYTES) {
            var windowEnd = start + PART_BYTES
            while (windowEnd < bytes.size && bytes[windowEnd].toInt() and 0xC0 == 0x80) windowEnd--
            var partEnd = -1
            var next = -1
            var lineEnd = -1
            for (index in windowEnd - 1 downTo start) {
                if (bytes[index] == '\n'.code.toByte()) { lineEnd = index; break }
            }
            if (lineEnd - start >= MIN_CUT_BYTES) {
                var end = lineEnd
                if (bytes[end - 1] == '\r'.code.toByte()) end--
                if (end > start) { partEnd = end; next = lineEnd + 1 }
            }
            if (partEnd < 0) {
                var space = -1
                for (index in windowEnd - 1 downTo start) {
                    if (bytes[index] == ' '.code.toByte()) { space = index; break }
                }
                if (space - start >= MIN_CUT_BYTES) { partEnd = space; next = space + 1 }
            }
            if (partEnd < 0) {
                val cut = boundaryCut(bytes, start, windowEnd)
                partEnd = cut.first
                next = cut.second
            }
            parts.add(String(bytes, start, partEnd - start, Charsets.UTF_8))
            start = next
        }
        if (start < bytes.size) {
            parts.add(String(bytes, start, bytes.size - start, Charsets.UTF_8))
        }
        // Never send a part of only whitespace (see the note above for the all-whitespace case).
        val kept = parts.filter { it.isNotBlank() }
        return if (kept.isEmpty()) parts else kept
    }

    /** Move a character-boundary cut back out of a combined character or emoji sequence. */
    private fun boundaryCut(bytes: ByteArray, start: Int, cut: Int): Pair<Int, Int> {
        var at = cut
        while (true) {
            if (at <= start) return cut to cut
            val (previous, previousStart) = previousChar(bytes, at)
            val first = if (at < bytes.size) decodeAt(bytes, at) else -1
            // A CRLF pair straddling the window: the part ends before the pair and the pair is
            // dropped whole, as a line-end cut drops it.
            if (previous == 0x0D && first == 0x0A) return previousStart to at + 1
            val back = (first >= 0 && isContinuation(first)) || previous == 0x200D ||
                isVirama(previous) ||
                (isRegionalIndicator(previous) && trailingRegionals(bytes, start, at) % 2 == 1)
            if (!back) break
            at = previousStart
        }
        return if (at <= start) cut to cut else at to at
    }

    private fun decodeAt(bytes: ByteArray, at: Int): Int {
        val first = bytes[at].toInt() and 0xFF
        val extra = when {
            first < 0x80 -> 0
            first < 0xE0 -> 1
            first < 0xF0 -> 2
            else -> 3
        }
        var code = first and (0x7F shr extra)
        for (index in 1..extra) code = code shl 6 or (bytes[at + index].toInt() and 0x3F)
        return code
    }

    private fun previousChar(bytes: ByteArray, at: Int): Pair<Int, Int> {
        var start = at - 1
        while (start > 0 && bytes[start].toInt() and 0xC0 == 0x80) start--
        return decodeAt(bytes, start) to start
    }

    private fun trailingRegionals(bytes: ByteArray, from: Int, to: Int): Int {
        var count = 0
        var at = to
        while (at > from) {
            val (code, start) = previousChar(bytes, at)
            if (!isRegionalIndicator(code)) break
            count++
            at = start
        }
        return count
    }

    private fun isRegionalIndicator(code: Int): Boolean = code in 0x1F1E6..0x1F1FF

    /** The same continuation table as the node's `text_split.rs`. */
    private fun isContinuation(code: Int): Boolean =
        code in 0x0300..0x036F || code in 0x0483..0x0489 || code in 0x0591..0x05BD ||
            code == 0x05BF || code in 0x05C1..0x05C2 || code in 0x05C4..0x05C7 ||
            code in 0x0610..0x061A || code in 0x064B..0x065F || code == 0x0670 ||
            code in 0x06D6..0x06DC || code in 0x06DF..0x06E4 || code in 0x06E7..0x06E8 ||
            code in 0x06EA..0x06ED || code == 0x0711 || code in 0x0730..0x074A ||
            code in 0x07A6..0x07B0 || code in 0x07EB..0x07F3 || code in 0x0816..0x0819 ||
            code in 0x081B..0x0823 || code in 0x0825..0x0827 || code in 0x0829..0x082D ||
            code in 0x0859..0x085B || code in 0x1AB0..0x1AFF || code in 0x1DC0..0x1DFF ||
            code in 0x20D0..0x20FF || code in 0xFE00..0xFE0F || code in 0xFE20..0xFE2F ||
            code == 0x0E31 || code in 0x0E34..0x0E3A || code in 0x0E47..0x0E4E ||
            code == 0x0EB1 || code in 0x0EB4..0x0EBC || code in 0x0EC8..0x0ECE ||
            code in 0x1F3FB..0x1F3FF || code in 0xE0100..0xE01EF || code in 0xE0020..0xE007F ||
            code == 0x200C || code == 0x200D ||
            (code in 0x0900..0x0DFF && code and 0x7F in 0x3A..0x4F)

    private fun isVirama(code: Int): Boolean =
        (code in 0x0900..0x0DFF && code and 0x7F == 0x4D) || code == 0x0DCA ||
            code == 0x17D1 || code == 0x17D3

    fun contact(id: String, names: Map<String, String>): String {
        val name = names[id]?.let { FeedText.clean(it, GroupsUse.NAME_CAP) }.orEmpty()
        val short = SavedMessages.shortId(id)
        return if (name.isBlank()) short else "$name · $short"
    }

    /**
     * When and how an own message was first sent (D-56): `left` of a personal row or of one entry of `deliveries`. It
     * is the first send that may have happened; the copy that arrived may have left later and another way (a first
     * write that failed, a text sealed again). [over] is "bluetooth", "lan", "internet", "other", "fixed" or "mailbox";
     * [fewest] and [most] are the hops of that path, an estimate, and missing for a fixed route,
     * the internet relays and a mailbox. Every part can be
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

    /**
     * The original a reply points at, as the node sends it on a personal message (contract in
     * `docs/replies-node-contract.md`): [to] with [mine] names it in this chat; [state] is "present" or
     * "missing" (then [text] is null); [authorOwn] says the original was the owner's own text.
     */
    data class Quote(val to: String, val mine: Boolean, val state: String, val authorOwn: Boolean, val text: String? = null)

    /** The two reactions of a personal message: the owner's ([own]) and the other person's ([peer]), 0 for none. */
    data class Reactions(val own: Int = 0, val peer: Int = 0, /** The owner's change is not confirmed yet. */
        val ownWaiting: Boolean = false)

    data class Message(
        val id: String, val author: String, val timeMs: Long, val text: String?, val canRetract: Boolean,
        val deliveries: List<Copy>? = null, val state: String? = null, val warnings: List<String> = emptyList(),
        /** Of an own personal message: when and how it left, and when the person's device confirmed it. */
        val left: Left? = null, val confirmedMs: Long? = null,
        /** Of an own personal message: sent, and its lifetime ended without a receipt (`gave_up`, D-56). */
        val gaveUp: Boolean = false,
        /** In a group: one of the [Page.earlier] messages (E-72). */
        val earlier: Boolean = false,
        /** Personal only (0.3.23): the original this message replies to; null for an ordinary message. */
        val reply: Quote? = null,
        /** Personal only (0.3.23): the reactions on this message; null when there are none. */
        val reactions: Reactions? = null,
        /** The sender's clock when Send was pressed (0.3.23+ clean break); null when absent or implausible. */
        val sentAtMs: Long? = null,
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
        /** The authenticated format note from the node ("older" or "newer") for this person, or null. */
        val format: String? = null,
        /** D-141: on the latest page (`start == 0`), the chat's retained incoming IDs from this exact
         * snapshot (oldest first for personal chats); null on older pages or from an older node. */
        val incoming: List<String>? = null,
    )

    /** The texts on one chat page, as the node cuts it: [start] counts from the newest one. */
    const val PAGE = 32

    /** Where the next newer page of the page at [start] begins; null for the newest page. */
    fun newerStart(start: Int): Int? = if (start > 0) maxOf(0, start - PAGE) else null

    /**
     * The time where the photos of a page begin, and those of the next older page end: its earliest text. That is its
     * first text, except in a group, where one fetched late stands above older ones. Null when no text has a time.
     */
    fun photoBorder(page: Page): Long? = page.messages.filter { it.timeMs > 0 }.minOfOrNull { it.timeMs }

    fun page(result: JSONObject, start: Int): Page {
        val rows = result.getJSONArray("messages")
        val messages = (0 until rows.length()).mapNotNull { index ->
            val row = rows.getJSONObject(index)
            val text = when (row.optString("kind")) {
                "message" -> FeedText.clean(row.getString("text"), PART_BYTES, keepLines = true)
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
                text != null && row.optBoolean("gave_up"), text != null && row.optBoolean("earlier"),
                quote(row), reactions(row), long(row, "sent_at_ms")?.takeIf { it > 0 })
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
        val format = result.optString("format").takeIf { it == "older" || it == "newer" }
        val incoming = if (result.has("incoming") && !result.isNull("incoming")) {
            ChatInbox.orderedIds(result.optJSONArray("incoming"))
        } else null
        return Page(messages, older, lastArrived, earlier, earlierIds, gaps, format, incoming)
    }

    /**
     * The reply link of one row (0.3.23), behind the node's words. The quoted text comes from another
     * person: it is cleaned like every other text and only ever shown as plain text, never with links.
     * Anything the node does not say plainly is a missing original, whose tap does nothing.
     */
    private fun quote(row: JSONObject): Quote? {
        val found = row.optJSONObject("reply") ?: return null
        val to = found.optString("to").takeIf { it.isNotEmpty() } ?: return null
        val state = found.optString("state").takeIf { it == "present" } ?: "missing"
        val text = if (state == "present")
            FeedText.clean(found.optString("text"), 200, keepLines = true).takeIf { it.isNotEmpty() } else null
        return Quote(to, found.optBoolean("mine"), state, found.optBoolean("author_own"), text)
    }

    /** The reactions of one row (0.3.23): numbers outside 0–6 count as no reaction. */
    private fun reactions(row: JSONObject): Reactions? {
        val found = row.optJSONObject("reactions") ?: return null
        fun emoji(key: String) = if (found.has(key) && !found.isNull(key))
            found.optInt(key, 0).takeIf { it in 0..6 } ?: 0 else 0
        val reactions = Reactions(emoji("own"), emoji("peer"), found.optBoolean("own_waiting"))
        return reactions.takeIf { it.own != 0 || it.peer != 0 || it.ownWaiting }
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

    data class Outcome(
        val queued: Boolean,
        val note: String,
        val rest: String? = null,
        /** Resource form of [note] when the wording lives in the text resources. */
        val noteRes: Int = 0,
        val noteArgs: List<Any> = emptyList(),
    ) {
        fun resolvedNote(context: Context): String =
            if (noteRes != 0) context.getString(noteRes, *noteArgs.toTypedArray()) else note
    }

    /**
     * The owner's text request to a contact (0.3.23): with [reply], the link to the original rides along;
     * the node sends it only to a phone known to take it, and keeps it here either way. A long text goes
     * as several ordinary messages from the same request, the link on the first part only (the node's).
     */
    fun personalRequest(contact: String, text: String, reply: ReplyTarget?): JSONObject {
        val request = JSONObject().put("to", contact).put("message", text).put("ttl_ms", PERSONAL_TTL_MS)
        if (reply != null) request.put("reply", JSONObject().put("to", reply.to).put("mine", reply.mine))
        return request
    }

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
        // Some parts of a long text were saved and keep sending; the rest stays as the draft.
        // When every part is saved there is no rest: they are saved and will send.
        val partial = result.optInt("partial")
        if (partial > 0) {
            val parts = result.optInt("parts", partial)
            return if (partial >= parts) {
                Outcome(
                    true, "",
                    result.optString("rest").ifEmpty { null },
                    R.string.chat_screen_saved_will_send, listOf(parts),
                )
            } else {
                Outcome(
                    true, "",
                    result.optString("rest").ifEmpty { null },
                    R.string.chat_screen_sent_some_rest, listOf(partial, parts),
                )
            }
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
