package org.estudely.pathweft

import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test
import java.util.concurrent.RejectedExecutionException

/**
 * The reply flow (D-96 review fixes) over fake seams: consume-before-send, sent once or kept (by entry id),
 * never both. The fake store uses the real [NoticeReply.Drafts]/[NoticeReply.Recents] rules.
 */
class NoticeReplyFlowTest {
    private val personal = ChatKey("contact", false)
    private val group = ChatKey("group", true)
    private val owner = "owner-one"

    private class FakeStore(
        var saved: Map<String, Any?>,
        var ownerNow: String = "owner-one",
        var switch: Boolean = true,
    ) : NoticeReplyStore {
        var drafts = NoticeReply.Drafts()
        var recents = NoticeReply.Recents()
        val spent = NoticeReply.SpentReplies()
        val forgotten = NoticeReply.ForgottenChats()
        var events = mutableListOf<String>()
        var consumeResult = true
        var failOn: String? = null
        var marked = mutableListOf<Triple<String, ChatKey, Set<String>>>()
        private var nextId = 0

        fun kept(key: ChatKey): String? =
            drafts.entries[key.storageKey]?.joinToString("\n") { it.text }
        fun keptIds(key: ChatKey): List<String> = drafts.entries[key.storageKey].orEmpty().map { it.id }

        override fun snapshot(): Map<String, *> {
            if (failOn == "snapshot") throw RuntimeException("snapshot unreadable")
            events += "snapshot"
            return saved
        }
        override fun consume(token: String): Boolean {
            events += "consume"
            if (!consumeResult) return false
            saved = saved - MessageNotice.PREF
            recents = recents.removeToken(token)
            return true
        }
        override fun newerSnapshot(token: String): Boolean =
            MessageNotice.tokenOf(saved[MessageNotice.PREF] as? String) != null &&
                MessageNotice.tokenOf(saved[MessageNotice.PREF] as? String) != token
        override fun switchOn(): Boolean = switch
        override fun currentOwner(): String = ownerNow
        override fun recent(token: String): NoticeReply.Recent? = recents.find(token)
        override fun discardRecent(token: String) {
            events += "discardRecent"
            recents = recents.removeToken(token)
        }
        var nowMsValue = 0L
        override fun nowMs(): Long = nowMsValue
        override fun wasSpent(token: String, text: String, nowMs: Long): Boolean =
            spent.wasSpent(token, text, nowMs)
        override fun markSpent(token: String, text: String, nowMs: Long) { spent.remember(token, text, nowMs) }
        override fun keep(owner: String, key: ChatKey, text: String): NoticeReply.KeepResult {
            if (failOn == "keep") throw RuntimeException("keep failed")
            events += "keep"
            if (forgotten.isForgotten(key)) return NoticeReply.KeepResult.Gone
            nextId++
            val (next, result) = drafts.put(owner, key, text, "e$nextId")
            drafts = next
            return result
        }
        override fun removeEntry(key: ChatKey, id: String) {
            events += "removeEntry"
            drafts = drafts.removeEntry(key, id)
        }
        override fun chatGone(key: ChatKey): Boolean = forgotten.isForgotten(key)
        override fun markRead(owner: String, key: ChatKey, ids: Set<String>) {
            if (failOn == "markRead") throw RuntimeException("mark failed")
            events += "markRead"
            marked += Triple(owner, key, ids)
        }
        fun seedKept(key: ChatKey, text: String, id: String) {
            drafts = drafts.put(ownerNow, key, text, id).first
        }
    }

    private class FakeSender(private val events: MutableList<String>) : NoticeReplySender {
        var isRunning = true
        var personalReply = JSONObject("""{"ok":true,"result":{"message_id":"out1"}}""")
        var personalCalls = 0
        var groupCalls = 0
        var throwPersonal = false
        var busyGroup = false
        var groupMode = "queued" // queued | checking | error | lateChecking
        var laterDone: ((JSONObject) -> Unit)? = null
        var laterChecking: (() -> Unit)? = null

        var queuedGroup = JSONObject("""{"ok":true,"result":{"queued":true,"fanout_copies":2}}""")
        var errorGroup = JSONObject("""{"ok":false,"error":"Group chat unavailable"}""")

        override fun running(): Boolean = isRunning
        override fun personal(key: ChatKey, text: String): JSONObject {
            events += "send"
            personalCalls++
            if (throwPersonal) throw RuntimeException("send blew up")
            return personalReply
        }
        override fun group(key: ChatKey, text: String, checking: () -> Unit, done: (JSONObject) -> Unit) {
            events += "send"
            groupCalls++
            if (busyGroup) throw RejectedExecutionException("busy")
            when (groupMode) {
                "queued" -> done(queuedGroup)
                "error" -> done(errorGroup)
                "lateChecking" -> { laterDone = done; laterChecking = checking }
                else -> { checking(); laterDone = done }
            }
        }
        fun completeWith(reply: JSONObject) { laterDone?.invoke(reply) }
        fun fireLateChecking() { laterChecking?.invoke() }
    }

    /** A tiny fake main handler: delayed tasks run only when the test advances the clock. */
    private class FakeHandler {
        var now = 0L
        private val tasks = mutableListOf<Pair<Long, () -> Unit>>()
        fun postDelayed(ms: Long, task: () -> Unit) { tasks += now + ms to task }
        fun advanceBy(ms: Long) {
            val until = now + ms
            while (true) {
                val due = tasks.filter { it.first <= until }.minByOrNull { it.first } ?: break
                tasks.remove(due)
                now = due.first
                due.second()
            }
            now = until
        }
        fun pending(): Int = tasks.size
    }

