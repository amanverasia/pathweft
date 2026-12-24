package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test

class ChatInboxTest {
    /** E-49: a chat can be longer than the read marks. Scrolling back must not make new messages unread. */
    @Test fun readingOldMessagesKeepsTheMarksOfTheNewestOnes() {
        val key = ChatKey("c".repeat(64), false)
        val newest = (1..64).map { "new$it" }.toSet()
        val old = (1..32).map { "old$it" }.toSet()
        val saved = ChatInbox.ids(org.json.JSONArray(ChatInbox.updatedReads(key, newest, old) { newest }))
        assertEquals(newest, saved)
        // What was just read is kept before marks of messages that are gone.
        val gone = (1..64).map { "gone$it" }.toSet()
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
        val prior = (64 downTo 1).map { "m$it" }.toSet()
        val retained = prior - "m1" + "new"
        val saved = ChatInbox.updatedReads(contact, prior, setOf("new")) { retained }
        assertEquals(retained, ChatInbox.readIds("me", "me", saved))
        assertTrue(ChatInbox.readIds("other", "me", saved).isEmpty())
        assertTrue(ChatInbox.readIds("me", "me", "broken").isEmpty())
        val groupPage = ChatInbox.updatedReads(group, prior, setOf("new")) { error("room remains") }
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
}
