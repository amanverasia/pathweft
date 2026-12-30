package org.estudely.pathweft

import java.io.File
import java.util.UUID
import org.json.JSONArray
import org.junit.Assert.*
import org.junit.Test

class MessageNoticeTest {
    private val personal = ChatKey("contact", false)
    private val group = ChatKey("group", true)

    @Test fun privateSnapshotSurvivesRestartAndSkipsFullyReadChats() {
        val notice = MessageNotice()
        notice.include(personal, setOf("seen"), setOf("seen"))
        assertTrue(notice.empty)
        notice.include(group, setOf("first", "second"), emptySet())
        assertEquals(mapOf(group to setOf("first", "second")), MessageNotice.covered(notice.encode(), notice.token))
    }

    @Test fun onlyMessagesAtPostTimeBecomeRead() {
        val incoming = mutableSetOf("first")
        val notice = MessageNotice()
        notice.include(personal, incoming, emptySet())
        notice.include(group, setOf("other"), emptySet())
        val saved = notice.encode()
        incoming.add("later")
        val prefs = mapOf(MessageNotice.PREF to saved, personal.storageKey to JSONArray(listOf("previous")).toString())
        val changes = MessageNotice.changes(prefs, notice.token) { incoming }
        val read = ChatInbox.ids(JSONArray(changes.getValue(personal.storageKey)))
        assertEquals(setOf("previous", "first"), read)
        assertEquals(setOf("later"), incoming - read)
        assertEquals(setOf("other"), ChatInbox.ids(JSONArray(changes.getValue(group.storageKey))))
        assertTrue(changes.containsKey(MessageNotice.PREF))
        assertNull(changes[MessageNotice.PREF])
        assertTrue(MessageNotice.changes(prefs + changes, notice.token) { null }.isEmpty())
    }

    @Test fun staleActionDoesNotConsumeReplacement() {
        val current = MessageNotice()
        current.include(personal, setOf("later"), emptySet())
        val prefs = mapOf(MessageNotice.PREF to current.encode())
        assertTrue(MessageNotice.changes(prefs, MessageNotice().token) { null }.isEmpty())
    }

    @Test fun offlineOverflowKeepsTheSnapshotBeforeObsoleteReads() {
        val current = MessageNotice()
        val live = (1..ChatInbox.PERSONAL_READS).map { "current$it" }.toSet()
        current.include(personal, live, emptySet())
        val prefs = mapOf(MessageNotice.PREF to current.encode(), personal.storageKey to JSONArray(listOf("old")).toString())
        val changes = MessageNotice.changes(prefs, current.token) { null }
        assertEquals(live, ChatInbox.ids(JSONArray(changes.getValue(personal.storageKey))))
    }

    @Test fun focusedChatIsExcludedEvenWhenAnotherChatNotifies() {
        val notice = MessageNotice()
        notice.include(personal, setOf("first"), emptySet(), personal)
        assertTrue(notice.empty)
        notice.include(group, setOf("second"), emptySet(), personal)
        assertEquals(setOf(group), MessageNotice.covered(notice.encode(), notice.token)!!.keys)
    }

    @Test fun failedSnapshotStillPostsPlainAlertAndDiscardsPreviousAction() {
        for (fail in listOf(false, true)) {
            val posted = mutableListOf<SavedNotice?>()
            var discarded = false
            ChatNotifications.postMessage({ if (fail) error("unavailable") else null }, { discarded = true }) {
                posted.add(it)
            }
            assertTrue(discarded)
            assertEquals(listOf<SavedNotice?>(null), posted)
        }
        // A saved snapshot goes through with its plan, and the previous action is kept.
        val saved = SavedNotice("token", NoticeReply.plan(false, "token", false, listOf(personal to "Anna")))
        val posted = mutableListOf<SavedNotice?>()
        var discarded = false
        ChatNotifications.postMessage({ saved }, { discarded = true }) { posted.add(it) }
        assertFalse(discarded)
        assertEquals(listOf(saved), posted)
    }