    /**
     * Mirrors ChatNotifications on Android 17: a plain cancel of a direct-replied notice is prevented and the
     * old notice put back (an update enqueued just before is only posted ~200 ms later). Removal therefore
     * cancels at once, posts a silent update after 400 ms when id 3 still shows and no newer id-3 post by us
     * intervened, and cancels again 600 ms after that, repeating once. Below API 35 the plain cancel suffices.
     */
    private class FakeNotifier(private val events: MutableList<String>) : NoticeReplyNotifier {
        var failFailedNotice = false
        var apiLevel = 35
        val handler = FakeHandler()
        var showing = mutableMapOf<Int, String?>() // notification id -> owning token (null = a normal notice)
        var directReplied = mutableSetOf<Int>()
        private var updateApplied = false
        private var id3Posts = 0
        private var removalGeneration = 0
        var postedIds = mutableListOf<Int>()
        var kinds = mutableListOf<NoticeReply.FailureKind>()

        /** Android's plain cancel: prevented (old notice put back) while a direct reply is un-updated. */
        fun plainCancel(id: Int) {
            events += "plainCancel:$id"
            if (id == 3 && apiLevel >= 35 && 3 in directReplied && !updateApplied) return
            showing.remove(id)
            if (id == 3) {
                directReplied.remove(3)
                updateApplied = false
            }
        }

        private fun postUpdate() {
            events += "update:3"
            handler.postDelayed(200) {
                updateApplied = true
                directReplied.remove(3)
            }
        }

        private fun updateThenCancel(generation: Int, posts: Int, round: Int) {
            if (generation != removalGeneration || posts != id3Posts) return
            if (3 !in showing) return
            postUpdate()
            handler.postDelayed(600) { cancelAgain(generation, posts, round) }
        }

        private fun cancelAgain(generation: Int, posts: Int, round: Int) {
            if (generation != removalGeneration || posts != id3Posts) return
            plainCancel(3)
            if (round >= 2) return
            handler.postDelayed(600) {
                if (generation != removalGeneration || posts != id3Posts) return@postDelayed
                if (3 !in showing) return@postDelayed
                updateThenCancel(generation, posts, round + 1)
            }
        }

        /** ChatNotifications.cancelMessage: cancel at once, then the delayed sequence from API 35. */
        fun removeMessage() {
            val generation = ++removalGeneration
            val posts = id3Posts
            plainCancel(3)
            if (apiLevel < 35) return
            handler.postDelayed(400) { updateThenCancel(generation, posts, 1) }
        }

        /** A newer real notice posted on id 3 (raises the post counter, like the real thing). */
        fun postNormal(token: String) {
            id3Posts++
            showing[3] = token
            directReplied.remove(3)
            updateApplied = false
            postedIds += 3
        }

        override fun failedNotice(token: String, kind: NoticeReply.FailureKind) {
            events += "failedNotice"
            if (failFailedNotice) throw RuntimeException("notify failed")
            val id = if (kind == NoticeReply.FailureKind.NOT_KEPT) 6 else 3
            if (kind != NoticeReply.FailureKind.NOT_KEPT &&
                !NoticeReply.ownsShownNotice(showing[3], token)) return
            if (id == 3) id3Posts++
            showing[id] = token
            if (id == 3) {
                directReplied.remove(3)
                updateApplied = false
            }
            postedIds += id
            kinds += kind
        }
        override fun cancelFor(token: String) {
            events += "cancelFor"
            if (!NoticeReply.ownsShownNotice(showing[3], token)) return
            removeMessage()
        }
    }

    private fun noticeFor(key: ChatKey, vararg ids: String): MessageNotice =
        MessageNotice().also { it.include(key, ids.toSet(), emptySet()); it.includeName(key, "Anna") }

    private fun storeFor(notice: MessageNotice): FakeStore =
        FakeStore(mapOf(MessageNotice.PREF to notice.encode(), "owner" to owner))

    private fun flow(store: FakeStore, sender: FakeSender, notifier: FakeNotifier) =
        NoticeReplyFlow(store, sender, notifier)

    @Test fun consumeHappensBeforeSendAndSuccessKeepsEarlierEntry() {
        val notice = noticeFor(personal, "m1", "m2")
        val store = storeFor(notice)
        store.seedKept(personal, "earlier failed text", "seed1")
        val sender = FakeSender(store.events)
        var finishes = 0
        flow(store, sender, FakeNotifier(store.events)).reply(notice.token, "reply text") { finishes++ }
        assertEquals(listOf("snapshot", "consume", "send", "markRead", "cancelFor", "plainCancel:3"), store.events)
        assertEquals(listOf(Triple(owner, personal, setOf("m1", "m2"))), store.marked)
        // A successful reply removes no earlier kept entry.
        assertEquals("earlier failed text", store.kept(personal))
        assertEquals(1, finishes)
        assertNull(store.saved[MessageNotice.PREF])
    }

