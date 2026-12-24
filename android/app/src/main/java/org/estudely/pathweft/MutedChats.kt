package org.estudely.pathweft

import android.annotation.SuppressLint
import android.content.Context
import org.json.JSONArray
import org.json.JSONObject

/**
 * The chats whose message notice is switched off on this phone (D-99): a setting of this phone only — nothing
 * is sent to anybody, and the node never hears of it. The pure [MutedChats] decides; [MutedChatsStore] is the
 * thin locked store behind it, written with committed edits like `ReplyDrafts`.
 */
internal data class MutedChats(
    val owner: String = "",
    val keys: Set<ChatKey> = emptySet(),
) {
    /** Only the owner the list was saved for is muted; another (or an unknown) identity mutes nothing. */
    fun isMuted(owner: String, key: ChatKey): Boolean =
        owner.isNotEmpty() && owner == this.owner && key in keys

    /**
     * [on] mutes or unmutes [key] for [owner]. An empty owner changes nothing. A new owner starts with an empty
     * list: the old owner's mutes are overwritten by this first change, and mute nothing until then.
     */
    fun set(owner: String, key: ChatKey, on: Boolean): MutedChats {
        if (owner.isEmpty()) return this
        val base = if (this.owner == owner) this else MutedChats(owner)
        return base.copy(keys = if (on) base.keys + key else base.keys - key)
    }

    /** The chat was deleted: its mute goes, so a later chat with the same person starts unmuted. */
    fun remove(key: ChatKey): MutedChats =
        if (key in keys) copy(keys = keys - key) else this

    fun encode(): String = JSONObject().put("owner", owner)
        .put("keys", JSONArray(keys.map { it.storageKey }.sorted())).toString()

    companion object {
        /** An unreadable value mutes nothing: a notice too many is better than a missed one. */
        fun decode(encoded: String?): MutedChats = runCatching {
            val saved = JSONObject(encoded ?: return MutedChats())
            val rows = saved.optJSONArray("keys") ?: JSONArray()
            val keys = (0 until rows.length()).mapNotNull { index ->
                val stored = rows.optString(index)
                val id = stored.substringAfter(':', "")
                if (!stored.startsWith("contact:") && !stored.startsWith("group:") || id.isEmpty()) null
                else ChatKey(id, stored.startsWith("group:"))
            }.toSet()
            MutedChats(saved.optString("owner"), keys)
        }.getOrDefault(MutedChats())
    }
}

/**
 * The muted chats on disk: one private preferences file of its own (`chat_mutes`), one value holding the owner
 * and the list — deliberately not `chat_read`, whose clearing on an identity change could wipe a fresh mute.
 * Every operation is synchronised on [lock] and written committed, so a failed write changes nothing. Never logged.
 */
internal object MutedChatsStore {
    private const val PREF = "chat_mutes"
    private const val KEY = "mutes"
    private val lock = Any()

    private fun preferences(context: Context) = context.getSharedPreferences(PREF, Context.MODE_PRIVATE)

    private fun load(context: Context): MutedChats =
        MutedChats.decode(runCatching { preferences(context).getString(KEY, null) }.getOrNull())

    @SuppressLint("ApplySharedPref")
    private fun save(context: Context, mutes: MutedChats): Boolean =
        preferences(context).edit().putString(KEY, mutes.encode()).commit()

    /** Write [next] through, with [previous] written back best-effort when it fails: false means nothing changed. */
    private fun saveOrRevert(context: Context, next: MutedChats, previous: MutedChats): Boolean {
        if (next == previous) return true
        if (save(context, next)) return true
        save(context, previous)
        return false
    }

    /** The chats muted for [owner]; empty for another owner, an unknown one or an unreadable value. */
    fun keys(context: Context, owner: String): Set<ChatKey> = synchronized(lock) {
        if (owner.isEmpty()) emptySet() else load(context).let { if (it.owner == owner) it.keys else emptySet() }
    }

    fun isMuted(context: Context, owner: String, key: ChatKey): Boolean = synchronized(lock) {
        load(context).isMuted(owner, key)
    }

    /** Mute or unmute, committed. False — and nothing changed — for an empty owner or a failed write. */
    fun set(context: Context, owner: String, key: ChatKey, on: Boolean): Boolean = synchronized(lock) {
        if (owner.isEmpty()) return@synchronized false
        val loaded = load(context)
        saveOrRevert(context, loaded.set(owner, key, on), loaded)
    }

    /** The chat was deleted: its mute goes. */
    fun remove(context: Context, key: ChatKey): Boolean = synchronized(lock) {
        val loaded = load(context)
        saveOrRevert(context, loaded.remove(key), loaded)
    }
}
