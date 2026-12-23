package org.estudely.pathweft

import android.annotation.SuppressLint
import android.content.Context
import org.json.JSONObject

/**
 * The "Show names in notifications" switch (D-96): a plain app preference, off by default, off when it cannot be
 * read. While it is on, a notice about exactly one chat may name that chat and offer Reply; it never shows message
 * text. While it is off, the notice is exactly as it was before this switch existed.
 */
internal object NoticeNames {
    private const val PREF = "notice_names"
    private const val KEY = "on"

    /** [read] unreadable counts as off: the privacy promise is the default. */
    fun orOff(read: () -> Boolean): Boolean = runCatching { read() }.getOrDefault(false)

    fun on(context: Context): Boolean =
        orOff { context.getSharedPreferences(PREF, Context.MODE_PRIVATE).getBoolean(KEY, false) }

    /** Committed before the switch moves, so a killed process cannot resurrect it. False when not written. */
    @SuppressLint("ApplySharedPref")
    fun set(context: Context, on: Boolean): Boolean =
        context.getSharedPreferences(PREF, Context.MODE_PRIVATE).edit().putBoolean(KEY, on).commit()
}

/**
 * Pure decisions for the named notice and its Reply, and for a reply text that could not be sent. No Android types:
 * [NoticeReplyTest] checks every case. The Android glue (notification building, the receiver, sending) stays thin.
 */
internal object NoticeReply {
    /** The RemoteInput result key. It names no chat and holds no text until the system fills the reply in. */
    const val REPLY_KEY = "pathweft_reply_text"
    const val MAX_NAME = 40

    /**
     * One line, at most [MAX_NAME] characters (code points, so a surrogate pair is never cut). The cleaning itself
     * is the common [FeedText.clean] (control and direction characters, U+200B, U+FEFF and the rest it drops);
     * only the cap differs, and it is applied here without an ellipsis. Null when nothing usable remains: the chat
     * then keeps the generic notice, without Reply.
     */
    fun cleanName(raw: String?): String? {
        if (raw == null) return null
        val cleaned = FeedText.clean(raw, Int.MAX_VALUE)
        val collapsed = cleaned.split(' ').filter { it.isNotEmpty() }.joinToString(" ")
        if (collapsed.isBlank() || collapsed.codePointCount(0, collapsed.length) <= MAX_NAME)
            return collapsed.ifBlank { null }
        return collapsed.substring(0, collapsed.offsetByCodePoints(0, MAX_NAME)).trimEnd().ifBlank { null }
    }

    enum class TitleKind { GENERIC, FROM, IN, MULTI }

    data class Plan(val kind: TitleKind, val name: String? = null, val chats: Int = 0,
                    val markRead: Boolean = false, val reply: Boolean = false)

    /**
     * What the notice says. Off, a failed snapshot or an unnamed single chat give the generic notice of today (with
     * Mark as read exactly when a token was saved); several chats are counted without names; Reply only for one
     * named chat with a token.
     */
    fun plan(showNames: Boolean, token: String?, snapshotFailed: Boolean,
             coveredNames: List<Pair<ChatKey, String?>>): Plan {
        val mark = token != null
        if (!showNames || snapshotFailed || coveredNames.isEmpty())
            return Plan(TitleKind.GENERIC, chats = coveredNames.size, markRead = mark)
        if (coveredNames.size > 1)
            return Plan(TitleKind.MULTI, chats = coveredNames.size, markRead = mark)
        val (key, rawName) = coveredNames.single()
        val name = cleanName(rawName) ?: return Plan(TitleKind.GENERIC, chats = 1, markRead = mark)
        return Plan(if (key.group) TitleKind.IN else TitleKind.FROM, name, 1, mark, reply = mark)
    }

    enum class NoticeAction { MARK_READ, REPLY }

    /** What the Android side draws for a [Plan]: the title kind and the actions, in order. */
    data class Rendered(val kind: TitleKind, val actions: List<NoticeAction>)