    @Test fun failedPersonalKeepsNewEntryAndShowsRetryNotice() {
        val notice = noticeFor(personal, "m1")
        val store = storeFor(notice)
        store.seedKept(personal, "earlier", "seed1")
        val sender = FakeSender(store.events).apply {
            personalReply = JSONObject("""{"ok":false,"error":"outbox full"}""")
        }
        val notifier = FakeNotifier(store.events)
        flow(store, sender, notifier).reply(notice.token, "reply text") {}
        assertEquals("earlier\nreply text", store.kept(personal))
        assertTrue(store.marked.isEmpty())
        assertEquals(listOf(NoticeReply.FailureKind.RETRY), notifier.kinds)
    }

    @Test fun unconfirmedConsumeKeepsTextWithoutSending() {
        val notice = noticeFor(personal, "m1")
        val store = storeFor(notice).apply { consumeResult = false }
        val sender = FakeSender(store.events)
        val notifier = FakeNotifier(store.events)
        flow(store, sender, notifier).reply(notice.token, "reply text") {}
        assertEquals(0, sender.personalCalls)
        assertEquals("reply text", store.kept(personal))
        assertEquals(listOf(NoticeReply.FailureKind.RETRY), notifier.kinds)
    }

    @Test fun exceptionWhileSendingKeepsTextAndEndsSpinner() {
        val notice = noticeFor(personal, "m1")
        val store = storeFor(notice)
        val sender = FakeSender(store.events).apply { throwPersonal = true }
        var finishes = 0
        flow(store, sender, FakeNotifier(store.events)).reply(notice.token, "reply text") { finishes++ }
        assertEquals("reply text", store.kept(personal))
        assertTrue("failedNotice" in store.events)
        assertEquals(1, finishes)
    }

    @Test fun exceptionReadingSnapshotSendsNothingAndFinishes() {
        val notice = noticeFor(personal, "m1")
        val store = storeFor(notice).apply { failOn = "snapshot" }
        val sender = FakeSender(store.events)
        var finishes = 0
        flow(store, sender, FakeNotifier(store.events)).reply(notice.token, "reply text") { finishes++ }
        assertEquals(0, sender.personalCalls)
        assertEquals(1, finishes)
        assertNull(store.kept(personal))
    }

    @Test fun exceptionKeepingTextGivesTheNotKeptSentence() {
        val notice = noticeFor(personal, "m1")
        val store = storeFor(notice).apply { failOn = "keep" }
        val sender = FakeSender(store.events).apply {
            personalReply = JSONObject("""{"ok":false,"error":"busy"}""")
        }
        val notifier = FakeNotifier(store.events)
        var finishes = 0
        flow(store, sender, notifier).reply(notice.token, "reply text") { finishes++ }
        assertEquals(listOf(NoticeReply.FailureKind.NOT_KEPT), notifier.kinds)
        assertEquals(listOf(6), notifier.postedIds)
        assertEquals(1, finishes)
    }

    @Test fun exceptionShowingFailedNoticeStillFinishes() {
        val notice = noticeFor(personal, "m1")
        val store = storeFor(notice)
        val sender = FakeSender(store.events).apply {
            personalReply = JSONObject("""{"ok":false,"error":"busy"}""")
        }
        val notifier = FakeNotifier(store.events).apply { failFailedNotice = true }
        var finishes = 0
        flow(store, sender, notifier).reply(notice.token, "reply text") { finishes++ }
        assertEquals("reply text", store.kept(personal))
        assertEquals(1, finishes)
    }

    @Test fun exceptionMarkingReadAfterQueuedStillCancelsNotice() {
        val notice = noticeFor(personal, "m1")
        val store = storeFor(notice).apply { failOn = "markRead" }
        val sender = FakeSender(store.events)
        var finishes = 0
        flow(store, sender, FakeNotifier(store.events)).reply(notice.token, "reply text") { finishes++ }
        // The message was queued: not kept again, no failure notice, but the spinner ends by cancelling.
        assertNull(store.kept(personal))
        assertFalse("failedNotice" in store.events)
        assertTrue("cancelFor" in store.events)
        assertEquals(1, finishes)
    }

    @Test fun busyWorkerOnGroupKeepsTextAndShowsFailedNotice() {
        val notice = noticeFor(group, "m1")
        val store = storeFor(notice)
        val sender = FakeSender(store.events).apply { busyGroup = true }
        flow(store, sender, FakeNotifier(store.events)).reply(notice.token, "reply text") {}
        assertEquals("reply text", store.kept(group))
        assertTrue("failedNotice" in store.events)
        assertTrue(store.marked.isEmpty())
    }

    @Test fun numberCheckWaitKeepsEntryThenSuccessRemovesOnlyIt() {
        val notice = noticeFor(group, "m1")
        val store = storeFor(notice)
        store.seedKept(group, "earlier", "seed1")
        val sender = FakeSender(store.events).apply { groupMode = "checking" }
        var finishes = 0
        flow(store, sender, FakeNotifier(store.events)).reply(notice.token, "reply text") { finishes++ }
        assertEquals(1, finishes)
        assertEquals("earlier\nreply text", store.kept(group))
        assertTrue(store.marked.isEmpty())
        sender.completeWith(sender.queuedGroup)
        assertEquals(listOf(Triple(owner, group, setOf("m1"))), store.marked)
        assertEquals("earlier", store.kept(group))
        assertTrue("cancelFor" in store.events)
        assertEquals(1, finishes)
    }

