package org.estudely.pathweft

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import org.json.JSONArray
import org.json.JSONObject
import java.util.UUID

/** One private snapshot for the single message alert. The random action also makes
 * each PendingIntent distinct (Android ignores extras when matching intents). */
internal class MessageNotice(val token: String = UUID.randomUUID().toString()) {
    private val rows = JSONObject()
    // The saved name of a covered chat, only while "Show names in notifications" is on. Private to this phone.
    private val names = JSONObject()
    private val sent = JSONObject()

    val empty get() = rows.length() == 0

    fun includeName(key: ChatKey, name: String?) {
        name?.let { names.put(key.storageKey, it) }
    }

    // Keep the entire retained set for each unread chat so that even a cold process
    // can discard obsolete markers first when a chat has reached its storage cap.
    // True when the chat's row was added (its name may then be included too).
    fun include(key: ChatKey, incoming: Set<String>, seen: Set<String>, focused: ChatKey? = null,
                muted: Boolean = false, sentAtMs: Long? = null): Boolean {
        // A muted chat is never covered: it is not named, not counted, not marked read and never offered Reply.
        if (key == focused || muted) return false
        if (incoming.any { it !in seen }) {
            rows.put(key.storageKey, JSONArray(incoming))
            if (sentAtMs != null && sentAtMs > 0) sent.put(key.storageKey, sentAtMs)
            return true
        }
        return false
    }

    fun latestSent(): Long? = sent.keys().asSequence().mapNotNull { sent.optLong(it).takeIf { v -> v > 0 } }.maxOrNull()

    fun encode(): String = JSONObject().put("token", token).put("rows", rows)
        .also { if (names.length() > 0) it.put("names", names) }
        .also { if (sent.length() > 0) it.put("sent", sent) }.toString()

    companion object {
        const val PREF = "message_notice"

        // Null values remove preferences. Consume the token in the same edit as the reads.
        fun changes(saved: Map<String, *>, token: String, retained: (ChatKey) -> Collection<String>?): Map<String, String?> {
            val covered = covered(saved[PREF] as? String, token) ?: return emptyMap()
            return buildMap {
                put(PREF, null)
                for ((key, ids) in covered) {
                    val previous = ChatInbox.ids(JSONArray(saved[key.storageKey] as? String ?: "[]"))
                    val live = retained(key)
                    val kept = live?.toSet() ?: ids
                    put(key.storageKey, ChatInbox.updatedReads(key, previous, ids) { kept })
                }
            }
        }

        /** The latest sending time saved in a snapshot, or null. */
        fun latestSent(encoded: String?): Long? = runCatching {
            val saved = encoded?.let { JSONObject(it).optJSONObject("sent") } ?: return null
            saved.keys().asSequence().mapNotNull { saved.optLong(it).takeIf { v -> v > 0 } }.maxOrNull()
        }.getOrNull()

        /** The saved names in a snapshot, by chat; empty for a snapshot taken with names off (or none saved). */
        fun savedNames(encoded: String?): Map<ChatKey, String> = runCatching {
            val saved = encoded?.let { JSONObject(it).optJSONObject("names") } ?: return emptyMap()
            saved.keys().asSequence().associate {
                ChatKey(it.substringAfter(':'), it.startsWith("group:")) to saved.optString(it)
            }
        }.getOrDefault(emptyMap())

        /** The token a saved snapshot was made with, or null when there is none (or it cannot be read). */
        fun tokenOf(encoded: String?): String? = runCatching {
            encoded?.let { JSONObject(it).optString("token") }?.takeIf { it.isNotEmpty() }
        }.getOrNull()

        /**
         * The snapshot without one chat (its row and name): the re-encoded remainder, or null when no covered
         * chat is left (the notice then goes entirely) or the snapshot cannot be read.
         */
        fun removeChat(encoded: String?, key: ChatKey): String? = runCatching {
            val saved = JSONObject(encoded ?: return null)
            val rows = saved.getJSONObject("rows")
            rows.remove(key.storageKey)
            saved.optJSONObject("names")?.remove(key.storageKey)
            saved.optJSONObject("sent")?.remove(key.storageKey)
            if (rows.length() == 0) null else saved.toString()
        }.getOrNull()

        fun covered(encoded: String?, token: String): Map<ChatKey, Set<String>>? {
            val notice = encoded?.let { JSONObject(it) } ?: return null
            if (notice.getString("token") != token) return null
            val rows = notice.getJSONObject("rows")
            return rows.keys().asSequence().associate {
                ChatKey(it.substringAfter(':'), it.startsWith("group:")) to ChatInbox.ids(rows.getJSONArray(it))
            }
        }
    }
}

class MarkReadReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val token = intent.action ?: return
        val pending = goAsync()
        NodeController.readNotice(context.applicationContext, token) { pending.finish() }
    }
}

/**
 * A "Reply not sent" notice was tapped, swiped away or cleared (its delete intent): clear its mark, so a later
 * result of another reply is not held back by a notice that is no longer showing. Explicit, immutable, not
 * exported; the intent carries only the opaque token as its action.
 */
class ClearFailedReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val token = intent.action ?: return
        ReplyDrafts.clearFailedToken(context.applicationContext, token)
    }
}

/**
 * The Reply action of a named notice (D-96). The intent carries only the snapshot's opaque token as its action;
 * the typed text arrives in the RemoteInput results and is never logged. Sending runs on the controller's worker
 * like [MarkReadReceiver]; a group post waiting for its number check finishes this receiver at once and completes
 * in the background (see NodeController.replyNotice).
 */
class ReplyReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val token = intent.action ?: return
        val text = android.app.RemoteInput.getResultsFromIntent(intent)
            ?.getCharSequence(NoticeReply.REPLY_KEY)?.toString() ?: ""
        val pending = goAsync()
        NodeController.initialize(context)
        NodeController.replyNotice(context.applicationContext, token, text) { pending.finish() }
    }
}