    /** The real titles and actions chosen for [plan] — with the switch off, today's generic notice and actions. */
    fun rendered(plan: Plan?): Rendered {
        if (plan == null) return Rendered(TitleKind.GENERIC, emptyList())
        return Rendered(plan.kind, buildList {
            if (plan.markRead) add(NoticeAction.MARK_READ)
            if (plan.reply) add(NoticeAction.REPLY)
        })
    }

    enum class Reject { TOKEN, MULTI, SWITCH_OFF, OWNER, UNKNOWN_IDENTITY }

    sealed interface Validation {
        data class Ok(val key: ChatKey, val ids: Set<String>) : Validation
        /** [key]/[ids] are known for a single covered chat, so its text can still be kept; null for a wrong token. */
        data class Bad(val reason: Reject, val key: ChatKey? = null, val ids: Set<String>? = null) : Validation
    }

    /**
     * The reply broadcast under the worker: the saved snapshot's token must match and cover exactly one chat, the
     * switch must still be on, and the snapshot must belong to the current owner identity. An empty
     * [currentOwner] means the identity is not known yet (a cold process): that is [Reject.UNKNOWN_IDENTITY],
     * never another owner, and nothing is sent.
     */
    fun validate(saved: Map<String, *>, token: String, showNamesOn: Boolean, currentOwner: String): Validation {
        val covered = runCatching {
            MessageNotice.covered(saved[MessageNotice.PREF] as? String, token)
        }.getOrNull() ?: return Validation.Bad(Reject.TOKEN)
        if (covered.size > 1) return Validation.Bad(Reject.MULTI)
        val (key, ids) = covered.entries.singleOrNull()?.let { it.key to it.value }
            ?: return Validation.Bad(Reject.TOKEN)
        if (!showNamesOn) return Validation.Bad(Reject.SWITCH_OFF, key, ids)
        if (currentOwner.isEmpty()) return Validation.Bad(Reject.UNKNOWN_IDENTITY, key, ids)
        val savedOwner = saved["owner"] as? String
        if (savedOwner.isNullOrEmpty() || savedOwner != currentOwner)
            return Validation.Bad(Reject.OWNER, key, ids)
        return Validation.Ok(key, ids)
    }

    /** The owner a snapshot was saved under (chat_read "owner"); null when none was saved. */
    fun savedOwner(saved: Map<String, *>): String? = (saved["owner"] as? String)?.takeIf { it.isNotEmpty() }

    enum class AfterSend { DISMISS, KEEP_NEWER, POST_FAILED, CANCEL }

    /**
     * After a reply attempt whose token was consumed. A newer snapshot (a message that arrived meanwhile) keeps its
     * alert and is never replaced or cancelled here; a failure is shown only while the switch is still on.
     */
    fun afterSend(queued: Boolean, newerSnapshot: Boolean, switchOn: Boolean): AfterSend = when {
        queued && newerSnapshot -> AfterSend.KEEP_NEWER
        queued -> AfterSend.DISMISS
        newerSnapshot -> AfterSend.KEEP_NEWER
        switchOn -> AfterSend.POST_FAILED
        else -> AfterSend.CANCEL
    }

    /** Into the chat's write box: only when it is empty. Shown reports whether [draft] was put there. */
    fun fillForBox(box: String, draft: String?): Pair<String, Boolean> =
        if (box.isEmpty() && draft != null) draft to true else box to false

    /** What storing a reply text did. [Kept] carries the entry's id, so it can later be removed by id. */
    sealed interface KeepResult {
        data class Kept(val id: String) : KeepResult
        /** The chat already keeps the most texts: nothing was stored, and the owner is told so. */
        object Full : KeepResult
        /** Over [MAX_ENTRY_BYTES] of UTF-8: never cut, so nothing was stored, and the owner is told so. */
        object TooLong : KeepResult
        /** Storing threw (for a text that could not be sent): nothing was stored, and the owner is told so. */
        object Failed : KeepResult
        /** Blank text, or no owner to store under: nothing was stored. */
        object Ignored : KeepResult
        /** The chat was deleted (or left): nothing is stored for it. */
        object Gone : KeepResult
    }