    @Test fun waitingForNumberCheckSecondRefusedReplyKeptFirstThenQueuesLeavingSecond() {
        // Item 1's scenario: "a" waits, "b" is refused and kept, "a" queues: only "b" is left.
        val noticeA = noticeFor(group, "m1")
        val store = storeFor(noticeA)
        val sender = FakeSender(store.events).apply { groupMode = "checking" }
        val notifier = FakeNotifier(store.events)
        flow(store, sender, notifier).reply(noticeA.token, "a") {}
        assertEquals("a", store.kept(group))
        // Second reply "b": its own notice and token; the group post is already waiting, so it is refused.
        val noticeB = noticeFor(group, "m1")
        store.saved = mapOf(MessageNotice.PREF to noticeB.encode(), "owner" to owner)
        sender.groupMode = "error"
        sender.errorGroup = JSONObject("""{"ok":false,"error":"A message is already waiting to be sent in this group"}""")
        flow(store, sender, FakeNotifier(store.events)).reply(noticeB.token, "b") {}
        assertEquals("a\nb", store.kept(group))
        // "a" queues: only its entry goes.
        sender.completeWith(sender.queuedGroup)
        assertEquals("b", store.kept(group))
    }

    @Test fun numberCheckWaitThenFailureKeepsOneCopy() {
        val notice = noticeFor(group, "m1")
        val store = storeFor(notice)
        store.seedKept(group, "earlier", "seed1")
        val sender = FakeSender(store.events).apply { groupMode = "checking" }
        flow(store, sender, FakeNotifier(store.events)).reply(notice.token, "reply text") {}
        sender.completeWith(JSONObject("""{"ok":false,"error":"timed out"}"""))
        assertEquals("earlier\nreply text", store.kept(group))
        assertTrue(store.marked.isEmpty())
        assertTrue("failedNotice" in store.events)
    }

    @Test fun checkingAfterTheAnswerDoesNothing() {
        val notice = noticeFor(group, "m1")
        val store = storeFor(notice)
        val sender = FakeSender(store.events).apply { groupMode = "lateChecking" }
        var finishes = 0
        flow(store, sender, FakeNotifier(store.events)).reply(notice.token, "reply text") { finishes++ }
        sender.completeWith(sender.queuedGroup)
        // The checking callback, posted to another thread, arrives after the answer: it must not keep or resend.
        sender.fireLateChecking()
        assertEquals(1, sender.groupCalls)
        assertNull(store.kept(group))
        assertEquals(1, store.marked.size)
        assertEquals(1, finishes)
    }

    @Test fun leftDuringWaitRemovesWaitEntryAndSaysGone() {
        val notice = noticeFor(group, "m1")
        val store = storeFor(notice)
        val sender = FakeSender(store.events).apply { groupMode = "checking" }
        val notifier = FakeNotifier(store.events)
        flow(store, sender, notifier).reply(notice.token, "reply text") {}
        assertEquals("reply text", store.kept(group))
        sender.completeWith(JSONObject("""{"ok":false,"error":"not a member of this group"}"""))
        assertNull(store.kept(group))
        assertEquals(listOf(NoticeReply.FailureKind.GONE), notifier.kinds)
    }

    @Test fun aSecondBroadcastOfASpentTokenSendsNothingAgain() {
        val notice = noticeFor(personal, "m1")
        val store = storeFor(notice)
        val sender = FakeSender(store.events)
        val theFlow = flow(store, sender, FakeNotifier(store.events))
        theFlow.reply(notice.token, "reply text") {}
        theFlow.reply(notice.token, "reply text") {}
        assertEquals(1, sender.personalCalls)
        assertNull(store.kept(personal))
        assertEquals(1, store.marked.size)
    }

    @Test fun newerNoticeWhileWaitingKeepsItsAlertOnSuccess() {
        val notice = noticeFor(group, "m1")
        val store = storeFor(notice)
        val sender = FakeSender(store.events).apply { groupMode = "checking" }
        flow(store, sender, FakeNotifier(store.events)).reply(notice.token, "reply text") {}
        val newer = noticeFor(group, "m2")
        store.saved = mapOf(MessageNotice.PREF to newer.encode(), "owner" to owner)
        sender.completeWith(sender.queuedGroup)
        assertEquals(listOf(Triple(owner, group, setOf("m1"))), store.marked)
        assertFalse("the newer alert must not be cancelled", "cancelFor" in store.events)
        assertFalse("failedNotice" in store.events)
    }

    @Test fun replacedTokenKeepsTextWithoutSendingOrTouchingNewerAlert() {
        val notice = noticeFor(personal, "m1")
        val newer = noticeFor(personal, "m2")
        val store = FakeStore(mapOf(MessageNotice.PREF to newer.encode(), "owner" to owner))
        store.recents = store.recents.put(NoticeReply.Recent(notice.token, personal, owner))
        val sender = FakeSender(store.events)
        flow(store, sender, FakeNotifier(store.events)).reply(notice.token, "late text") {}
        assertEquals(0, sender.personalCalls)
        assertEquals("late text", store.kept(personal))
        assertTrue("discardRecent" in store.events)
        assertFalse("failedNotice" in store.events)
        assertFalse("cancelFor" in store.events)
        assertEquals(newer.encode(), store.saved[MessageNotice.PREF])
    }

