package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject

/**
 * The inbox space each app channel uses, from the owner's `inbox` listing (E-15): every channel holding
 * messages, including names no app was approved for, and channels whose messages expired since the node
 * started. Plain Kotlin so the row text is tested on the JVM.
 */
internal object AppInboxUse {
    data class Share(val channel: String, val messages: Int, val bytes: Long, val full: Boolean, val expired: Long)

    data class Limits(val shareMessages: Int, val shareBytes: Long, val totalBytes: Long, val placesLeft: Int,
                      val appBytes: Long, val appsFull: Boolean)

    fun shares(listing: JSONObject): List<Share> {
        val rows = listing.optJSONArray("shares") ?: JSONArray()
        return List(rows.length()) { index ->
            val row = rows.getJSONObject(index)
            Share(row.getString("channel"), row.optInt("messages"), row.optLong("bytes"), row.optBoolean("full"),
                row.optLong("expired"))
        }
    }

    fun limits(listing: JSONObject) = Limits(
        listing.optInt("app_share_messages", 16), listing.optLong("app_share_bytes", 512L * 1024),
        listing.optLong("app_total_bytes", 768L * 1024), listing.optInt("app_places_left"),
        listing.optLong("app_bytes"), listing.optBoolean("apps_full"),
    )

    private fun kib(bytes: Long): String = "${(bytes + 1023) / 1024} KiB"

    /** One row: the name, its use against the app's limits, what expired, and whether any app was approved for it. */
    fun describe(share: Share, limits: Limits, approvedApp: Boolean): String {
        val lines = mutableListOf(share.channel)
        val use = "${share.messages} of ${limits.shareMessages} messages · ${kib(share.bytes)} of ${kib(limits.shareBytes)}"
        lines += if (share.full) "$use · full: new messages for it are refused" else use
        if (share.expired > 0) {
            val noun = if (share.expired == 1L) "message" else "messages"
            lines += "${share.expired} $noun deleted after 7 days since Pathweft started"
        }
        if (!approvedApp) lines += "No app here was approved for this name"
        return lines.joinToString("\n")
    }

    /** The line for all apps together; it says so when the shared limit refuses new app messages. */
    fun summary(limits: Limits): String {
        val total = "Apps use ${kib(limits.appBytes)} of ${kib(limits.totalBytes)}; ${limits.placesLeft} app places left"
        return if (limits.appsFull) "$total. New app messages are refused until some are read and deleted." else "$total."
    }
}

/**
 * A saved list of app names whose cleanup is not confirmed yet. A name is saved before the cleanup is tried
 * and removed only once the running node confirmed it, so a stopped network or a killed process only delays
 * the cleanup.
 */
internal abstract class PendingAppNames(private val store: KeyValueStore, private val key: String) {
    // A failed commit can still remove the name in memory. Keep it pending until a write succeeds.
    private val unconfirmed = mutableSetOf<String>()

    @Synchronized fun pending(): List<String> {
        val saved = JSONArray(store.getString(key, "[]")!!)
        return (List(saved.length(), saved::getString) + unconfirmed).distinct()
    }

    /**
     * False if the name could not be saved. A listed name is saved again: Android changes its copy in memory even when
     * the file could not be written.
     */
    @Synchronized fun add(name: String): Boolean {
        require(AppAccessProtocol.isValidChannelName(name)) { "Not an app channel name" }
        return store.putString(key, JSONArray(pending() - name + name).toString())
    }

    @Synchronized fun done(name: String): Boolean {
        val saved = store.putString(key, JSONArray(pending() - name).toString())
        if (saved) unconfirmed.remove(name) else unconfirmed.add(name)
        return saved
    }

    /**
     * May the app that has this [name] now be answered? A pending cleanup runs first. A new installation then cannot
     * read what the old one left, and a later [cleanUp] cannot delete what the new one has saved itself.
     */
    fun clearedFor(name: String, cleanUp: () -> Unit): Boolean {
        if (name in pending()) cleanUp()
        return name !in pending()
    }
}

/** Apps Android reported as uninstalled whose inbox messages and group text are not deleted yet (E-15, D-17). */
internal class RemovedApps(store: KeyValueStore) : PendingAppNames(store, "removed_apps")

/**
 * Apps that were revoked or uninstalled whose waiting outbox entries (queued, in flight, unconfirmed) are not
 * cancelled yet (D-16). Kept apart from [RemovedApps]: a revoked app keeps its inbox messages until they expire
 * (decision 8), and only an uninstall also deletes them. A name added here later approved again does not get
 * its cancelled entries back.
 */
internal class PendingOutboxCancels(store: KeyValueStore) : PendingAppNames(store, "outbox_cancels")
