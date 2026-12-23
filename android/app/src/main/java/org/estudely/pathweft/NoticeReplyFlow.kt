package org.estudely.pathweft

import org.json.JSONObject
import java.util.concurrent.atomic.AtomicBoolean

/**
 * The reply behind a named notice, as one small flow over three seams so it can be tested on the JVM:
 * [NoticeReplyStore] (the snapshot, kept texts and recent tokens), [NoticeReplySender] (the chat's own send
 * paths) and [NoticeReplyNotifier] (the notice itself). The Android side ([NodeController.replyNotice]) only
 * wires real implementations and runs this on its worker.
 *
 * The principle throughout: a typed reply is either sent once or kept, never lost silently and never both.
 * Kept texts are entries with ids; removal is by id, never by comparing text. The snapshot token is consumed
 * in a committed edit before anything is sent. A successful send removes no kept entry; only a group post that
 * waited for its number check removes the entry it kept when that wait began. A token whose snapshot was
 * replaced or cleared is never sent from, but its text is still kept for its chat via the recent-token list.
 * A "Reply not sent" notice is replaced or cancelled only by its own reply (see [NoticeReplyNotifier]).
 */
internal interface NoticeReplyStore {
    /** The chat_read preferences as one map (the snapshot under [MessageNotice.PREF], its owner under "owner"). */
    fun snapshot(): Map<String, *>

    /** Spend the snapshot: remove it in a committed edit, and drop its recent-token entry. False when not written. */
    fun consume(token: String): Boolean

    /** A snapshot with a different token is saved (a newer notice, whose alert must be left alone). */
    fun newerSnapshot(token: String): Boolean

    fun switchOn(): Boolean

    /** The current owner identity; empty while it is not known (a cold process). */
    fun currentOwner(): String

    /** The recent single-chat token entry for keeping text only, or null. Never used for sending. */
    fun recent(token: String): NoticeReply.Recent?

    /** Drop a recent-token entry without touching any snapshot. */
    fun discardRecent(token: String)

    /** The monotonic clock for the spent-reply window (elapsedRealtime on Android). */
    fun nowMs(): Long

    /** This exact reply (token and text) was spent within the window: a repeated broadcast, not a new reply. */
    fun wasSpent(token: String, text: String, nowMs: Long): Boolean

    /** Remember a spent reply (in memory only), so its double broadcast tells nothing new. */
    fun markSpent(token: String, text: String, nowMs: Long)

    /** Keep a text that could not be sent as a new entry; the result says whether (and under what id) it was kept. */
    fun keep(owner: String, key: ChatKey, text: String): NoticeReply.KeepResult

    /** Remove one kept entry by id (a group post that waited, then queued or was left). */
    fun removeEntry(key: ChatKey, id: String)

    /** The chat was deleted: a late failure for it stores nothing. */
    fun chatGone(key: ChatKey): Boolean

    fun markRead(owner: String, key: ChatKey, ids: Set<String>)
}

internal interface NoticeReplySender {
    fun running(): Boolean

    /** The chat's personal path: the `queue` request. Its reply says whether the message was saved. */
    fun personal(key: ChatKey, text: String): JSONObject

    /**
     * The chat's group path ([NodeController.submitGroupPost], number check included). [checking] fires when the
     * post starts waiting for the number check — posted to another thread, it can run after [done]; the flow
     * guards both under one lock. [done] fires once with its final reply. May throw
     * [java.util.concurrent.RejectedExecutionException] when the worker is busy.
     */
    fun group(key: ChatKey, text: String, checking: () -> Unit, done: (JSONObject) -> Unit)
}

internal interface NoticeReplyNotifier {
    /**
     * "Reply not sent…" for this reply ([token]): replaces the notice only if the showing "Reply not sent"
     * notice belongs to this same reply (or there is none). [kind] picks the true sentence: retry in the chat,
     * the chat is gone, or the text could not be kept.
     */
    fun failedNotice(token: String, kind: NoticeReply.FailureKind)

    /** Cancel the notice, but only if a showing "Reply not sent" notice belongs to this same reply. */
    fun cancelFor(token: String)
}