    @Test fun clearedTokenKeepsTextAndShowsFailedNotice() {
        val notice = noticeFor(personal, "m1")
        val store = FakeStore(mapOf("owner" to owner))
        store.recents = store.recents.put(NoticeReply.Recent(notice.token, personal, owner))
        val sender = FakeSender(store.events)
        val notifier = FakeNotifier(store.events)
        flow(store, sender, notifier).reply(notice.token, "late text") {}
        assertEquals(0, sender.personalCalls)
        assertEquals("late text", store.kept(personal))
        assertEquals(listOf(NoticeReply.FailureKind.RETRY), notifier.kinds)
    }

    @Test fun switchOffBeforeReplySendsNothingKeepsTextAndShowsPlainFailure() {
        val notice = noticeFor(personal, "m1")
        val store = storeFor(notice).apply { switch = false }
        val sender = FakeSender(store.events)
        val notifier = FakeNotifier(store.events)
        flow(store, sender, notifier).reply(notice.token, "reply text") {}
        assertEquals(0, sender.personalCalls)
        assertTrue("consume" in store.events)
        assertNull(store.saved[MessageNotice.PREF])
        assertEquals("reply text", store.kept(personal))
        // The failure sentence carries no name, so it may show while the switch is off.
        assertEquals(listOf(NoticeReply.FailureKind.RETRY), notifier.kinds)
        assertFalse("cancelFor" in store.events)
    }

    @Test fun switchOffDuringNumberCheckWaitFailureStillShowsPlainFailure() {
        val notice = noticeFor(group, "m1")
        val store = storeFor(notice)
        val sender = FakeSender(store.events).apply { groupMode = "checking" }
        val notifier = FakeNotifier(store.events)
        flow(store, sender, notifier).reply(notice.token, "reply text") {}
        store.switch = false
        sender.completeWith(JSONObject("""{"ok":false,"error":"timed out"}"""))
        assertEquals("reply text", store.kept(group))
        assertEquals(listOf(NoticeReply.FailureKind.RETRY), notifier.kinds)
    }

    @Test fun deletedChatStoresNothingAndSaysGone() {
        val notice = noticeFor(personal, "m1")
        val store = storeFor(notice)
        store.forgotten.forget(personal)
        val sender = FakeSender(store.events).apply {
            personalReply = JSONObject("""{"ok":false,"error":"busy"}""")
        }
        val notifier = FakeNotifier(store.events)
        flow(store, sender, notifier).reply(notice.token, "reply text") {}
        assertNull(store.kept(personal))
        assertEquals(listOf(NoticeReply.FailureKind.GONE), notifier.kinds)
    }

    @Test fun leftGroupAndUnknownContactStoreNothingAndSayGone() {
        for (error in listOf("not a member of this group", "group unavailable to this app")) {
            val groupNotice = noticeFor(group, "m1")
            val store = storeFor(groupNotice)
            val sender = FakeSender(store.events).apply { groupMode = "error" }
            sender.errorGroup = JSONObject().put("ok", false).put("error", error)
            val notifier = FakeNotifier(store.events)
            flow(store, sender, notifier).reply(groupNotice.token, "reply text") {}
            assertNull(store.kept(group))
            assertEquals(listOf(NoticeReply.FailureKind.GONE), notifier.kinds)
        }

        val personalNotice = noticeFor(personal, "m1")
        val store2 = storeFor(personalNotice)
        val sender2 = FakeSender(store2.events).apply {
            personalReply = JSONObject("""{"ok":false,"error":"recipient has no pinned contact key"}""")
        }
        val notifier2 = FakeNotifier(store2.events)
        flow(store2, sender2, notifier2).reply(personalNotice.token, "reply text") {}
        assertNull(store2.kept(personal))
        assertEquals(listOf(NoticeReply.FailureKind.GONE), notifier2.kinds)
    }

    @Test fun changedIdentitySendsNothingAndStoresNothing() {
        val notice = noticeFor(personal, "m1")
        val store = storeFor(notice).apply { ownerNow = "owner-two" }
        val sender = FakeSender(store.events)
        val notifier = FakeNotifier(store.events)
        flow(store, sender, notifier).reply(notice.token, "reply text") {}
        assertEquals(0, sender.personalCalls)
        assertNull(store.kept(personal))
        assertTrue(store.drafts.entries.isEmpty())
        assertEquals(listOf(NoticeReply.FailureKind.GONE), notifier.kinds)
    }

    @Test fun recentTokenOfAnotherOwnerStoresNothing() {
        val notice = noticeFor(personal, "m1")
        val store = FakeStore(mapOf("owner" to owner))
        store.recents = store.recents.put(NoticeReply.Recent(notice.token, personal, owner))
        store.ownerNow = "owner-two"
        val sender = FakeSender(store.events)
        flow(store, sender, FakeNotifier(store.events)).reply(notice.token, "late text") {}
        assertEquals(0, sender.personalCalls)
        assertNull(store.kept(personal))
    }

    @Test fun coldProcessWithUnknownIdentitySendsNothingAndKeepsUnderSavedOwner() {
        val notice = noticeFor(personal, "m1")
        val store = storeFor(notice).apply { ownerNow = "" }
        val sender = FakeSender(store.events)
        val notifier = FakeNotifier(store.events)
        flow(store, sender, notifier).reply(notice.token, "cold text") {}
        assertEquals(0, sender.personalCalls)
        assertEquals("cold text", store.kept(personal))
        assertEquals(owner, store.drafts.owner)
        assertEquals(listOf(NoticeReply.FailureKind.RETRY), notifier.kinds)
    }

