package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class ChatReadRuleTest {
    @Test fun wholeChatIsMarkedReadOnlyWhenActiveFocusedLatestNewestInViewAndNotSearching() {
        assertTrue(ChatReadRule.marksWholeChat(
            active = true, focused = true, latestPage = true, newestInView = true, searchActive = false))
        // Only the list is open, or the screen is locked.
        assertFalse(ChatReadRule.marksWholeChat(
            active = false, focused = true, latestPage = true, newestInView = true, searchActive = false))
        // A dialog covers the chat, or the window lost focus.
        assertFalse(ChatReadRule.marksWholeChat(
            active = true, focused = false, latestPage = true, newestInView = true, searchActive = false))
        // An older page, a page being turned, or a search hit at an older place.
        assertFalse(ChatReadRule.marksWholeChat(
            active = true, focused = true, latestPage = false, newestInView = true, searchActive = false))
        // On the latest page but scrolled up so the newest message is not in view.
        assertFalse(ChatReadRule.marksWholeChat(
            active = true, focused = true, latestPage = true, newestInView = false, searchActive = false))
        // The in-chat search panel or a search jump is active.
        assertFalse(ChatReadRule.marksWholeChat(
            active = true, focused = true, latestPage = true, newestInView = true, searchActive = true))
    }

    @Test fun openingAChatMarksEveryIncomingIdAndTheNextMessageCountsFromOne() {
        val key = ChatKey("a".repeat(64), false)
        val incoming = (1..100).map { "m$it" }
        val read = ChatInbox.updatedReads(key, emptySet(), incoming.toSet()) { incoming.toSet() }
        val seen = ChatInbox.readIds("me", "me", read)
        assertEquals(incoming.toSet(), seen)
        val last = JSONObject().put("author", "peer").put("kind", "message").put("text", "hello").put("received_at_ms", 1)
        val activity = JSONObject().put("last", last).put("incoming", JSONArray(incoming))
        assertEquals(0, ChatInbox.row(key, null, activity, "me", seen).unread)
        val nextIncoming = incoming + "m101"
        val next = JSONObject().put("last", last).put("incoming", JSONArray(nextIncoming))
        assertEquals(1, ChatInbox.row(key, null, next, "me", seen).unread)
        // The rule applies to group chats too: their 256-ID cap still keeps all read marks.
        val group = ChatKey("b".repeat(64), true)
        val groupIncoming = (1..100).map { "g$it" }
        val groupRead = ChatInbox.updatedReads(group, emptySet(), groupIncoming.toSet()) { groupIncoming.toSet() }
        assertEquals(groupIncoming.toSet(), ChatInbox.readIds("me", "me", groupRead))
    }

    @Test fun markingTheWholeChatReadDoesNotHideTheEarlierMessagesAboveNote() {
        val peer = "peer"
        val earlier = GroupChat.Message("old1", peer, 1, "arrived above", false, earlier = true)
        val page = GroupChat.Page(
            listOf(earlier, GroupChat.Message("new", peer, 2, "newest", false)), 1,
            lastArrived = "last", earlier = 1, earlierIds = setOf("old1"))
        val above = GroupChat.Earlier("last")
        above.read(page, emptySet())
        assertEquals(1, above.unseen)
        // D-141 marks every incoming ID read at once; the note still waits for the earlier row on screen.
        val group = ChatKey("b".repeat(64), true)
        val read = ChatInbox.updatedReads(group, emptySet(), setOf("old1", "new")) { setOf("old1", "new") }
        assertTrue(ChatInbox.readIds("me", "me", read).containsAll(setOf("old1", "new")))
        assertEquals(1, above.unseen)
        assertEquals("old1", above.next(page)?.id)
        assertTrue(above.viewed(page, listOf("old1")))
        assertEquals(0, above.unseen)
    }

    @Test fun latestPageIncomingSnapshotLeavesLaterArrivalUnreadAndOlderNodeOmitsIt() {
        val key = ChatKey("a".repeat(64), false)
        val ids = (1..100).map { "m$it" }
        val msg = JSONObject().put("message_id", "m100").put("author", key.id)
            .put("received_at_ms", 100L).put("kind", "message").put("text", "newest")
        val reply = JSONObject().put("messages", JSONArray().put(msg)).put("incoming", JSONArray(ids))
        val page = GroupChat.page(reply, start = 0)
        assertEquals(ids, page.incoming)
        // A message arriving after the page read is not in page.incoming, so marking page.incoming
        // keeps it unread (Finding 1 race).
        val pageIncoming = page.incoming!!
        var retainedCalls = 0
        val plan = ChatInbox.planMark(key, emptySet(), pageIncoming.toSet(),
            migrated = true, sameOwner = true, retainedIncoming = pageIncoming) { retainedCalls++; emptyList() }
        assertEquals(0, retainedCalls)
        val seen = ChatInbox.readIds("me", "me", plan.reads)
        assertEquals(ids.toSet(), seen)
        val afterArrival = JSONObject().put("last", msg).put("incoming", JSONArray(ids + "m101"))
        assertEquals(1, ChatInbox.row(key, null, afterArrival, "me", seen).unread)
        // An older node reply (or an older page) without `incoming` yields null so only visible rows mark read.
        val olderNodeReply = JSONObject().put("messages", JSONArray().put(msg))
        assertNull(GroupChat.page(olderNodeReply, start = 0).incoming)
    }
}