    /** Which "Reply not sent" a failure shows. [RETRY] invites opening the chat; the others must not. */
    enum class FailureKind { RETRY, GONE, NOT_KEPT }

    const val MAX_ENTRIES = 8

    /** One entry may be up to this many bytes of UTF-8. A kept text is stored whole, never cut. */
    const val MAX_ENTRY_BYTES = 8 * 1024

    /**
     * Save [next] through [write]: true only when [next] was saved (or there was nothing to save). When the
     * first write fails, [previous] is written back best-effort so memory equals what is stored — and the
     * result is still false: the new value was lost, whatever the restore did.
     */
    fun savedOrReverted(previous: Drafts, next: Drafts, write: (Drafts) -> Boolean): Boolean {
        if (next == previous) return true
        if (write(next)) return true
        write(previous)
        return false
    }

    /**
     * A result may cancel or replace a "Reply not sent" notice only when that notice belongs to the same reply
     * (or no such notice is showing). [shownFor] is the token the showing failure notice belongs to, if any.
     */
    fun ownsShownNotice(shownFor: String?, token: String): Boolean = shownFor == null || shownFor == token

    /**
     * Reply texts that could not be sent: a list of entries with ids per chat, kept on this phone under the owner
     * identity they were written for. A text is either sent once or kept, never both, and removal is always by
     * entry id, never by comparing text. Entries are joined with new lines only when the write box is filled.
     * Blank text is never stored; at most [MAX_ENTRIES] entries a chat, each at most [MAX_ENTRY_BYTES] of UTF-8
     * and always whole (a longer text is not kept at all, and the owner is told).
     * A different owner empties the store. (Format v2; what the earlier format saved is dropped cleanly — it was
     * never released.)
     */
    internal data class Drafts(
        val owner: String = "",
        val entries: Map<String, List<Entry>> = emptyMap(),
    ) {
        data class Entry(val id: String, val text: String)

        fun put(owner: String, key: ChatKey, text: String, id: String): Pair<Drafts, KeepResult> {
            if (text.isBlank() || owner.isEmpty() || id.isEmpty()) return this to KeepResult.Ignored
            if (text.toByteArray(Charsets.UTF_8).size > MAX_ENTRY_BYTES) return this to KeepResult.TooLong
            val entry = Entry(id, text)
            if (this.owner != owner) return Drafts(owner, mapOf(key.storageKey to listOf(entry))) to KeepResult.Kept(id)
            val kept = entries[key.storageKey].orEmpty()
            if (kept.size >= MAX_ENTRIES) return this to KeepResult.Full
            if (kept.any { it.id == id }) return this to KeepResult.Kept(id)
            return copy(entries = entries + (key.storageKey to kept + entry)) to KeepResult.Kept(id)
        }

        /** Read and remove together (the write box fill). An owner change (known, different) clears the store. */
        fun take(owner: String, key: ChatKey): Pair<Drafts, List<Entry>> = when {
            owner.isEmpty() -> this to emptyList()
            this.owner != owner -> Drafts(owner) to emptyList()
            else -> copy(entries = entries - key.storageKey) to entries[key.storageKey].orEmpty()
        }

        /** Put taken entries back (the box could not take them after all), keeping their ids and order first. */
        fun restore(owner: String, key: ChatKey, taken: List<Entry>): Drafts {
            if (owner.isEmpty() || taken.isEmpty()) return this
            if (this.owner != owner) return Drafts(owner, mapOf(key.storageKey to taken.take(MAX_ENTRIES)))
            val existing = entries[key.storageKey].orEmpty()
            val merged = (taken.filter { candidate -> existing.none { it.id == candidate.id } } + existing)
                .takeLast(MAX_ENTRIES)
            return copy(entries = entries + (key.storageKey to merged))
        }

        fun remove(key: ChatKey): Drafts =
            if (key.storageKey in entries) copy(entries = entries - key.storageKey) else this

        /** Remove one entry by id; the chat's other entries stay. */
        fun removeEntry(key: ChatKey, id: String): Drafts {
            val kept = entries[key.storageKey] ?: return this
            val next = kept.filter { it.id != id }
            return if (next.size == kept.size) this
            else if (next.isEmpty()) copy(entries = entries - key.storageKey)
            else copy(entries = entries + (key.storageKey to next))
        }

        /** The chat was deleted: its kept texts go. */
        fun forget(key: ChatKey): Drafts = remove(key)

        fun encode(): String = JSONObject().put("owner", owner)
            .put("entries", JSONObject(entries.mapValues { (_, kept) ->
                org.json.JSONArray(kept.map { JSONObject().put("id", it.id).put("text", it.text) })
            })).toString()

        companion object {
            fun decode(encoded: String?): Drafts = runCatching {
                val saved = JSONObject(encoded ?: "{}")
                val rows = saved.optJSONObject("entries") ?: JSONObject()
                val entries = rows.keys().asSequence().associateWith { stored ->
                    val list = rows.optJSONArray(stored) ?: org.json.JSONArray()
                    (0 until list.length()).mapNotNull { index ->
                        val row = list.optJSONObject(index) ?: return@mapNotNull null
                        val id = row.optString("id")
                        val text = row.optString("text")
                        if (id.isEmpty() || text.isBlank()) null else Entry(id, text)
                    }.takeLast(MAX_ENTRIES)
                }.filterValues { it.isNotEmpty() }
                Drafts(saved.optString("owner"), entries)
            }.getOrDefault(Drafts())
        }
    }

