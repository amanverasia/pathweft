package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject
import java.util.ArrayDeque

/**
 * Keeps two independent bounded rings so bursts of `hello_received`, `session_*`, or `forwarded`
 * events cannot evict `text_received` messages before the UI or tests inspect them.
 */
class EventHistory(
    private val textCapacity: Int = DEFAULT_CAPACITY,
    private val otherCapacity: Int = DEFAULT_CAPACITY,
) {
    init {
        require(textCapacity > 0 && otherCapacity > 0)
    }

    private data class Entry(val seq: Long, val event: JSONObject)

    private val texts = ArrayDeque<Entry>()
    private val others = ArrayDeque<Entry>()
    private var nextSeq = 0L

    fun add(event: JSONObject) {
        val copy = JSONObject(event.toString())
        val (target, capacity) = if (isTextReceived(copy)) texts to textCapacity else others to otherCapacity
        if (target.size == capacity) target.removeFirst()
        target.addLast(Entry(nextSeq++, copy))
    }

    fun addAll(events: JSONArray?) {
        val length = events?.length() ?: return
        for (i in 0 until length) {
            val item = events.optJSONObject(i) ?: continue
            add(item)
        }
    }

    fun clear() {
        nextSeq = 0L
        texts.clear()
        others.clear()
    }

    fun all(): JSONArray {
        val out = JSONArray()
        val textIt = texts.iterator()
        val otherIt = others.iterator()
        var nextText = if (textIt.hasNext()) textIt.next() else null
        var nextOther = if (otherIt.hasNext()) otherIt.next() else null
        while (nextText != null || nextOther != null) {
            val takeText = nextOther == null || (nextText != null && nextText.seq <= nextOther.seq)
            if (takeText) {
                out.put(JSONObject(nextText!!.event.toString()))
                nextText = if (textIt.hasNext()) textIt.next() else null
            } else {
                out.put(JSONObject(nextOther!!.event.toString()))
                nextOther = if (otherIt.hasNext()) otherIt.next() else null
            }
        }
        return out
    }

    fun receivedTexts(): JSONArray {
        val out = JSONArray()
        for (entry in texts) out.put(JSONObject(entry.event.toString()))
        return out
    }

    fun formatReceived(limit: Int = DEFAULT_DISPLAY_LIMIT): String {
        if (limit <= 0) return EMPTY_TEXT
        val formatted = texts.mapNotNull { entry ->
            val details = entry.event.optJSONObject("details") ?: return@mapNotNull null
            if (details.isNull("source") || details.isNull("text")) return@mapNotNull null
            val source = (details.opt("source") as? String)?.takeIf { it.isNotEmpty() } ?: return@mapNotNull null
            // One cleaned line per message (S-26): a line break becomes a space and control and
            // direction-changing characters are removed, so a message cannot draw a sender line or a
            // second entry. The full text stays in "Saved incoming".
            val text = (details.opt("text") as? String)?.let { FeedText.clean(it, MAX_PREVIEW) }
                ?: return@mapNotNull null
            val markers = SavedMessages.markers(
                plainAfterSecure = details.opt("plain_after_secure") == true,
                unconfirmed = details.opt("unconfirmed") == true,
            )
            (listOf("${source.take(12)}…") + markers + text).joinToString("\n")
        }
        return formatted.takeLast(limit).joinToString("\n\n").ifEmpty { EMPTY_TEXT }
    }

    companion object {
        const val TEXT_RECEIVED = "text_received"
        const val DEFAULT_CAPACITY = 64
        const val DEFAULT_DISPLAY_LIMIT = 12
        /** Code points shown per message on the main screen; longer ones end with "…". */
        const val MAX_PREVIEW = 2048
        private const val EMPTY_TEXT = "No messages yet."

        fun isTextReceived(event: JSONObject): Boolean =
            // `item_received` rings like a text (contract), so it shares the protected ring.
            !event.isNull("event") && (event.opt("event") == TEXT_RECEIVED || event.opt("event") == "item_received")
    }
}
