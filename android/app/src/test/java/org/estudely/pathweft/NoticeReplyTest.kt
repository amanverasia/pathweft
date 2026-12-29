package org.estudely.pathweft

import org.json.JSONArray
import org.junit.Assert.*
import org.junit.Test

/** D-96: the named notice, its Reply token, and a reply text that could not be sent. Pure decisions only. */
class NoticeReplyTest {
    private val personal = ChatKey("contact", false)
    private val group = ChatKey("group", true)
    private val owner = "owner-one"
    private val otherOwner = "owner-two"

    private fun savedPrefs(notice: MessageNotice, owner: String? = this.owner): Map<String, Any?> =
        buildMap {
            put(MessageNotice.PREF, notice.encode())
            if (owner != null) put("owner", owner)
        }

    private fun noticeWith(vararg rows: Pair<ChatKey, Set<String>>, names: Map<ChatKey, String?> = emptyMap()): MessageNotice =
        MessageNotice().also { notice ->
            for ((key, ids) in rows) {
                notice.include(key, ids, emptySet())
                notice.includeName(key, names[key])
            }
        }

    // The switch.

    @Test fun unreadablePreferenceCountsAsOff() {
        assertFalse(NoticeNames.orOff { error("cannot be read") })
        assertFalse(NoticeNames.orOff { false })
        assertTrue(NoticeNames.orOff { true })
    }

    // The plan, while it is off: exactly today's notice (generic title decided by the caller, no Reply).

    @Test fun switchOffIsTodaysNoticeWhateverTheSnapshotHolds() {
        for (covered in listOf(
            listOf(personal to "Anna"),
            listOf(group to "Walkers"),
            listOf(personal to "Anna", group to "Walkers"),
            listOf(personal to null),
        )) {
            val withToken = NoticeReply.plan(false, "token", snapshotFailed = false, covered)
            assertEquals(NoticeReply.TitleKind.GENERIC, withToken.kind)
            assertNull(withToken.name)
            assertTrue("Mark as read as today", withToken.markRead)
            assertFalse("no Reply while off", withToken.reply)
            val withoutToken = NoticeReply.plan(false, null, snapshotFailed = true, covered)
            assertEquals(NoticeReply.TitleKind.GENERIC, withoutToken.kind)
            assertFalse(withoutToken.markRead)
            assertFalse(withoutToken.reply)
        }
    }

    @Test fun onePersonalChatNamesThePersonAndOffersReply() {
        val plan = NoticeReply.plan(true, "token", false, listOf(personal to "Anna"))
        assertEquals(NoticeReply.TitleKind.FROM, plan.kind)
        assertEquals("Anna", plan.name)
        assertEquals(1, plan.chats)
        assertTrue(plan.markRead)
        assertTrue(plan.reply)
    }

    @Test fun oneGroupNamesTheGroupAndOffersReply() {
        val plan = NoticeReply.plan(true, "token", false, listOf(group to "Walkers"))
        assertEquals(NoticeReply.TitleKind.IN, plan.kind)
        assertEquals("Walkers", plan.name)
        assertTrue(plan.reply)
    }

    @Test fun severalChatsAreCountedWithoutNamesOrReply() {
        val plan = NoticeReply.plan(true, "token", false, listOf(personal to "Anna", group to "Walkers"))
        assertEquals(NoticeReply.TitleKind.MULTI, plan.kind)
        assertEquals(2, plan.chats)
        assertNull(plan.name)
        assertTrue(plan.markRead)
        assertFalse(plan.reply)
    }

    @Test fun noSavedNameKeepsTheGenericNoticeWithoutReply() {
        for (raw in listOf<String?>(null, "", "   ", "\n\u0001\u202E")) {
            val plan = NoticeReply.plan(true, "token", false, listOf(personal to raw))
            assertEquals("name <$raw>", NoticeReply.TitleKind.GENERIC, plan.kind)
            assertNull(plan.name)
            assertTrue(plan.markRead)
            assertFalse(plan.reply)
        }
    }