    /**
     * Chats the owner deleted, in memory only (never written to disk): a late reply failure for one stores
     * nothing, until the chat exists again and is unforgotten. A process restart therefore forgets this list.
     */
    internal class ForgottenChats {
        private val keys = mutableSetOf<String>()

        @Synchronized fun forget(key: ChatKey) { keys += key.storageKey }
        @Synchronized fun unforget(keysToRestore: Collection<ChatKey>) {
            keysToRestore.forEach { keys -= it.storageKey }
        }
        @Synchronized fun isForgotten(key: ChatKey): Boolean = key.storageKey in keys
        @Synchronized fun clear() { keys.clear() }
    }

    /**
     * The last few spent reply tokens with the hash of their text, in memory only. The same reply broadcast
     * again within [WINDOW_MS] (on the caller's clock, elapsedRealtime on Android) is recognised by this and
     * quietly ignored; the same token with different text (typed into a leftover notice), or the same text
     * after the window, is not in here and is told so instead of being dropped.
     */
    internal class SpentReplies {
        private data class Spent(val token: String, val hash: String, val atMs: Long)

        private val entries = mutableListOf<Spent>()

        @Synchronized fun remember(token: String, text: String, nowMs: Long) {
            entries.removeAll { it.token == token }
            entries += Spent(token, hash(text), nowMs)
            while (entries.size > MAX_SPENT) entries.removeAt(0)
        }

        @Synchronized fun wasSpent(token: String, text: String, nowMs: Long): Boolean =
            entries.any { it.token == token && it.hash == hash(text) && nowMs - it.atMs in 0..WINDOW_MS }

        private fun hash(text: String): String =
            java.security.MessageDigest.getInstance("SHA-256")
                .digest(text.toByteArray(Charsets.UTF_8))
                .joinToString("") { "%02x".format(it) }

        companion object {
            const val MAX_SPENT = 8
            const val WINDOW_MS = 2_000L
        }
    }

    /** One recent single-chat notice token: enough to keep a late reply's text for its chat, never to send. */
    data class Recent(val token: String, val key: ChatKey, val owner: String)

    /** The last few single-chat tokens, newest last. At most [MAX_RECENT]; a token is spent when it is consumed. */
    internal data class Recents(val entries: List<Recent> = emptyList()) {
        fun put(recent: Recent): Recents =
            copy(entries = (entries.filter { it.token != recent.token } + recent).takeLast(MAX_RECENT))