    @Test fun broadcastUsesOnlyOpaqueActionWithoutExtras() {
        val notice = MessageNotice()
        notice.include(personal, setOf("private"), emptySet())
        assertEquals(4, UUID.fromString(notice.token).version())
        // JVM Android stubs cannot construct Intent. Guard the complete broadcast construction.
        val source = File("src/main/java/org/estudely/pathweft/ChatNotifications.kt").readText()
        val compact = source.filterNot { it.isWhitespace() }
        val broadcast = compact.substringAfter("valread=").substringBefore("valaction=")
        assertEquals("Intent(context,MarkReadReceiver::class.java).setAction(token)", broadcast)
        assertTrue(compact.contains("PendingIntent.getBroadcast(context,id,read,PendingIntent.FLAG_IMMUTABLE)"))
        // The Reply broadcast is the same shape: an explicit intent whose only payload is the opaque token as the
        // action. No name or ID is put into it, and it must be mutable for RemoteInput (from API 31).
        val reply = compact.substringAfter("valreply=").substringBefore("//RemoteInputneeds")
        assertEquals("Intent(context,ReplyReceiver::class.java).setAction(token)", reply)
        assertFalse(reply.contains("putExtra"))
        assertTrue(compact.contains("PendingIntent.getBroadcast(context,id,reply,flags)"))
        assertTrue(compact.contains("if(Build.VERSION.SDK_INT>=31)PendingIntent.FLAG_MUTABLEelse0"))
        assertTrue(compact.contains("setAllowGeneratedReplies(false)"))
        assertTrue(compact.contains("setAuthenticationRequired(true)"))
        assertTrue(compact.contains("RemoteInput.Builder(NoticeReply.REPLY_KEY)"))
        val manifest = File("src/main/AndroidManifest.xml").readText()
        assertTrue(manifest.contains("<receiver android:name=\".ReplyReceiver\" android:exported=\"false\""))
        assertTrue(manifest.contains("<receiver android:name=\".ClearFailedReceiver\" android:exported=\"false\""))
        assertTrue(compact.contains("setDeleteIntent(delete)"))
        // Id 3 removal (Android 17): cancel at once, then at +400 ms a silent group-summary update, then
        // 600 ms later cancel again, guarded by the id-3 post counter under one lock. No timeout alarm.
        // Below API 35 the same steps run only forced, and only when the removal follows a direct reply
        // (cancelFor): SystemUI keeps such a notice in the shade although it is no longer listed active.
        // A plain cancel there does not raise the removal generation, so it cannot supersede a pending
        // reply removal, and a forced removal runs one round only (a second post would re-show a false
        // "New message" notice). The spent-token cleanup in NodeController.readNotice is a reply removal too.
        assertTrue(compact.contains("manager.cancel(MESSAGES)"))
        assertTrue(compact.contains("postDelayed({updateThenCancel(context,generation,posts,round=1)},400)"))
        assertTrue(compact.contains("setGroupSummary(true)"))
        assertTrue(compact.contains("setGroupAlertBehavior(Notification.GROUP_ALERT_CHILDREN)"))
        assertTrue(compact.contains("setOnlyAlertOnce(true)"))
        assertFalse(compact.contains("setTimeoutAfter"))
        assertTrue(compact.contains("Build.VERSION.SDK_INT>=35"))
        assertTrue(compact.contains(
            "elseif(afterReply){mainHandler.postDelayed({updateThenCancel(context,generation,posts,round=1,forced=true)},400)}"))
        assertTrue(compact.contains("if(!forced&&!isMessageShowing(context))"))
        assertTrue(compact.contains("if(Build.VERSION.SDK_INT>=35||afterReply)++removalGeneration"))
        assertTrue(compact.contains("if(!proceed||forced||round>=2)return"))
        assertTrue(compact.contains("if(forced)builder.setLocalOnly(true)"))
        assertTrue(compact.contains("cancelMessage(context,afterReply=true)"))
        val readNotice = File("src/main/java/org/estudely/pathweft/NodeController.kt").readText()
            .substringAfter("internal fun readNotice").substringBefore("internal fun replyNotice")
        assertTrue("readNotice ends a spent-token leftover with the reply removal steps",
            readNotice.contains("ChatNotifications.cancelMessage(context, afterReply = true)"))
        assertTrue(compact.contains("Intent(context,ClearFailedReceiver::class.java).setAction(token)"))
        // The receiver reads the typed text from the RemoteInput results, under the token only, and logs nothing.
        val receiver = File("src/main/java/org/estudely/pathweft/MessageNotice.kt").readText()
            .substringAfter("class ReplyReceiver")
        assertTrue(receiver.contains("RemoteInput.getResultsFromIntent(intent)"))
        assertTrue(receiver.contains("getCharSequence(NoticeReply.REPLY_KEY)"))
        assertFalse(receiver.contains("Log."))
    }