    @Test fun failedSnapshotKeepsTheGenericNoticeWithoutActions() {
        val plan = NoticeReply.plan(true, null, snapshotFailed = true, listOf(personal to "Anna"))
        assertEquals(NoticeReply.Plan(NoticeReply.TitleKind.GENERIC, chats = 1), plan)
    }

    // Cleaning the name for one line.

    @Test fun lineBreaksAndControlsBecomeOneLine() {
        val cleaned = NoticeReply.cleanName("Anna\nBerta\r\nC\u0001D\tE")!!
        assertEquals("Anna Berta CD E", cleaned)
        assertFalse(cleaned.any { it == '\n' || it == '\r' || it < ' ' })
    }

    @Test fun directionCharactersAreRemoved() {
        val cleaned = NoticeReply.cleanName("A\u202EB\u200FC\u2066D\u061CE\u200EF\u2069")!!
        assertEquals("ABCDEF", cleaned)
    }

    @Test fun anUnpairedSurrogateIsRemovedNotKept() {
        assertEquals("ab", NoticeReply.cleanName("a\uD800b"))
    }

    @Test fun theNameIsCappedAtFortyCharactersWithoutCuttingAnEmoji() {
        val emoji = "\uD83D\uDE00" // one character, a surrogate pair in UTF-16
        val atTheCut = NoticeReply.cleanName("a".repeat(39) + emoji + "tail")!!
        assertEquals(40, atTheCut.codePointCount(0, atTheCut.length))
        assertTrue(atTheCut.endsWith(emoji))
        val pastTheCut = NoticeReply.cleanName("a".repeat(40) + emoji)!!
        assertEquals("a".repeat(40), pastTheCut)
        assertEquals(40, pastTheCut.codePointCount(0, pastTheCut.length))
    }

    // The snapshot carries the names, privately, and only when they were included.

    @Test fun savedNamesSurviveTheSnapshotAndStayOutWhenOff() {
        val named = noticeWith(personal to setOf("m1"), names = mapOf(personal to "Anna"))
        assertEquals(mapOf(personal to "Anna"), MessageNotice.savedNames(named.encode()))
        assertEquals(mapOf(personal to setOf("m1")), MessageNotice.covered(named.encode(), named.token))
        val unnamed = noticeWith(personal to setOf("m1"))
        assertTrue(MessageNotice.savedNames(unnamed.encode()).isEmpty())
        assertFalse(unnamed.encode().contains("names"))
        assertTrue(MessageNotice.savedNames("not json").isEmpty())
        assertTrue(MessageNotice.savedNames(null).isEmpty())
    }

    // Validating a reply under the worker.

    @Test fun aGoodTokenForOneChatValidates() {
        val notice = noticeWith(personal to setOf("m1", "m2"))
        val valid = NoticeReply.validate(savedPrefs(notice), notice.token, true, owner)
        assertEquals(NoticeReply.Validation.Ok(personal, setOf("m1", "m2")), valid)
    }

    @Test fun aWrongTokenDoesNothingAndKnowsNoChat() {
        val notice = noticeWith(personal to setOf("m1"))
        val valid = NoticeReply.validate(savedPrefs(notice), "wrong", true, owner)
        assertEquals(NoticeReply.Validation.Bad(NoticeReply.Reject.TOKEN), valid)
    }

    @Test fun aUsedTokenDoesNothingTheSecondTime() {
        val notice = noticeWith(personal to setOf("m1"))
        val saved = savedPrefs(notice)
        assertTrue(NoticeReply.validate(saved, notice.token, true, owner) is NoticeReply.Validation.Ok)
        // Consuming the token (the committed edit before sending) spends it for good.
        val consumed = saved - MessageNotice.PREF
        assertEquals(NoticeReply.Validation.Bad(NoticeReply.Reject.TOKEN),
            NoticeReply.validate(consumed, notice.token, true, owner))
    }

