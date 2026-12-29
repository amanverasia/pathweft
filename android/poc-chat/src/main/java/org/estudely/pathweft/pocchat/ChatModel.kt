package org.estudely.pathweft.pocchat

import org.estudely.pathweft.client.PathweftClient
import org.estudely.pathweft.client.PathweftError
import org.estudely.pathweft.client.PathweftResult
import org.json.JSONArray
import org.json.JSONObject

interface ChatStore {
    fun getString(key: String): String?
    fun putString(key: String, value: String): Boolean
}

enum class Direction {
    INCOMING,
    OUTGOING,
}

data class ChatMessage(
    val id: String,
    val peerId: String,
    val direction: Direction,
    val text: String,
    val timestampMs: Long,
    val plainAfterSecure: Boolean = false,
    val forgottenFromPathweft: Boolean = false,
)

data class SyncReport(val added: Int, val skippedErrors: List<String>)

class ChatModel(
    private val store: ChatStore,
    private val clockMs: () -> Long = System::currentTimeMillis,
) {
    private val nicknames = LinkedHashMap<String, String>()
    private val messages = ArrayList<ChatMessage>()

    init {
        load()
    }

    fun nickname(peerId: String): String? = nicknames[peerId]

    fun setNickname(peerId: String, name: String) {
        val cleaned = sanitizeNickname(name)
        if (cleaned == null) nicknames.remove(peerId) else nicknames[peerId] = cleaned
        save()
    }

    fun displayName(peerId: String): String {
        val nick = nicknames[peerId]
        val shortId = shortId(peerId)
        return if (nick != null) "$nick ($shortId)" else shortId
    }

    fun messagesFor(peerId: String): List<ChatMessage> =
        messages.filter { it.peerId == peerId }.sortedBy { it.timestampMs }

    fun knownPeers(): List<String> = (messages.map { it.peerId } + nicknames.keys).distinct()

    /**
     * Pulls new incoming messages from Pathweft without ever calling `inbox_forget`, so Pathweft
     * keeps sending delivery receipts until the user explicitly forgets a message.
     */
    fun syncInbox(client: PathweftClient): PathweftResult<SyncReport> {
        val entries = when (val list = client.inbox()) {
            is PathweftResult.Err -> return list
            is PathweftResult.Ok -> list.value.entries
        }
        // A message is (sender, id): two senders may use one id (S-21).
        val knownIncoming = messages.filter { it.direction == Direction.INCOMING }
            .mapTo(HashSet()) { it.id to it.peerId }
        val shared = entries.groupingBy { it.messageId }.eachCount().filterValues { it > 1 }.keys
        var added = 0
        val skippedErrors = ArrayList<String>()
        for (item in entries) {
            if (item.messageId to item.source in knownIncoming) continue
            val source = item.source.takeIf { item.messageId in shared }
            when (val read = client.inboxRead(item.messageId, source)) {
                is PathweftResult.Err -> skippedErrors.add("${item.messageId.take(8)}: ${read.error.message}")
                is PathweftResult.Ok -> {
                    val msg = read.value
                    messages.add(
                        ChatMessage(
                            id = msg.messageId,
                            peerId = msg.source,
                            direction = Direction.INCOMING,
                            text = sanitizeDisplayText(msg.text),
                            timestampMs = msg.receivedAtMs,
                            plainAfterSecure = msg.plainAfterSecure,
                            forgottenFromPathweft = false,
                        ),
                    )
                    knownIncoming.add(msg.messageId to msg.source)
                    added++
                }
            }
        }
        if (added > 0) {
            trimAndSave()
        }
        return PathweftResult.Ok(SyncReport(added, skippedErrors))
    }

    fun sendMessage(
        client: PathweftClient,
        approvedContacts: Collection<String>,
        peerId: String,
        rawText: String,
    ): PathweftResult<ChatMessage> {
        if (peerId !in approvedContacts) {
            return PathweftResult.Err(PathweftError(PathweftError.Kind.REFUSED, "Contact is not approved for this app"))
        }
        val receipt = when (val res = client.send(peerId, rawText)) {
            is PathweftResult.Err -> return res
            is PathweftResult.Ok -> res.value
        }
        val entry = ChatMessage(
            id = receipt.messageId,
            peerId = peerId,
            direction = Direction.OUTGOING,
            text = sanitizeDisplayText(rawText),
            timestampMs = clockMs(),
        )
        messages.add(entry)
        trimAndSave()
        return PathweftResult.Ok(entry)
    }

    fun forgetIncoming(client: PathweftClient, messageId: String, peerId: String): PathweftResult<Unit> {
        // Name the sender only when this app holds the id from two senders (S-21).
        val shared = messages.count { it.direction == Direction.INCOMING && it.id == messageId } > 1
        when (val res = client.inboxForget(messageId, peerId.takeIf { shared })) {
            is PathweftResult.Err -> return res
            is PathweftResult.Ok -> {}
        }
        var changed = false
        for (i in messages.indices) {
            val current = messages[i]
            if (current.direction == Direction.INCOMING && current.id == messageId && current.peerId == peerId &&
                !current.forgottenFromPathweft
            ) {
                messages[i] = current.copy(forgottenFromPathweft = true)
                changed = true
            }
        }
        if (changed) save()
        return PathweftResult.Ok(Unit)
    }

    /** Clears only the local app's history for [peerId]; never calls `inbox_forget` on Pathweft. */
    fun clearConversation(peerId: String): Int {
        val before = messages.size
        messages.removeAll { it.peerId == peerId }
        val removed = before - messages.size
        if (removed > 0) save()
        return removed
    }

    private fun trimAndSave() {
        if (messages.size > MAX_MESSAGES) {
            val dropCount = messages.size - MAX_MESSAGES
            messages.subList(0, dropCount).clear()
        }
        save()
    }

    private fun load() {
        val raw = store.getString(STATE_KEY) ?: return
        val json = try {
            JSONObject(raw)
        } catch (_: Exception) {
            return
        }
        json.optJSONObject("nicknames")?.let { map ->
            for (key in map.keys()) {
                val cleaned = sanitizeNickname(map.optString(key, ""))
                if (cleaned != null) nicknames[key] = cleaned
            }
        }
        json.optJSONArray("messages")?.let { array ->
            for (i in 0 until array.length()) {
                val obj = array.optJSONObject(i) ?: continue
                val id = obj.optString("id", "").takeIf { it.isNotEmpty() } ?: continue
                val peerId = obj.optString("peer_id", "").takeIf { it.isNotEmpty() } ?: continue
                val direction = when (obj.optString("direction", "")) {
                    "INCOMING" -> Direction.INCOMING
                    "OUTGOING" -> Direction.OUTGOING
                    else -> continue
                }
                val text = if (obj.isNull("text")) continue else (obj.opt("text") as? String ?: continue)
                val timestampMs = (obj.opt("timestamp_ms") as? Number)?.toLong() ?: continue
                messages.add(
                    ChatMessage(
                        id = id,
                        peerId = peerId,
                        direction = direction,
                        text = sanitizeDisplayText(text),
                        timestampMs = timestampMs,
                        plainAfterSecure = obj.optBoolean("plain_after_secure", false),
                        forgottenFromPathweft = obj.optBoolean("forgotten_from_pathweft", false),
                    ),
                )
            }
        }
        if (messages.size > MAX_MESSAGES) {
            messages.subList(0, messages.size - MAX_MESSAGES).clear()
        }
    }

    private fun save() {
        val nickObj = JSONObject()
        for ((peer, name) in nicknames) nickObj.put(peer, name)
        val msgArray = JSONArray()
        for (msg in messages) {
            msgArray.put(
                JSONObject()
                    .put("id", msg.id)
                    .put("peer_id", msg.peerId)
                    .put("direction", msg.direction.name)
                    .put("text", msg.text)
                    .put("timestamp_ms", msg.timestampMs)
                    .put("plain_after_secure", msg.plainAfterSecure)
                    .put("forgotten_from_pathweft", msg.forgottenFromPathweft),
            )
        }
        check(
            store.putString(
                STATE_KEY,
                JSONObject().put("nicknames", nickObj).put("messages", msgArray).toString(),
            ),
        ) { "Could not save local chat history" }
    }

    companion object {
        const val STATE_KEY = "chat_state_v1"
        const val MAX_MESSAGES = 500
        const val MAX_NICKNAME_CODE_POINTS = 32
        const val MAX_TEXT_CODE_POINTS = 512
        private val hidden = setOf(0x061C, 0x200B, 0x200E, 0x200F, 0x2028, 0x2029, 0xFEFF) +
            (0x202A..0x202E) + (0x2066..0x2069)

        fun shortId(id: String): String = if (id.length > 12) "${id.take(12)}…" else id

        fun sanitizeNickname(raw: String): String? =
            sanitizeText(raw, MAX_NICKNAME_CODE_POINTS, keepLines = false).takeIf { it.isNotEmpty() }

        fun sanitizeDisplayText(raw: String): String =
            sanitizeText(raw, MAX_TEXT_CODE_POINTS, keepLines = true)

        private fun sanitizeText(value: String, maxCodePoints: Int, keepLines: Boolean): String {
            val out = StringBuilder()
            var index = 0
            while (index < value.length) {
                val code = value.codePointAt(index)
                index += Character.charCount(code)
                when {
                    code == '\n'.code -> out.append(if (keepLines) '\n' else ' ')
                    code == '\t'.code -> out.append(' ')
                    Character.isISOControl(code) || code in hidden ||
                        Character.getType(code) == Character.SURROGATE.toInt() -> {}
                    else -> out.appendCodePoint(code)
                }
            }
            val lines = ArrayList<String>()
            for (line in out.toString().split('\n')) {
                val trimmed = line.trimEnd()
                if (trimmed.isEmpty() && (lines.isEmpty() || lines.last().isEmpty())) continue
                lines.add(trimmed)
            }
            val text = lines.joinToString("\n").trim()
            if (text.codePointCount(0, text.length) <= maxCodePoints) return text
            return text.substring(0, text.offsetByCodePoints(0, maxCodePoints)).trimEnd() + "…"
        }
    }
}
