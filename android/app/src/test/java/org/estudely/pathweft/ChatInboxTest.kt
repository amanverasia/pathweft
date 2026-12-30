package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test

class ChatInboxTest {
    /** E-49: a chat can be longer than the read marks. Scrolling back must not make new messages unread. */
    @Test fun readingOldMessagesKeepsTheMarksOfTheNewestOnes() {
        val key = ChatKey("c".repeat(64), false)
        val newest = (1..ChatInbox.PERSONAL_READS).map { "new$it" }.toSet()
        val old = (1..32).map { "old$it" }.toSet()
        val saved = ChatInbox.ids(org.json.JSONArray(ChatInbox.updatedReads(key, newest, old) { newest }))
        assertEquals(newest, saved)
        // What was just read is kept before marks of messages that are gone.
        val gone = (1..ChatInbox.PERSONAL_READS).map { "gone$it" }.toSet()
        val kept = ChatInbox.ids(org.json.JSONArray(ChatInbox.updatedReads(key, gone, old) { emptySet() }))
        assertTrue(kept.containsAll(old))
    }

    private val contact = ChatKey("a", false)
    private val group = ChatKey("a", true)

    @Test fun countsComeFromRetainedIncomingIdsAcrossPagesEvenWhenTheNewestTextIsMine() {
        val incoming = (1..71).map { "m$it" }
        val activity = JSONObject("""{"last":{"kind":"message","text":"hi\nwhole\u202e group",
            "author":"me","received_at_ms":2}}""").put("incoming", JSONArray(incoming + "m1"))
        val team = ChatInbox.row(group, "Team", activity, "me", incoming.takeLast(32).toSet())
        assertEquals(39, team.unread)
        assertEquals("You: hi whole group", team.preview)
        val direct = ChatInbox.row(contact, null, JSONObject("""{"incoming":["m1"],
            "last":{"kind":"message","text":"hello","author":"a","received_at_ms":1}}"""), "me", emptySet())
        assertEquals("hello", direct.preview)
        val rows = ChatInbox.sorted(listOf(direct, team))
        assertEquals(listOf(group, contact), rows.map { it.key })
        assertEquals(40, ChatInbox.Snapshot(rows, listOf("a"), 1, false).unread)
    }

    /** E-77: a group's late message lands above its bottom row; Chats sorts by when it came, not by the bottom row. */
    @Test fun aGroupMovesUpForALateMessageAboveItsBottomRow() {
        val direct = ChatInbox.row(contact, null, JSONObject("""{"incoming":[],
            "last":{"kind":"message","text":"hello","author":"a","received_at_ms":5}}"""), "me", emptySet())
        val team = ChatInbox.row(group, "Team", JSONObject("""{"incoming":[],"newest_ms":9,
            "last":{"kind":"message","text":"bottom","author":"b","received_at_ms":1}}"""), "me", emptySet())
        assertEquals(9, team.timeMs)
        assertEquals("bottom", team.preview)
        assertEquals(listOf(group, contact), ChatInbox.sorted(listOf(direct, team)).map { it.key })
        val older = ChatInbox.row(group, "Team", JSONObject("""{"incoming":[],"newest_ms":null,
            "last":{"kind":"message","text":"bottom","author":"b","received_at_ms":1}}"""), "me", emptySet())
        assertEquals(1, older.timeMs)
        val unset = ChatInbox.row(group, "Team", JSONObject("""{"incoming":[],"newest_ms":0,
            "last":{"kind":"message","text":"bottom","author":"b","received_at_ms":7}}"""), "me", emptySet())
        assertEquals("a late row without a time yet keeps the bottom row's", 7, unset.timeMs)
    }

    @Test fun storedIdsAreLocalToTheOwnerConversationAndSenderAndKeepLiveIdsOnRollover() {
        assertNotEquals(contact.storageKey, group.storageKey)
        assertNotEquals(contact.storageKey, ChatKey("b", false).storageKey)
        val prior = (ChatInbox.PERSONAL_READS downTo 1).map { "m$it" }.toSet()
        val retained = prior - "m1" + "new"
        val saved = ChatInbox.updatedReads(contact, prior, setOf("new")) { retained }
        assertEquals(retained, ChatInbox.readIds("me", "me", saved))
        assertTrue(ChatInbox.readIds("other", "me", saved).isEmpty())
        assertTrue(ChatInbox.readIds("me", "me", "broken").isEmpty())
        val groupPrior = (64 downTo 1).map { "m$it" }.toSet()
        val groupPage = ChatInbox.updatedReads(group, groupPrior, setOf("new")) { error("room remains") }
        assertEquals(65, ChatInbox.readIds("me", "me", groupPage).size)
    }