    @Test fun aTokenCoveringTwoChatsIsRefusedWithoutAChat() {
        val notice = noticeWith(personal to setOf("m1"), group to setOf("m2"))
        assertEquals(NoticeReply.Validation.Bad(NoticeReply.Reject.MULTI),
            NoticeReply.validate(savedPrefs(notice), notice.token, true, owner))
    }

    @Test fun switchTurnedOffAfterPostingRefusesButKeepsChatAndText() {
        val notice = noticeWith(personal to setOf("m1"))
        val valid = NoticeReply.validate(savedPrefs(notice), notice.token, false, owner)
        val bad = valid as NoticeReply.Validation.Bad
        assertEquals(NoticeReply.Reject.SWITCH_OFF, bad.reason)
        assertEquals(personal, bad.key)
        assertEquals(setOf("m1"), bad.ids)
        assertEquals(NoticeReply.AfterSend.CANCEL, NoticeReply.afterSend(false, newerSnapshot = false, switchOn = false))
        // The typed text is kept for that chat, and the covered message stays unread (no read change is made).
        val (kept, result) = NoticeReply.Drafts().put(owner, bad.key!!, "still here", "id1")
        assertEquals(NoticeReply.KeepResult.Kept("id1"), result)
        assertEquals("still here", kept.entries.getValue(bad.key!!.storageKey).single().text)
    }

    @Test fun aChangedIdentityRefusesAndStoresNothing() {
        val notice = noticeWith(group to setOf("m1"))
        val valid = NoticeReply.validate(savedPrefs(notice), notice.token, true, otherOwner)
        val bad = valid as NoticeReply.Validation.Bad
        assertEquals(NoticeReply.Reject.OWNER, bad.reason)
        assertEquals(group, bad.key)
        // The flow stores nothing for a known different owner (covered in NoticeReplyFlowTest).
        // Without a known owner the snapshot belongs to nobody now.
        val unknown = NoticeReply.validate(savedPrefs(notice, owner = null), notice.token, true, owner)
        assertEquals(NoticeReply.Reject.OWNER, (unknown as NoticeReply.Validation.Bad).reason)
        // An identity that is not known yet (a cold process) is not another owner: nothing is sent.
        val noOwner = NoticeReply.validate(savedPrefs(notice), notice.token, true, "")
        val badUnknown = noOwner as NoticeReply.Validation.Bad
        assertEquals(NoticeReply.Reject.UNKNOWN_IDENTITY, badUnknown.reason)
        assertEquals(group, badUnknown.key)
        assertEquals(owner, NoticeReply.savedOwner(savedPrefs(notice)))
    }

    @Test fun everyUnsentTextFailsTheChatsOwnRuleAndNonBlankOnesAreKeptWhole() {
        // Empty and too long (for sending) fail GroupChat.textProblem in the chat and in a reply alike. Blank
        // text is never stored; everything else is stored whole — never cut — up to 8 KB of UTF-8.
        for (text in listOf("", "   ", "a".repeat(4001), "a\u0000b")) {
            if (text.isNotBlank()) assertNotNull("textProblem for <${text.take(8)}…>",
                GroupChat.textProblem(text.takeIf { it.toByteArray().size > GroupChat.MAX_BYTES } ?: text))
            val (kept, result) = NoticeReply.Drafts().put(owner, personal, text, "id1")
            if (text.isBlank()) {
                assertEquals(NoticeReply.KeepResult.Ignored, result)
                assertTrue(kept.entries.isEmpty())
            } else {
                assertEquals(NoticeReply.KeepResult.Kept("id1"), result)
                assertEquals(text, kept.entries.getValue(personal.storageKey).single().text)
            }
        }
        assertNull(GroupChat.textProblem("a perfectly good reply"))
    }