    @Test fun aMutedChatStaysOutOfTheSnapshotAndIsNeverNamed() {
        val notice = MessageNotice()
        // A muted chat is not covered, however much is unread in it…
        assertFalse(notice.include(personal, setOf("p1", "p2"), emptySet(), muted = true))
        assertTrue(notice.empty)
        // …and an unmuted chat still is, as before.
        assertTrue(notice.include(group, setOf("g1"), emptySet()))
        assertEquals(setOf(group), MessageNotice.covered(notice.encode(), notice.token)!!.keys)
    }

    @Test fun oneMutedAndOneUnmutedChatGiveAOneChatPlanWithReplyForTheUnmutedOne() {
        val notice = MessageNotice()
        notice.include(personal, setOf("p1"), emptySet(), muted = true)
        notice.include(group, setOf("g1"), emptySet())
        notice.includeName(group, "Walkers")
        val encoded = notice.encode()
        val covered = MessageNotice.covered(encoded, notice.token)!!
        // The muted chat is not counted, not named and offers no Reply; the one left is a one-chat plan.
        assertEquals(mapOf(group to setOf("g1")), covered)
        assertEquals(mapOf(group to "Walkers"), MessageNotice.savedNames(encoded))
        val plan = NoticeReply.plan(true, notice.token, false,
            covered.keys.map { it to MessageNotice.savedNames(encoded)[it] })
        assertEquals(NoticeReply.TitleKind.IN, plan.kind)
        assertEquals("Walkers", plan.name)
        assertEquals(1, plan.chats)
        assertTrue(plan.reply)
        // And Mark as read over this snapshot leaves the muted chat's messages unread: it covers only the group.
        val prefs = mapOf(MessageNotice.PREF to encoded)
        val changes = MessageNotice.changes(prefs, notice.token) { null }
        assertEquals(setOf("g1"), ChatInbox.ids(JSONArray(changes.getValue(group.storageKey))))
        assertFalse(changes.containsKey(personal.storageKey))
    }

    // Muting while a notice shows (the drop, the failure notice) is covered behaviourally on device by
    // MuteNoticeTest; the snapshot side of it is the muted-include cases above.

    @Test fun removingAChatFromTheSnapshotLeavesTheOthersWithoutItsName() {
        val notice = MessageNotice()
        notice.include(personal, setOf("p1"), emptySet())
        notice.includeName(personal, "Anna")
        notice.include(group, setOf("g1"), emptySet())
        notice.includeName(group, "Walkers")
        val encoded = notice.encode()
        val remainder = MessageNotice.removeChat(encoded, personal)!!
        assertEquals(mapOf(group to setOf("g1")), MessageNotice.covered(remainder, notice.token))
        assertEquals(mapOf(group to "Walkers"), MessageNotice.savedNames(remainder))
        // The notice rebuilt from the remainder names only the remaining chat and replies only to it.
        val plan = NoticeReply.plan(true, notice.token, false,
            MessageNotice.covered(remainder, notice.token)!!.keys.map { it to MessageNotice.savedNames(remainder)[it] })
        assertEquals(NoticeReply.TitleKind.IN, plan.kind)
        assertEquals("Walkers", plan.name)
        assertTrue(plan.reply)
        // Removing the last covered chat leaves nothing: the notice goes entirely.
        assertNull(MessageNotice.removeChat(remainder, group))
        assertNull(MessageNotice.removeChat(null, group))
        assertNull(MessageNotice.removeChat("garbage", group))
    }
    @Test fun oldPersonalReadsAreMigratedOnceWhenANoticeIsMarkedRead() {
        val incoming = (1..181).map { "m$it" }
        val oldSeen = (117..180).map { "m$it" }.toSet()
        val notice = MessageNotice()
        notice.include(personal, incoming.toSet(), oldSeen)
        val prefs = mapOf(MessageNotice.PREF to notice.encode(), "owner" to "me",
            personal.storageKey to JSONArray(oldSeen).toString())
        val changes = MessageNotice.changes(prefs, notice.token) { incoming }
        assertEquals(incoming.toSet(), ChatInbox.ids(JSONArray(changes.getValue(personal.storageKey))))
        assertEquals("1", changes[ChatInbox.migrationKey(personal)])
        // The saved marker makes the migration one-time: even with exactly 64 saved marks, a later
        // notice covering only a newer arrival does not mark unread older messages as read.
        val sixtyFour = (117..180).map { "m$it" }.toSet()
        val laterIncoming = incoming + "m182"
        val laterNotice = MessageNotice()
        laterNotice.include(personal, setOf("m182"), emptySet())
        val laterPrefs = mapOf(
            MessageNotice.PREF to laterNotice.encode(),
            "owner" to "me",
            ChatInbox.migrationKey(personal) to "1",
            personal.storageKey to JSONArray(sixtyFour).toString(),
        )
        val later = MessageNotice.changes(laterPrefs, laterNotice.token) { laterIncoming }
        val readLater = ChatInbox.ids(JSONArray(later.getValue(personal.storageKey)))
        assertEquals(sixtyFour + "m182", readLater)
        assertNull(later[ChatInbox.migrationKey(personal)])
    }