    @Test fun retractionsAndSecurityWarningsReplacePreviewsAndForgottenIdsStopCounting() {
        val last = JSONObject("""{"author":"peer","kind":"message","text":"do not preview"}""")
        val activity = JSONObject().put("last", last).put("incoming", JSONArray().put("one"))
        fun row() = ChatInbox.row(contact, null, activity, "me", setOf("forgotten"))
        assertEquals(1, row().unread)
        last.put("unconfirmed", true)
        assertEquals(RestartWording.UNCONFIRMED_MARKER, row().preview)
        last.put("plain_after_secure", true)
        assertEquals(SavedMessages.PLAIN_AFTER_SECURE_WARNING, row().preview)
        last.put("kind", "retracted")
        activity.put("incoming", JSONArray())
        assertEquals("Message retracted", row().preview)
        assertEquals(0, row().unread)
    }

    @Test fun oneDrainCombinesDuplicatesButNeverMergesSendersOrNotifiesForHiddenIdsAndControls() {
        val arrivals = ChatInbox.arrivals(JSONArray("""[
            {"event":"text_received","details":{"source":"a","message_id":"same"}},
            {"event":"text_received","details":{"source":"a","message_id":"same"}},
            {"event":"text_received","details":{"source":"b","message_id":"same"}},
            {"event":"app_text_received","details":{"source":"a","message_id":"other"}},
            {"event":"group_message_received","details":{"group":"a","message_id":"visible","retract":false}},
            {"event":"group_message_received","details":{"group":"a","message_id":"control","retract":true}},
            {"event":"group_invitation_ready","details":{"group":"a","offer":"invite"}},
            {"event":"delivery_confirmed","details":{"message_id":"sent"}}
        ]"""))
        assertEquals(mapOf(contact to setOf("same"), ChatKey("b", false) to setOf("same"),
            group to setOf("visible")), arrivals.messages)
        assertEquals(setOf("a" to "invite"), arrivals.offers)
        assertFalse(ChatInbox.shouldNotify(arrivals.messages.getValue(group), emptySet(), emptySet()))
        assertFalse(ChatInbox.shouldNotify(setOf("same"), setOf("same"), setOf("same")))
        assertTrue(ChatInbox.shouldNotify(setOf("same"), setOf("same"), emptySet()))
        assertFalse(ChatInbox.arrivals(JSONArray()).changed)
    }

    @Test fun onlyAStillActionableInvitationOnOurExactChannelProducesAnAlert() {
        val result = JSONObject("""{"invitations":[
            {"group":"g","offer":"yes","expires_ms":101,"phase":"ready","preview":{"channel":"our.chat"}},
            {"group":"g","offer":"old","expires_ms":100,"phase":"ready","preview":{"channel":"our.chat"}},
            {"group":"g","offer":"wait","expires_ms":101,"phase":"collecting"},
            {"group":"g","offer":"sent","outbound":true,"expires_ms":101,"phase":"ready","preview":{"channel":"our.chat"}},
            {"group":"g","offer":"other","expires_ms":101,"phase":"ready","preview":{"channel":"their.chat"}}
        ]}""")
        assertEquals(setOf("g" to "yes"), ChatInbox.readyInvites(result, "our.chat", 100))
    }

    /** D-99: muted rows keep their own count, but the snapshot total — the badge on every screen — leaves them out. */
    @Test fun mutedChatsStayOutOfTheUnreadTotalButKeepTheirOwnCount() {
        val muted = ChatInbox.row(contact, null, JSONObject("""{"incoming":["m1","m2"],
            "last":{"kind":"message","text":"hello","author":"a","received_at_ms":1}}"""), "me", emptySet(), muted = true)
        val loud = ChatInbox.row(group, "Team", JSONObject("""{"incoming":["m1"],
            "last":{"kind":"message","text":"hi","author":"b","received_at_ms":2}}"""), "me", emptySet())
        assertTrue(muted.muted)
        assertEquals(2, muted.unread)
        assertFalse(loud.muted)
        assertEquals(1, loud.unread)
        // Only the unmuted row counts towards the total every badge reads.
        assertEquals(1, ChatInbox.Snapshot(listOf(muted, loud), listOf("a"), 0, false).unread)
        assertEquals(0, ChatInbox.Snapshot(listOf(muted), listOf("a"), 0, false).unread)
        assertEquals(3, ChatInbox.Snapshot(listOf(muted.copy(muted = false), loud), listOf("a"), 0, false).unread)
    }