    @Test fun a700ByteTextAndAHindiTextAreKeptWholeAndANineKilobyteOneIsNotKept() {
        val sevenHundred = "a".repeat(700)
        val hindi = "नमस्ते दुनिया, यह एक लंबा संदेश है। ".repeat(80)
        assertTrue(hindi.toByteArray(Charsets.UTF_8).size > GroupChat.MAX_BYTES)
        assertTrue(hindi.toByteArray(Charsets.UTF_8).size <= NoticeReply.MAX_ENTRY_BYTES)
        for (text in listOf(sevenHundred, hindi)) {
            val (kept, result) = NoticeReply.Drafts().put(owner, personal, text, "id1")
            assertEquals(NoticeReply.KeepResult.Kept("id1"), result)
            assertEquals(text, kept.entries.getValue(personal.storageKey).single().text)
        }
        val (afterLong, longResult) = NoticeReply.Drafts()
            .put(owner, personal, "a".repeat(NoticeReply.MAX_ENTRY_BYTES + 1), "id1")
        assertEquals(NoticeReply.KeepResult.TooLong, longResult)
        assertTrue(afterLong.entries.isEmpty())
        // Exactly 8 KB still fits whole.
        val exactly = "a".repeat(NoticeReply.MAX_ENTRY_BYTES)
        assertEquals(NoticeReply.KeepResult.Kept("id1"),
            NoticeReply.Drafts().put(owner, personal, exactly, "id1").second)
    }

    @Test fun renderedTitlesAndActionsWithTheSwitchOffAreTodays() {
        // The real titles/actions chosen: off means the generic title and today's actions, whatever was covered.
        val off = NoticeReply.rendered(NoticeReply.plan(false, "token", false, listOf(personal to "Anna")))
        assertEquals(NoticeReply.Rendered(NoticeReply.TitleKind.GENERIC,
            listOf(NoticeReply.NoticeAction.MARK_READ)), off)
        val offNoToken = NoticeReply.rendered(NoticeReply.plan(false, null, true, listOf(personal to "Anna")))
        assertEquals(NoticeReply.Rendered(NoticeReply.TitleKind.GENERIC, emptyList()), offNoToken)
        assertEquals(NoticeReply.Rendered(NoticeReply.TitleKind.GENERIC, emptyList()), NoticeReply.rendered(null))
        val on = NoticeReply.rendered(NoticeReply.plan(true, "token", false, listOf(personal to "Anna")))
        assertEquals(NoticeReply.Rendered(NoticeReply.TitleKind.FROM,
            listOf(NoticeReply.NoticeAction.MARK_READ, NoticeReply.NoticeAction.REPLY)), on)
        val multi = NoticeReply.rendered(NoticeReply.plan(true, "token", false,
            listOf(personal to "Anna", group to "Walkers")))
        assertEquals(NoticeReply.Rendered(NoticeReply.TitleKind.MULTI,
            listOf(NoticeReply.NoticeAction.MARK_READ)), multi)
    }

    @Test fun invisibleCharactersAreDroppedByTheCommonCleaning() {
        assertEquals("AB", NoticeReply.cleanName("A\u200BB"))
        assertEquals("AB", NoticeReply.cleanName("A\uFEFFB"))
        assertEquals("AB", NoticeReply.cleanName("\uFEFFA\u2028B"))
        assertEquals("A B", NoticeReply.cleanName("A\u0007 B"))
    }

    // A newer message arriving during a reply.

    @Test fun aNewerMessageKeepsItsAlertAndStaysUnread() {
        assertEquals(NoticeReply.AfterSend.DISMISS, NoticeReply.afterSend(true, newerSnapshot = false, switchOn = true))
        assertEquals(NoticeReply.AfterSend.KEEP_NEWER, NoticeReply.afterSend(true, newerSnapshot = true, switchOn = true))
        assertEquals(NoticeReply.AfterSend.POST_FAILED, NoticeReply.afterSend(false, newerSnapshot = false, switchOn = true))
        assertEquals(NoticeReply.AfterSend.KEEP_NEWER, NoticeReply.afterSend(false, newerSnapshot = true, switchOn = true))
        // Marking only the covered IDs read leaves the newer one unread.
        val notice = noticeWith(personal to setOf("first"))
        val prefs = mapOf(MessageNotice.PREF to notice.encode(),
            personal.storageKey to JSONArray(listOf("before")).toString())
        val changes = MessageNotice.changes(prefs, notice.token) { setOf("first", "newer") }
        val read = ChatInbox.ids(JSONArray(changes.getValue(personal.storageKey)))
        assertEquals(setOf("before", "first"), read)
        assertFalse("newer", "newer" in read)
    }

