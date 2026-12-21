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

    val empty get() = rows.length() == 0

    // Keep the entire retained set for each unread chat so that even a cold process
    // can discard obsolete markers first when a chat has reached its storage cap.
    fun include(key: ChatKey, incoming: Set<String>, seen: Set<String>, focused: ChatKey? = null) {
        if (key == focused) return
        if (incoming.any { it !in seen }) {
            rows.put(key.storageKey, JSONArray(incoming))
        }
    }

    fun encode(): String = JSONObject().put("token", token).put("rows", rows).toString()

    companion object {
        const val PREF = "message_notice"

        // Null values remove preferences. Consume the token in the same edit as the reads.
        fun changes(saved: Map<String, *>, token: String, retained: (ChatKey) -> Set<String>?): Map<String, String?> {
            val covered = covered(saved[PREF] as? String, token) ?: return emptyMap()
            return buildMap {
                put(PREF, null)
                for ((key, ids) in covered) {
                    val previous = ChatInbox.ids(JSONArray(saved[key.storageKey] as? String ?: "[]"))
                    put(key.storageKey, ChatInbox.updatedReads(key, previous, ids) { retained(key) ?: ids })
                }
            }
        }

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