    @Test fun blankAndTooLongTextsAreNotSent() {
        // A text over the composer's 4,000 bytes is too long to send but is kept whole (never cut).
        val tooLong = "a".repeat(4001)
        for ((text, kept) in listOf("" to null, tooLong to tooLong)) {
            val notice = noticeFor(personal, "m1")
            val store = storeFor(notice)
            val sender = FakeSender(store.events)
            flow(store, sender, FakeNotifier(store.events)).reply(notice.token, text) {}
            assertEquals(0, sender.personalCalls)
            assertEquals(kept, store.kept(personal))
        }
        // Above 8 KB it is not kept at all, and the notice says so.
        val notice = noticeFor(personal, "m1")
        val store = storeFor(notice)
        val sender = FakeSender(store.events)
        val notifier = FakeNotifier(store.events)
        flow(store, sender, notifier).reply(notice.token, "a".repeat(NoticeReply.MAX_ENTRY_BYTES + 1)) {}
        assertEquals(0, sender.personalCalls)
        assertNull(store.kept(personal))
        assertEquals(listOf(NoticeReply.FailureKind.NOT_KEPT), notifier.kinds)
    }

    @Test fun ninthReplyWaitingThenCheckFailsSaysNotKept() {
        // 8 kept; a ninth reply waits for the number check (no wait entry: the list is full); the check
        // fails: still 8 entries, and the notice must not announce it as kept.
        val notice = noticeFor(group, "m1")
        val store = storeFor(notice)
        for (index in 1..8) store.seedKept(group, "kept $index", "seed$index")
        val sender = FakeSender(store.events).apply { groupMode = "checking" }
        val notifier = FakeNotifier(store.events)
        flow(store, sender, notifier).reply(notice.token, "ninth") {}
        assertEquals(8, store.drafts.entries.getValue(group.storageKey).size)
        sender.completeWith(JSONObject("""{"ok":false,"error":"timed out"}"""))
        assertEquals(8, store.drafts.entries.getValue(group.storageKey).size)
        assertEquals(listOf(NoticeReply.FailureKind.NOT_KEPT), notifier.kinds)
        assertTrue(store.marked.isEmpty())
    }

    @Test fun notKeptNoticeShowsBesideANewerAlertWithoutRemovingIt() {
        val notice = noticeFor(personal, "m1")
        val store = storeFor(notice)
        for (index in 1..8) store.seedKept(personal, "kept $index", "seed$index")
        val sender = FakeSender(store.events).apply {
            personalReply = JSONObject("""{"ok":false,"error":"busy"}""")
        }
        val notifier = FakeNotifier(store.events)
        // A newer message alert replaces the snapshot before the failure is shown.
        val newer = noticeFor(personal, "m2")
        val basePersonal = sender.personalReply
        sender.personalReply = basePersonal
        val replacing = object : NoticeReplySender {
            override fun running() = sender.running()
            override fun personal(key: ChatKey, text: String): JSONObject {
                store.saved = mapOf(MessageNotice.PREF to newer.encode(), "owner" to owner)
                return sender.personal(key, text)
            }
            override fun group(key: ChatKey, text: String, checking: () -> Unit, done: (JSONObject) -> Unit) =
                sender.group(key, text, checking, done)
        }
        notifier.showing[3] = newer.token
        NoticeReplyFlow(store, replacing, notifier).reply(notice.token, "reply text") {}
        assertEquals(listOf(NoticeReply.FailureKind.NOT_KEPT), notifier.kinds)
        assertEquals(listOf(6), notifier.postedIds)
        assertFalse("cancelFor" in store.events)
        assertEquals(newer.token, notifier.showing[3])
        assertEquals(newer.encode(), store.saved[MessageNotice.PREF])
    }

    @Test fun notKeptWithoutNewerAlertCancelsTheOriginalNotice() {
        val notice = noticeFor(personal, "m1")
        val store = storeFor(notice)
        for (index in 1..8) store.seedKept(personal, "kept $index", "seed$index")
        val sender = FakeSender(store.events).apply {
            personalReply = JSONObject("""{"ok":false,"error":"busy"}""")
        }
        val notifier = FakeNotifier(store.events).apply { showing[3] = notice.token }
        flow(store, sender, notifier).reply(notice.token, "reply text") {}
        assertEquals(listOf(NoticeReply.FailureKind.NOT_KEPT), notifier.kinds)
        assertEquals(listOf(6), notifier.postedIds)
        assertTrue("cancelFor" in store.events)
        assertNull("the spent original notice is gone", notifier.showing[3])
    }

    @Test fun twoNotKeptRepliesInARowBothShow() {
        val store = storeFor(noticeFor(personal, "m1"))
        for (index in 1..8) store.seedKept(personal, "kept $index", "seed$index")
        val notifier = FakeNotifier(store.events)
        for (round in 1..2) {
            val notice = noticeFor(personal, "m$round")
            store.saved = mapOf(MessageNotice.PREF to notice.encode(), "owner" to owner)
            val sender = FakeSender(store.events).apply {
                personalReply = JSONObject("""{"ok":false,"error":"busy"}""")
            }
            flow(store, sender, notifier).reply(notice.token, "reply $round") {}
        }
        assertEquals(listOf(NoticeReply.FailureKind.NOT_KEPT, NoticeReply.FailureKind.NOT_KEPT), notifier.kinds)
        assertEquals(listOf(6, 6), notifier.postedIds)
    }