internal class NoticeReplyFlow(
    private val store: NoticeReplyStore,
    private val sender: NoticeReplySender,
    private val notifier: NoticeReplyNotifier,
) {
    /**
     * One typed reply. [finish] ends the receiver and runs exactly once from here (the Android side also guards).
     * A group post still waiting for its number check finishes when the wait starts; its later answer still
     * marks read or keeps the text.
     */
    fun reply(token: String, text: String, finish: () -> Unit) {
        val finished = AtomicBoolean(false)
        fun fire() { if (finished.compareAndSet(false, true)) finish() }
        val queuedSeen = AtomicBoolean(false)
        var knownKey: ChatKey? = null
        var keepOwner = ""
        fun keepEntry(key: ChatKey): NoticeReply.KeepResult {
            if (keepOwner.isEmpty()) return NoticeReply.KeepResult.Ignored
            return runCatching {
                if (store.chatGone(key)) NoticeReply.KeepResult.Gone else store.keep(keepOwner, key, text)
            }.getOrDefault(NoticeReply.KeepResult.Failed)
        }
        fun notifyFailed(kind: NoticeReply.FailureKind) {
            // A newer notice keeps its alert; our own showing failure notice is replaced only by our own result
            // (the notifier checks the token). The failure sentence carries no name, so it may show even while
            // the names switch is off. Only NOT_KEPT also shows beside a newer alert: it goes on its own notice
            // id, so the newer alert is not removed; without a newer snapshot it also cancels the original
            // message notice, whose spent Reply would otherwise keep spinning.
            if (kind == NoticeReply.FailureKind.NOT_KEPT) {
                runCatching { notifier.failedNotice(token, kind) }
                if (!store.newerSnapshot(token)) runCatching { notifier.cancelFor(token) }
            } else if (!store.newerSnapshot(token)) {
                runCatching { notifier.failedNotice(token, kind) }
            }
        }
        fun consumeSpent(): Boolean {
            val spent = store.consume(token)
            if (spent) store.markSpent(token, text, store.nowMs())
            return spent
        }
        fun failed(key: ChatKey, tryKeep: Boolean = true, gone: Boolean = false) {
            var kind = if (gone) NoticeReply.FailureKind.GONE else NoticeReply.FailureKind.RETRY
            if (tryKeep && !gone) when (keepEntry(key)) {
                is NoticeReply.KeepResult.Kept, NoticeReply.KeepResult.Ignored -> {}
                NoticeReply.KeepResult.Full, NoticeReply.KeepResult.TooLong,
                NoticeReply.KeepResult.Failed -> kind = NoticeReply.FailureKind.NOT_KEPT
                NoticeReply.KeepResult.Gone -> kind = NoticeReply.FailureKind.GONE
            }
            notifyFailed(kind)
        }
        fun sent(key: ChatKey, ids: Set<String>, owner: String) {
            // Even if marking read fails, the reply was queued: end the spinner by cancelling our own notice.
            runCatching { store.markRead(owner, key, ids) }
            if (NoticeReply.afterSend(true, store.newerSnapshot(token), store.switchOn()) ==
                NoticeReply.AfterSend.DISMISS) runCatching { notifier.cancelFor(token) }
        }
        try {
            val saved = store.snapshot()
            val ownerNow = store.currentOwner()
            keepOwner = ownerNow.ifEmpty { NoticeReply.savedOwner(saved) ?: "" }
            when (val valid = NoticeReply.validate(saved, token, store.switchOn(), ownerNow)) {
                is NoticeReply.Validation.Bad -> when (valid.reason) {
                    NoticeReply.Reject.TOKEN -> {
                        // The snapshot was replaced by a newer notice or cleared (Chats opened, switch off):
                        // never send from it, but keep the text for its chat. The newer alert stays untouched.
                        // A recent entry of another (known) owner: send nothing and store nothing.
                        val recent = store.recent(token)
                        if (recent == null) {
                            // Unknown token: spent and forgotten, or typed into a leftover notice. Never drop
                            // silently — say the text was not kept. Blank text shows nothing; the same reply
                            // broadcast again within the window shows nothing either, but the leftover notice
                            // is still removed when there is no newer snapshot.
                            if (text.isNotBlank() && store.wasSpent(token, text, store.nowMs())) {
                                if (!store.newerSnapshot(token)) runCatching { notifier.cancelFor(token) }
                            } else if (text.isNotBlank()) {
                                notifyFailed(NoticeReply.FailureKind.NOT_KEPT)
                            }
                        } else {
                            knownKey = recent.key
                            store.discardRecent(token)
                            store.markSpent(token, text, store.nowMs())
                            if (ownerNow.isNotEmpty() && recent.owner != ownerNow) {
                                failed(recent.key, tryKeep = false, gone = true)
                            } else {
                                if (keepOwner.isEmpty()) keepOwner = recent.owner
                                failed(recent.key)
                            }
                        }
                    }
                    NoticeReply.Reject.MULTI -> {}
                    NoticeReply.Reject.OWNER -> {
                        // A known different identity: send nothing and store nothing.
                        val key = valid.key!!
                        knownKey = key
                        consumeSpent()
                        failed(key, tryKeep = false, gone = true)
                    }
                    else -> {
                        // Switch off since posting, or identity not known yet: do not send. Keep the text
                        // (under the saved owner while the identity is unknown) and say so without any name.
                        val key = valid.key!!
                        knownKey = key
                        consumeSpent()
                        failed(key)
                    }
                }
                is NoticeReply.Validation.Ok -> {
                    val key = valid.key
                    val ids = valid.ids
                    knownKey = key
                    keepOwner = ownerNow
                    if (GroupChat.textProblem(text) != null || !sender.running()) {
                        consumeSpent()
                        failed(key)
                    } else if (!consumeSpent()) {
                        // Not spent, so nothing was sent; the text is kept and the spinner ends below.
                        failed(key)
                    } else if (!key.group) {
                        val result = sender.personal(key, text)
                        if (GroupChat.personalOutcome(result).queued) {
                            queuedSeen.set(true)
                            sent(key, ids, ownerNow)
                        } else {
                            val gone = refusedBecauseGone(result, group = false) || store.chatGone(key)
                            failed(key, tryKeep = !gone, gone = gone)
                        }
                    } else {
                        // One lock for both callbacks: checking is posted to another thread and can run after
                        // the answer. Once handled, checking does nothing; keeping the text and setting the
                        // state happen together inside the lock.
                        val lock = Any()
                        var handled = false
                        var waited = false
                        var waitEntryId: String? = null
                        try {
                            sender.group(key, text, checking = {
                                synchronized(lock) {
                                    if (!handled && !waited) {
                                        waited = true
                                        waitEntryId = (keepEntry(key) as? NoticeReply.KeepResult.Kept)?.id
                                    }
                                }
                                fire()
                            }) { result ->
                                synchronized(lock) {
                                    if (handled) return@group
                                    handled = true
                                    try {
                                        if (GroupChat.outcome(result, retract = false).queued) {
                                            queuedSeen.set(true)
                                            waitEntryId?.let { store.removeEntry(key, it) }
                                            sent(key, ids, ownerNow)
                                        } else {
                                            val gone = refusedBecauseGone(result, group = true) || store.chatGone(key)
                                            // Left (or deleted) meanwhile: the text kept for the wait goes again.
                                            if (gone) waitEntryId?.let { store.removeEntry(key, it) }
                                            // Kept at the wait start is already stored; no wait entry exists
                                            // (never waited, or keeping failed/was full): keep it now instead.
                                            failed(key, tryKeep = waitEntryId == null && !gone, gone = gone)
                                        }
                                    } catch (_: Exception) {
                                        if (!queuedSeen.get()) runCatching {
                                            failed(key, tryKeep = waitEntryId == null)
                                        }
                                    }
                                }
                                fire()
                            }
                        } catch (_: java.util.concurrent.RejectedExecutionException) {
                            synchronized(lock) { failed(key, tryKeep = waitEntryId == null) }
                        }
                    }
                }
            }
        } catch (_: Exception) {
            // Any step failing (before or after the token was spent): keep the text and end the spinner,
            // unless a queued result was already seen — then cancel our own notice and keep/show nothing else.
            if (!queuedSeen.get()) {
                val key = knownKey
                if (key != null) runCatching { failed(key) }
            } else {
                runCatching { notifier.cancelFor(token) }
            }
        }
        fire()
    }

    /** A refusal because the chat is gone or was left: a late failure for it stores nothing. */
    private fun refusedBecauseGone(reply: JSONObject, group: Boolean): Boolean {
        val words = (reply.optString("error") + " " +
            if (group) GroupChat.outcome(reply, retract = false).note else "").lowercase()
        // The node's own answers (crates/pathweft-node): these mean the chat is gone or was left.
        return "not a member" in words || "no longer a member" in words ||
            "no longer a contact" in words || "unknown contact" in words ||
            "recipient has no pinned contact key" in words ||
            "group unavailable to this app" in words || "not a member of this group" in words
    }
}