    @Test fun updateWhileStoppedDefersOldCapMigrationUntilRetainedIsAvailable() {
        // Finding 2 Sequence A: pre-update chat with 64 marks (m127..m190) and a pre-update notice
        // holding only the old 64-ID incoming list (m137..m200). User updates while stopped and
        // taps "Mark as read" before starting the network (retained() returns null).
        val fullIncoming = (1..200).map { "m$it" }
        val oldSeen = (127..190).map { "m$it" }.toSet()
        val oldNoticeIds = (137..200).map { "m$it" }.toSet()
        val notice = MessageNotice()
        notice.include(personal, oldNoticeIds, oldSeen)
        val prefs = mapOf(
            MessageNotice.PREF to notice.encode(),
            "owner" to "me",
            personal.storageKey to JSONArray(oldSeen).toString(),
        )
        val offline = MessageNotice.changes(prefs, notice.token) { null }
        assertNull(offline[ChatInbox.migrationKey(personal)])
        val saved74 = ChatInbox.ids(JSONArray(offline.getValue(personal.storageKey)))
        assertEquals((127..200).map { "m$it" }.toSet(), saved74)
        // Once the network starts and full incoming arrives, migration runs and m1..m126 stay read.
        val online = ChatInbox.migratePersonalReads(personal, saved74, fullIncoming, migrated = false)
        assertTrue(online.markMigrated)
        assertEquals(fullIncoming.toSet(), online.reads)

        // Contrast: a chat with fewer than 64 saved marks before the update sets the marker even
        // while stopped, so growing past 64 marks offline never falsely marks older unread IDs read.
        val shortSeen = (51..60).map { "m$it" }.toSet()
        val shortNoticeIds = (61..120).map { "m$it" }.toSet()
        val shortNotice = MessageNotice()
        shortNotice.include(personal, shortNoticeIds, shortSeen)
        val shortPrefs = mapOf(
            MessageNotice.PREF to shortNotice.encode(),
            "owner" to "me",
            personal.storageKey to JSONArray(shortSeen).toString(),
        )
        val shortOffline = MessageNotice.changes(shortPrefs, shortNotice.token) { null }
        assertEquals("1", shortOffline[ChatInbox.migrationKey(personal)])
        val saved70 = ChatInbox.ids(JSONArray(shortOffline.getValue(personal.storageKey)))
        assertEquals((51..120).map { "m$it" }.toSet(), saved70)
        val afterStart = ChatInbox.migratePersonalReads(personal, saved70, fullIncoming, migrated = true)
        assertEquals(saved70, afterStart.reads)
    }

    @Test fun largePersonalReadSetsFitTheSavedNoticeAndPreferences() {
        val ids = (1..320).map { UUID.randomUUID().toString() }
        val notice = MessageNotice()
        notice.include(personal, ids.toSet(), emptySet())
        val encoded = notice.encode()
        assertEquals(ids.toSet(), MessageNotice.covered(encoded, notice.token)!!.getValue(personal))
        assertTrue("notice snapshot is ${encoded.length} chars", encoded.length < 20_000)
        val saved = ChatInbox.updatedReads(personal, emptySet(), ids.toSet()) { ids.toSet() }
        assertEquals(ids.toSet(), ChatInbox.readIds("me", "me", saved))
        assertTrue("read preferences are ${saved.length} chars", saved.length < 20_000)
        // A group keeps its 256 cap unchanged.
        val groupSaved = ChatInbox.updatedReads(group, emptySet(), ids.toSet()) { ids.toSet() }
        assertEquals(256, ChatInbox.readIds("me", "me", groupSaved).size)
    }

}