    @Test fun fullKeptListSaysNotKeptInsteadOfDroppingSilently() {
        val notice = noticeFor(personal, "m1")
        val store = storeFor(notice)
        for (index in 1..8) store.seedKept(personal, "kept $index", "seed$index")
        val sender = FakeSender(store.events).apply {
            personalReply = JSONObject("""{"ok":false,"error":"busy"}""")
        }
        val notifier = FakeNotifier(store.events)
        flow(store, sender, notifier).reply(notice.token, "one too many") {}
        assertEquals(8, store.drafts.entries.getValue(personal.storageKey).size)
        assertEquals(listOf(NoticeReply.FailureKind.NOT_KEPT), notifier.kinds)
    }

    @Test fun earlierFailureNoticeSurvivesAnotherReplysSuccessAndLateFailure() {
        // Reply B fails and shows its notice; reply A (still waiting) then queues: B's notice stays.
        val noticeA = noticeFor(group, "m1")
        val store = storeFor(noticeA)
        val sender = FakeSender(store.events).apply { groupMode = "checking" }
        val notifier = FakeNotifier(store.events)
        flow(store, sender, notifier).reply(noticeA.token, "a") {}
        val noticeB = noticeFor(personal, "m9")
        store.saved = mapOf(MessageNotice.PREF to noticeB.encode(), "owner" to owner)
        val senderB = FakeSender(store.events).apply {
            personalReply = JSONObject("""{"ok":false,"error":"busy"}""")
        }
        flow(store, senderB, notifier).reply(noticeB.token, "b") {}
        assertEquals(noticeB.token, notifier.showing[3])
        sender.completeWith(sender.queuedGroup)
        assertEquals(noticeB.token, notifier.showing[3])
        // And a late failure of its own still replaces its own notice.
        val noticeA2 = noticeFor(group, "m1")
        store.saved = mapOf(MessageNotice.PREF to noticeA2.encode(), "owner" to owner)
        val senderA2 = FakeSender(store.events).apply { groupMode = "error" }
        flow(store, senderA2, notifier).reply(noticeA2.token, "a2") {}
        assertEquals(noticeB.token, notifier.showing[3])
    }

    @Test fun networkOffKeepsTextWithoutSending() {
        val notice = noticeFor(personal, "m1")
        val store = storeFor(notice)
        val sender = FakeSender(store.events).apply { isRunning = false }
        val notifier = FakeNotifier(store.events)
        flow(store, sender, notifier).reply(notice.token, "reply text") {}
        assertEquals(0, sender.personalCalls)
        assertEquals("reply text", store.kept(personal))
        assertEquals(listOf(NoticeReply.FailureKind.RETRY), notifier.kinds)
    }

    @Test fun plainCancelLeavesADirectRepliedNoticeDelayedUpdateThenCancelRemovesIt() {
        // The Android 17 behaviour from the event log: plain cancel is prevented and the old notice put back.
        val notifier = FakeNotifier(mutableListOf())
        notifier.showing[3] = "token"
        notifier.directReplied += 3
        notifier.plainCancel(3)
        assertEquals("token", notifier.showing[3])
        notifier.removeMessage()
        assertEquals("token", notifier.showing[3]) // the at-once cancel is prevented again
        notifier.handler.advanceBy(400)
        assertEquals("token", notifier.showing[3]) // update enqueued, not posted yet (~200 ms)
        notifier.handler.advanceBy(200)
        assertEquals("token", notifier.showing[3]) // update applied, cancel not yet due
        notifier.handler.advanceBy(600)
        assertNull(notifier.showing[3])
        assertFalse(3 in notifier.directReplied)
    }

    @Test fun sentReplyRemovesADirectRepliedNotice() {
        val notice = noticeFor(personal, "m1")
        val store = storeFor(notice)
        val sender = FakeSender(store.events)
        val notifier = FakeNotifier(store.events).apply {
            showing[3] = notice.token
            directReplied += 3
        }
        flow(store, sender, notifier).reply(notice.token, "reply text") {}
        assertEquals("still showing until the delayed sequence runs", notice.token, notifier.showing[3])
        notifier.handler.advanceBy(1_200)
        assertTrue("update:3" in store.events)
        assertNull("the direct-replied notice is really gone", notifier.showing[3])
        assertFalse(3 in notifier.directReplied)
    }

    @Test fun secondReplyTypedIntoALeftoverspentNoticeIsToldNotKept() {
        // First reply succeeds on notice id 3 (which Android keeps showing after a direct reply).
        val notice = noticeFor(personal, "m1")
        val store = storeFor(notice)
        val sender = FakeSender(store.events)
        val notifier = FakeNotifier(store.events).apply {
            showing[3] = notice.token
            directReplied += 3
        }
        val theFlow = flow(store, sender, notifier)
        theFlow.reply(notice.token, "first text") {}
        notifier.handler.advanceBy(1_200)
        assertNull(notifier.showing[3])
        // Android kept the notice anyway (the fault): put it back as the leftover.
        notifier.showing[3] = notice.token
        notifier.directReplied += 3
        // A second, different reply typed into it: token spent, no snapshot, no recent entry.
        // It must be told (not kept), and the leftover must really go.
        theFlow.reply(notice.token, "second text") {}
        assertEquals(listOf(NoticeReply.FailureKind.NOT_KEPT), notifier.kinds)
        assertEquals(listOf(6), notifier.postedIds)
        notifier.handler.advanceBy(1_200)
        assertNull("leftover removed by update-then-cancel", notifier.showing[3])
        assertEquals(1, sender.personalCalls)
    }