    @Test fun exportedProviderDoesNotAcceptPrivateChatCommands() {
        for (method in listOf("personal_messages", "group_activity")) {
            assertThrows(method, IllegalStateException::class.java) {
                AppAccessProtocol.validateFields(method, emptySet()) { null }
            }
        }
    }
    @Test fun personalReadMarksCoverTheWholeRetainedChatPastTheOld64() {
        val all = (1..ChatInbox.PERSONAL_READS).map { "m$it" }.toSet()
        val saved = ChatInbox.updatedReads(contact, emptySet(), all) { all }
        assertEquals(all, ChatInbox.readIds("me", "me", saved))
        // 100, 180 and 300 unread all count without sticking at 64, and the badge shows 99+.
        for (count in listOf(100, 180, 300)) {
            val incoming = (1..count).map { "u$it" }
            val activity = JSONObject().put("last", JSONObject().put("author", "peer").put("kind", "message")
                .put("text", "hi").put("received_at_ms", 1)).put("incoming", JSONArray(incoming))
            val row = ChatInbox.row(contact, null, activity, "me", emptySet())
            assertEquals(count, row.unread)
            assertEquals(count, ChatInbox.Snapshot(listOf(row), listOf("a"), 0, false).unread)
        }
        // Reading the chat clears all 300 marks and the next text counts from 1.
        val incoming = (1..300).map { "u$it" }.toSet()
        val read = ChatInbox.updatedReads(contact, emptySet(), incoming) { incoming }
        assertEquals(300, ChatInbox.readIds("me", "me", read).size)
        val next = JSONObject().put("last", JSONObject().put("author", "peer").put("kind", "message")
            .put("text", "next").put("received_at_ms", 2))
            .put("incoming", JSONArray(incoming + "u301"))
        assertEquals(1, ChatInbox.row(contact, null, next, "me", ChatInbox.readIds("me", "me", read)).unread)
    }

    @Test fun updateMigratesOldPersonalReadMarksOlderThanTheOldestOnce() {
        val incoming = (1..300).map { "m$it" }
        // An old phone kept only the newest 64 read marks of this fully read chat.
        val oldSeen = incoming.takeLast(64).toSet()
        val migrated = ChatInbox.migratePersonalReads(contact, oldSeen, incoming, migrated = false)
        assertEquals(incoming.toSet(), migrated.reads)
        assertTrue(migrated.readsChanged)
        assertTrue(migrated.markMigrated)
        val activity = JSONObject().put("last", JSONObject().put("author", "peer").put("kind", "message")
            .put("text", "hi").put("received_at_ms", 1)).put("incoming", JSONArray(incoming))
        assertEquals(0, ChatInbox.row(contact, null, activity, "me", migrated.reads).unread)
        // Without retained incoming IDs, a chat with 64+ marks must NOT set the migrated marker.
        val deferred = ChatInbox.migratePersonalReads(contact, oldSeen, incoming = null, migrated = false)
        assertEquals(oldSeen, deferred.reads)
        assertFalse(deferred.readsChanged)
        assertFalse(deferred.markMigrated)
        // Once retained arrives later (even after marks grew past 64 while offline), migration runs.
        val grewOffline = (127..200).map { "m$it" }.toSet()
        val online = ChatInbox.migratePersonalReads(contact, grewOffline, (1..200).map { "m$it" }, migrated = false)
        assertEquals((1..200).map { "m$it" }.toSet(), online.reads)
        assertTrue(online.readsChanged)
        assertTrue(online.markMigrated)
        // The saved migration marker prevents a later read set of 64 from being expanded again.
        val fresh = incoming.takeLast(64).toSet()
        val skipped = ChatInbox.migratePersonalReads(contact, fresh, incoming, migrated = true)
        assertEquals(fresh, skipped.reads)
        assertFalse(skipped.readsChanged)
        assertFalse(skipped.markMigrated)
        assertEquals(236, ChatInbox.row(contact, null, activity, "me", skipped.reads).unread)
        // A shorter saved set was not truncated by the old cap, so older messages stay unread and it marks migrated.
        val short = incoming.takeLast(10).toSet()
        val shortResult = ChatInbox.migratePersonalReads(contact, short, incoming = null, migrated = false)
        assertEquals(short, shortResult.reads)
        assertFalse(shortResult.readsChanged)
        assertTrue(shortResult.markMigrated)
        assertEquals(290, ChatInbox.row(contact, null, activity, "me", shortResult.reads).unread)
        // More than 64 unread at update: marks of older messages stay as they were and newer unread stay unread.
        val oldRead = incoming.take(64).toSet()
        val keptUnread = ChatInbox.migratePersonalReads(contact, oldRead, incoming, migrated = false)
        assertEquals(oldRead, keptUnread.reads)
        assertFalse(keptUnread.readsChanged)
        assertTrue(keptUnread.markMigrated)
        assertEquals(236, ChatInbox.row(contact, null, activity, "me", keptUnread.reads).unread)
        // Groups keep their 256 marks and are never migrated as personal chats.
        val groupResult = ChatInbox.migratePersonalReads(group, oldSeen, incoming, migrated = false)
        assertEquals(oldSeen, groupResult.reads)
        assertFalse(groupResult.readsChanged)
        assertFalse(groupResult.markMigrated)
        assertEquals(256, ChatInbox.readsCap(group))
        assertEquals(320, ChatInbox.readsCap(contact))
    }