        fun find(token: String): Recent? = entries.lastOrNull { it.token == token }

        fun removeToken(token: String): Recents = copy(entries = entries.filter { it.token != token })

        fun removeKey(key: ChatKey): Recents = copy(entries = entries.filter { it.key != key })

        fun encode(): String = org.json.JSONArray(entries.map { recent ->
            JSONObject().put("token", recent.token).put("key", recent.key.storageKey).put("owner", recent.owner)
        }).toString()

        companion object {
            const val MAX_RECENT = 8

            fun decode(encoded: String?): Recents = runCatching {
                val rows = org.json.JSONArray(encoded ?: "[]")
                Recents((0 until rows.length()).mapNotNull { index ->
                    val row = rows.optJSONObject(index) ?: return@mapNotNull null
                    val stored = row.optString("key")
                    val token = row.optString("token")
                    val owner = row.optString("owner")
                    if (stored.isEmpty() || token.isEmpty() || owner.isEmpty()) null
                    else Recent(token, ChatKey(stored.substringAfter(':'), stored.startsWith("group:")), owner)
                }.takeLast(MAX_RECENT))
            }.getOrDefault(Recents())
        }
    }
}

/**
 * The kept reply texts and recent notice tokens on disk: one private preferences file, written with committed
 * edits (a text that could not be sent must survive the process). Every operation is synchronised on [lock]:
 * the worker, the chat screen and the Settings screen all reach this store. Forgotten (deleted) chats are held
 * in memory only, never written. Never logged.
 */
internal object ReplyDrafts {
    private const val PREF = "reply_drafts"
    private const val KEY = "drafts"
    private const val RECENT = "recent_tokens"
    private const val FAILED = "failed_token"
    private val lock = Any()
    private val forgottenChats = NoticeReply.ForgottenChats()

    private fun preferences(context: Context) = context.getSharedPreferences(PREF, Context.MODE_PRIVATE)

    private fun load(context: Context): NoticeReply.Drafts =
        NoticeReply.Drafts.decode(runCatching { preferences(context).getString(KEY, null) }.getOrNull())

    private fun loadRecents(context: Context): NoticeReply.Recents =
        NoticeReply.Recents.decode(runCatching { preferences(context).getString(RECENT, null) }.getOrNull())

    @SuppressLint("ApplySharedPref")
    private fun save(context: Context, drafts: NoticeReply.Drafts): Boolean =
        preferences(context).edit().putString(KEY, drafts.encode()).commit()

    @SuppressLint("ApplySharedPref")
    private fun saveRecents(context: Context, recents: NoticeReply.Recents): Boolean =
        preferences(context).edit().putString(RECENT, recents.encode()).commit()

    /** Write [next] through the pure [NoticeReply.savedOrReverted]: true only when [next] was saved. */
    private fun saveOrRevert(context: Context, next: NoticeReply.Drafts, previous: NoticeReply.Drafts): Boolean =
        NoticeReply.savedOrReverted(previous, next) { save(context, it) }

    fun put(context: Context, owner: String, key: ChatKey, text: String): NoticeReply.KeepResult =
        synchronized(lock) {
            if (text.isBlank() || owner.isEmpty()) return@synchronized NoticeReply.KeepResult.Ignored
            if (forgottenChats.isForgotten(key)) return@synchronized NoticeReply.KeepResult.Gone
            val loaded = load(context)
            val id = java.util.UUID.randomUUID().toString()
            val (next, result) = loaded.put(owner, key, text, id)
            // A write that failed is not Kept, however the new value looked in memory.
            if (next != loaded && !saveOrRevert(context, next, loaded)) NoticeReply.KeepResult.Failed else result
        }

    /** Read and remove together (the write box fill), so a shown text is never kept as well as shown. */
    fun take(context: Context, owner: String, key: ChatKey): List<NoticeReply.Drafts.Entry> =
        synchronized(lock) {
            val loaded = load(context)
            val (next, taken) = loaded.take(owner, key)
            if (next != loaded) save(context, next)
            taken
        }