    @Test fun doubleBroadcastWithinTwoSecondsIsSilentButRemovesLeftoverAfterItIsTold() {
        val notice = noticeFor(personal, "m1")
        val store = storeFor(notice)
        val sender = FakeSender(store.events)
        val notifier = FakeNotifier(store.events)
        val theFlow = flow(store, sender, notifier)
        store.nowMsValue = 0
        theFlow.reply(notice.token, "reply text") {}
        // Android kept the notice (the fault): put the leftover back.
        notifier.showing[3] = notice.token
        notifier.directReplied += 3
        store.nowMsValue = 500
        theFlow.reply(notice.token, "reply text") {}
        assertEquals(1, sender.personalCalls)
        assertTrue("nothing shown for the double broadcast", notifier.kinds.isEmpty())
        notifier.handler.advanceBy(1_200)
        assertNull("the ignored double broadcast still removes the leftover", notifier.showing[3])
        // The same text again after the window is a new typed reply: told as not kept.
        store.nowMsValue = 2_500
        theFlow.reply(notice.token, "reply text") {}
        assertEquals(listOf(NoticeReply.FailureKind.NOT_KEPT), notifier.kinds)
        assertEquals(listOf(6), notifier.postedIds)
    }

    @Test fun unknownTokenReplyIsToldNotKeptAndBlankShowsNothing() {
        val store = FakeStore(mapOf("owner" to owner))
        val sender = FakeSender(store.events)
        val notifier = FakeNotifier(store.events)
        flow(store, sender, notifier).reply("never-seen-token", "typed text") {}
        assertEquals(listOf(NoticeReply.FailureKind.NOT_KEPT), notifier.kinds)
        assertEquals(listOf(6), notifier.postedIds)
        assertEquals(0, sender.personalCalls)
        flow(store, sender, notifier).reply("never-seen-token", "") {}
        assertEquals(listOf(NoticeReply.FailureKind.NOT_KEPT), notifier.kinds)
        assertEquals(listOf(6), notifier.postedIds)
    }

    @Test fun switchOffAndForgetRemovalGoThroughUpdateThenCancel() {
        // ChatNotifications.cancelMessage (used by switch-off clear and ChatCenter.forget) as modelled:
        val notifier = FakeNotifier(mutableListOf())
        notifier.showing[3] = "token"
        notifier.directReplied += 3
        notifier.removeMessage()
        notifier.handler.advanceBy(1_200)
        assertNull(notifier.showing[3])
        // And nothing is posted when no notice is showing, so nothing flashes up.
        val events = mutableListOf<String>()
        val quiet = FakeNotifier(events)
        quiet.removeMessage()
        quiet.handler.advanceBy(2_000)
        assertFalse("update:3" in events)
    }

    @Test fun switchOffRightAfterAReplyStillRemovesTheNoticeOnce() {
        val notice = noticeFor(personal, "m1")
        val store = storeFor(notice)
        val sender = FakeSender(store.events)
        val notifier = FakeNotifier(store.events).apply {
            showing[3] = notice.token
            directReplied += 3
        }
        flow(store, sender, notifier).reply(notice.token, "reply text") {}
        notifier.removeMessage() // the switch going off, right after the reply
        notifier.handler.advanceBy(5_000)
        assertNull(notifier.showing[3])
        assertFalse(3 in notifier.directReplied)
    }

    @Test fun aNewerAlertPostedBeforeTheUpdateStays() {
        val notifier = FakeNotifier(mutableListOf())
        notifier.showing[3] = "old"
        notifier.directReplied += 3
        notifier.removeMessage()
        notifier.handler.advanceBy(200)
        notifier.postNormal("newer")
        notifier.handler.advanceBy(5_000)
        assertEquals("newer", notifier.showing[3])
    }

    @Test fun aNewerAlertPostedAfterTheUpdateStays() {
        val notifier = FakeNotifier(mutableListOf())
        notifier.showing[3] = "old"
        notifier.directReplied += 3
        notifier.removeMessage()
        notifier.handler.advanceBy(600) // update posted and applied
        notifier.postNormal("newer")
        notifier.handler.advanceBy(5_000)
        assertEquals("newer", notifier.showing[3])
    }

    @Test fun replyNotSentPostedAfterADirectReplyStays() {
        // A pending removal must not take away a "Reply not sent" notice posted after the direct reply:
        // posting it raises the counter, so the removal stands down (notify() alone replaces the leftover).
        val notifier = FakeNotifier(mutableListOf())
        notifier.showing[3] = "token"
        notifier.directReplied += 3
        notifier.removeMessage()
        notifier.failedNotice("token", NoticeReply.FailureKind.RETRY)
        notifier.handler.advanceBy(5_000)
        assertEquals("token", notifier.showing[3])
        assertFalse(3 in notifier.directReplied)
    }

    @Test fun belowApi35PlainCancelIsEnough() {
        val notifier = FakeNotifier(mutableListOf()).apply { apiLevel = 34 }
        notifier.showing[3] = "token"
        notifier.directReplied += 3
        notifier.removeMessage()
        assertNull(notifier.showing[3])
        assertEquals(0, notifier.handler.pending())
    }
}