    @Test fun markDefersMigrationWhenRetainedIsUnavailableAndNeverDoubleReadsInbox() {
        val incoming = (1..200).map { "m$it" }
        val preUpdate = (127..190).map { "m$it" }.toSet()
        // Finding 2 Sequence B: pre-update chat with 64 marks, mark() runs while retained() is null.
        var fetches = 0
        val offlineMark = ChatInbox.planMark(contact, preUpdate, setOf("m191"),
            migrated = false, sameOwner = true) { fetches++; null }
        assertEquals(1, fetches)
        assertFalse(offlineMark.markMigrated)
        assertTrue(offlineMark.changed)
        val saved65 = ChatInbox.readIds("me", "me", offlineMark.reads)
        assertEquals(65, saved65.size)
        // When the network/node returns, the 65 unmigrated marks still migrate m1..m126, leaving m192..m200 unread.
        val afterReconnect = ChatInbox.migratePersonalReads(contact, saved65, incoming, migrated = false)
        assertTrue(afterReconnect.markMigrated)
        assertEquals((1..191).map { "m$it" }.toSet(), afterReconnect.reads)

        // Exactly 64 marks written by the new version mark the chat migrated immediately (same or new owner).
        val sixtyFour = (137..200).map { "m$it" }.toSet()
        for (sameOwner in listOf(true, false)) {
            var calls = 0
            val written = ChatInbox.planMark(contact, emptySet(), sixtyFour,
                migrated = false, sameOwner = sameOwner) { calls++; incoming }
            assertEquals(0, calls)
            assertTrue(written.markMigrated)
            assertEquals(sixtyFour, ChatInbox.readIds("me", "me", written.reads))
            // A later snapshot with the marker set must not expand m1..m136 as read.
            val later = ChatInbox.migratePersonalReads(contact, sixtyFour, incoming, migrated = true)
            assertEquals(sixtyFour, later.reads)
            assertFalse(later.readsChanged)
        }

        // Finding 4: no double read of the inbox when marking, even when both migration and cap rollover run.
        val full = (1..320).map { "m$it" }
        val preCap = (257..320).map { "m$it" }.toSet()
        var singleReads = 0
        val oneRead = ChatInbox.planMark(contact, preCap, setOf("m321"),
            migrated = false, sameOwner = true) { singleReads++; full }
        assertEquals(1, singleReads)
        assertTrue(oneRead.markMigrated)
        assertEquals(ChatInbox.PERSONAL_READS, ChatInbox.readIds("me", "me", oneRead.reads).size)

        // When the newest page already supplied incoming IDs, mark does zero extra inbox reads.
        var zeroReads = 0
        val fromPage = ChatInbox.planMark(contact, preCap, full.toSet() + "m321",
            migrated = false, sameOwner = true, retainedIncoming = full) { zeroReads++; full }
        assertEquals(0, zeroReads)
        assertTrue(fromPage.markMigrated)
        assertEquals(ChatInbox.PERSONAL_READS, ChatInbox.readIds("me", "me", fromPage.reads).size)
    }

}