    // Kept texts: one per chat, gone on identity change, on delete of that chat, and once shown.

    @Test fun keptTextsAreEntriesPerChatUnderOneOwner() {
        var drafts = NoticeReply.Drafts()
        drafts = drafts.put(owner, personal, "for anna", "a1").first
        drafts = drafts.put(owner, personal, "second", "a2").first
        drafts = drafts.put(owner, group, "for walkers", "b1").first
        // Entries join with new lines only when the write box is filled.
        assertEquals("for anna\nsecond",
            drafts.entries.getValue(personal.storageKey).joinToString("\n") { it.text })
        assertEquals("for walkers", drafts.entries.getValue(group.storageKey).single().text)
        // Take reads and removes together.
        val (afterTake, taken) = drafts.take(owner, personal)
        assertEquals(listOf("a1", "a2"), taken.map { it.id })
        assertNull(afterTake.entries[personal.storageKey])
        // Restoring puts the same entries back, ids and order first.
        val restored = afterTake.restore(owner, personal, taken)
        assertEquals(taken, restored.entries[personal.storageKey])
        // An unknown owner takes nothing and empties nothing.
        val (same, none) = drafts.take("", personal)
        assertEquals(drafts, same)
        assertTrue(none.isEmpty())
        // A different owner empties the store.
        val (cleared, none2) = drafts.take(otherOwner, personal)
        assertEquals(NoticeReply.Drafts(otherOwner), cleared)
        assertTrue(none2.isEmpty())
    }

    @Test fun removingByIdLeavesTheOtherEntry() {
        // Round-3 scenario at store level: "a" waits, "b" is refused and kept, "a" then queues: only "b" is left.
        var drafts = NoticeReply.Drafts()
        drafts = drafts.put(owner, group, "a", "id-a").first
        drafts = drafts.put(owner, group, "b", "id-b").first
        drafts = drafts.removeEntry(group, "id-a")
        assertEquals(listOf("b"), drafts.entries.getValue(group.storageKey).map { it.text })
        // Removing an unknown id changes nothing; removing the last entry drops the chat.
        assertEquals(drafts, drafts.removeEntry(group, "nope"))
        assertNull(drafts.removeEntry(group, "id-b").entries[group.storageKey])
    }

    @Test fun atMostEightEntriesAreKeptAndTheNinthIsFull() {
        var drafts = NoticeReply.Drafts()
        for (index in 1..8) {
            val (next, result) = drafts.put(owner, personal, "text $index", "id$index")
            assertEquals(NoticeReply.KeepResult.Kept("id$index"), result)
            drafts = next
        }
        val (after, result) = drafts.put(owner, personal, "one too many", "id9")
        assertEquals(NoticeReply.KeepResult.Full, result)
        assertEquals(drafts, after)
        assertEquals(8, after.entries.getValue(personal.storageKey).size)
    }

    @Test fun forgottenChatsAreInMemoryOnly() {
        val forgotten = NoticeReply.ForgottenChats()
        assertFalse(forgotten.isForgotten(personal))
        forgotten.forget(personal)
        assertTrue(forgotten.isForgotten(personal))
        assertFalse(forgotten.isForgotten(group))
        forgotten.unforget(listOf(personal, group))
        assertFalse(forgotten.isForgotten(personal))
        forgotten.forget(group)
        forgotten.clear()
        assertFalse(forgotten.isForgotten(group))
    }