    /** Put taken entries back when the text could not go into the write box after all. */
    fun restore(context: Context, owner: String, key: ChatKey,
                taken: List<NoticeReply.Drafts.Entry>): Boolean = synchronized(lock) {
        if (forgottenChats.isForgotten(key)) return@synchronized true
        val loaded = load(context)
        val next = loaded.restore(owner, key, taken)
        saveOrRevert(context, next, loaded)
    }

    fun remove(context: Context, key: ChatKey): Boolean = synchronized(lock) {
        val loaded = load(context)
        val next = loaded.remove(key)
        if (next != loaded) save(context, next) else true
    }

    /** Remove one kept entry by id (a group post that waited for its number check, then queued). */
    fun removeEntry(context: Context, key: ChatKey, id: String): Boolean = synchronized(lock) {
        val loaded = load(context)
        val next = loaded.removeEntry(key, id)
        if (next != loaded) save(context, next) else true
    }

    /** The chat was deleted: drop its kept texts and recent tokens, and keep nothing new for it (in memory). */
    fun forget(context: Context, key: ChatKey): Boolean = synchronized(lock) {
        forgottenChats.forget(key)
        val drafts = load(context)
        val nextDrafts = drafts.forget(key)
        val recents = loadRecents(context)
        val nextRecents = recents.removeKey(key)
        val savedDrafts = if (nextDrafts != drafts) save(context, nextDrafts) else true
        val savedRecents = if (nextRecents != recents) saveRecents(context, nextRecents) else true
        savedDrafts && savedRecents
    }

    /** These chats exist again (seen in a snapshot): a late failure may keep text for them once more. */
    fun unforget(context: Context, keys: Collection<ChatKey>) {
        synchronized(lock) { forgottenChats.unforget(keys) }
    }

    fun isForgotten(context: Context, key: ChatKey): Boolean =
        synchronized(lock) { forgottenChats.isForgotten(key) }

    fun addRecent(context: Context, recent: NoticeReply.Recent): Boolean = synchronized(lock) {
        if (recent.token.isEmpty() || recent.owner.isEmpty()) return@synchronized true
        val loaded = loadRecents(context)
        val next = loaded.put(recent)
        if (next != loaded) saveRecents(context, next) else true
    }

    fun recent(context: Context, token: String): NoticeReply.Recent? =
        synchronized(lock) { loadRecents(context).find(token) }

    fun removeRecent(context: Context, token: String): Boolean = synchronized(lock) {
        val loaded = loadRecents(context)
        val next = loaded.removeToken(token)
        if (next != loaded) saveRecents(context, next) else true
    }

    /** The token the showing "Reply not sent" notice (id 3) belongs to, if any, so results only touch their own.
     * (The not-kept notice on its own id carries no mark: every not-kept reply shows its notice.) */
    fun failedToken(context: Context): String? = synchronized(lock) {
        runCatching { preferences(context).getString(FAILED, null) }.getOrNull()?.takeIf { it.isNotEmpty() }
    }

    @SuppressLint("ApplySharedPref")
    fun setFailedToken(context: Context, token: String?) {
        synchronized(lock) {
            val editor = preferences(context).edit()
            if (token == null) editor.remove(FAILED) else editor.putString(FAILED, token)
            editor.commit()
        }
    }

    /** The notice went away (tapped, swiped, cleared): its mark goes too, only if it is still this reply's. */
    @SuppressLint("ApplySharedPref")
    fun clearFailedToken(context: Context, token: String) {
        synchronized(lock) {
            if (runCatching { preferences(context).getString(FAILED, null) }.getOrNull() == token)
                preferences(context).edit().remove(FAILED).commit()
        }
    }

    @SuppressLint("ApplySharedPref")
    fun clearAll(context: Context): Boolean = synchronized(lock) {
        forgottenChats.clear()
        preferences(context).edit().clear().commit()
    }
}