    @Test fun keptTextsRoundTripAndOldFormatDropsCleanly() {
        val drafts = NoticeReply.Drafts(owner, mapOf(personal.storageKey to
            listOf(NoticeReply.Drafts.Entry("a1", "hi"), NoticeReply.Drafts.Entry("a2", "there"))))
        assertEquals(drafts, NoticeReply.Drafts.decode(drafts.encode()))
        // The pre-release format (joined texts) is dropped cleanly, never misread.
        val old = NoticeReply.Drafts.decode("""{"owner":"$owner","texts":{"${personal.storageKey}":"joined"}}""")
        assertEquals(owner, old.owner)
        assertTrue(old.entries.isEmpty())
        assertEquals(NoticeReply.Drafts(), NoticeReply.Drafts.decode("not json"))
        assertEquals(NoticeReply.Drafts(), NoticeReply.Drafts.decode(null))
    }

    @Test fun aFailureNoticeBelongsToItsOwnReplyOnly() {
        assertTrue(NoticeReply.ownsShownNotice(null, "token"))
        assertTrue(NoticeReply.ownsShownNotice("token", "token"))
        assertFalse(NoticeReply.ownsShownNotice("other-token", "token"))
    }

    @Test fun keptTextFillsOnlyAnEmptyWriteBox() {
        assertEquals("kept" to true, NoticeReply.fillForBox("", "kept"))
        assertEquals("" to true, NoticeReply.fillForBox("", ""))
        assertEquals("mine" to false, NoticeReply.fillForBox("mine", "kept"))
        assertEquals("" to false, NoticeReply.fillForBox("", null))
    }

    @Test fun aFailedWriteIsNeverReportedAsSaved() {
        val previous = NoticeReply.Drafts(owner, mapOf(personal.storageKey to
            listOf(NoticeReply.Drafts.Entry("old", "before"))))
        val next = previous.put(owner, personal, "after", "new").first

        // Success: true, and only the new value was written.
        val written = mutableListOf<NoticeReply.Drafts>()
        assertTrue(NoticeReply.savedOrReverted(previous, next) { written += it; true })
        assertEquals(listOf(next), written)

        // First write fails, restoring the old value succeeds: still false, and the old value is written back.
        val attempted = mutableListOf<NoticeReply.Drafts>()
        var calls = 0
        assertFalse(NoticeReply.savedOrReverted(previous, next) { attempted += it; ++calls == 2 })
        assertEquals(listOf(next, previous), attempted)

        // Both writes fail: false, with the same attempts.
        val attemptedTwice = mutableListOf<NoticeReply.Drafts>()
        assertFalse(NoticeReply.savedOrReverted(previous, next) { attemptedTwice += it; false })
        assertEquals(listOf(next, previous), attemptedTwice)

        // Nothing to save: true without writing at all.
        val untouched = mutableListOf<NoticeReply.Drafts>()
        assertTrue(NoticeReply.savedOrReverted(previous, previous) { untouched += it; false })
        assertTrue(untouched.isEmpty())
    }

    @Test fun spentRepliesRememberTokenAndExactTextOnlyWithinTwoSeconds() {
        val spent = NoticeReply.SpentReplies()
        assertFalse(spent.wasSpent("t1", "hello", 0))
        spent.remember("t1", "hello", 1_000)
        assertTrue(spent.wasSpent("t1", "hello", 1_000))
        assertTrue(spent.wasSpent("t1", "hello", 3_000)) // exactly at the window edge
        assertFalse(spent.wasSpent("t1", "hello", 3_001)) // later is told as not kept instead
        assertFalse(spent.wasSpent("t1", "hello again", 1_500))
        assertFalse(spent.wasSpent("t2", "hello", 1_500))
        spent.remember("t2", "héllo\nworld", 1_000)
        assertTrue(spent.wasSpent("t2", "héllo\nworld", 2_000))
        // At most eight are remembered; the oldest is forgotten.
        for (index in 3..10) spent.remember("t$index", "text $index", 1_000)
        assertFalse(spent.wasSpent("t1", "hello", 1_500))
        assertTrue(spent.wasSpent("t10", "text 10", 1_500))
    }
}
