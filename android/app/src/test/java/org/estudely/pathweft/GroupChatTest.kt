package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test

class GroupChatTest {
    @Test fun numberCheckKeepsTheDraftUntilThePostIsActuallyQueued() {
        val pending = JSONObject("""{"ok":true,"result":{"queued":false,"deferred":"checking_numbers"}}""")
        assertTrue(GroupChat.checkingNumbers(pending))
        assertFalse(GroupChat.outcome(pending, false).queued)
        val note = "Waiting to check your old message numbers. Connect to another member to send."
        val failed = JSONObject().put("ok", false).put("error", note)
        assertFalse(GroupChat.checkingNumbers(failed))
        assertFalse(GroupChat.outcome(failed, false).queued)
        assertEquals(note, GroupChat.outcome(failed, false).note)
        val sent = JSONObject("""{"ok":true,"result":{"queued":true,"fanout_copies":1}}""")
        assertFalse(GroupChat.checkingNumbers(sent))
        assertTrue(GroupChat.outcome(sent, false).queued)
    }

    @Test fun aWaitingPostPollsUntilTheCheckEndsAndIsSentOnce() {
        val until = 62_000L
        fun reach(json: String) = JSONObject(json)
        val checking = reach("""{"ok":true,"result":{"total":3,"checking_numbers":true}}""")
        val stalled = reach("""{"ok":true,"result":{"total":3,"checking_numbers":false}}""")
        val done = reach("""{"ok":true,"result":{"total":3}}""")
        val busy = JSONObject().put("ok", false).put("error", GroupChat.BUSY)
        val stopped = JSONObject().put("ok", false).put("error", "Start the network first")
        assertEquals(GroupChat.NumberStep.POLL, GroupChat.numberStep(checking, 1_000, until))
        // A full worker queue is not the end of the wait.
        assertEquals(GroupChat.NumberStep.POLL, GroupChat.numberStep(busy, 1_000, until))
        assertEquals(GroupChat.NumberStep.STOP, GroupChat.numberStep(stopped, 1_000, until))
        assertEquals(GroupChat.NumberStep.FAIL, GroupChat.numberStep(stalled, 1_000, until))
        assertEquals(GroupChat.NumberStep.RESUBMIT, GroupChat.numberStep(done, 1_000, until))
        // Past the limit nothing is sent again, whatever the node says.
        for (reply in listOf(checking, busy, done)) assertEquals(GroupChat.NumberStep.FAIL, GroupChat.numberStep(reply, until, until))
    }

    @Test fun nameAndTextHaveDifferentWireLimits() {
        assertNull(GroupChat.nameProblem("Team 1"))
        for (bad in listOf("", "One  two", " Three", "Four ", "Café", "X".repeat(49))) {
            assertNotNull(bad, GroupChat.nameProblem(bad))
        }
        assertNull(GroupChat.textProblem("🌱".repeat(1000)))
        assertNotNull(GroupChat.textProblem("🌱".repeat(1000) + "a"))
        assertNotNull(GroupChat.textProblem("hello\u0000"))
        assertNotNull(GroupChat.textProblem("  \n\u202e"))
    }

    @Test fun aPageCarriesTheSendingTimeOnlyWhenPositive() {
        val page = GroupChat.page(JSONObject("""{"messages":[
            {"kind":"message","message_id":"a","author":"p","text":"hi","received_at_ms":5000000,"sent_at_ms":1000000},
            {"kind":"message","message_id":"b","author":"p","text":"ho","received_at_ms":5000000,"sent_at_ms":0}]}"""), 0)
        assertEquals(1000000L, page.messages[0].sentAtMs)
        assertNull(page.messages[1].sentAtMs)
    }

    @Test fun hiddenRowsAndRetractedTextDoNotReachTheScreen() {
        val rows = JSONArray()
        for (kind in listOf("message", "hidden", "retract", "pending_retract", "retracted")) {
            rows.put(JSONObject().put("kind", kind).put("author", "author").put("message_id", kind)
                .put("text", if (kind == "message") "he\u202ello" else "gone").put("can_retract", true))
        }
        val page = GroupChat.page(JSONObject().put("messages", rows).put("next_start", 32), 0)
        assertEquals(listOf("hello", null), page.messages.map { it.text })
        assertEquals(listOf(true, false), page.messages.map { it.canRetract })
        assertEquals(32, page.older)
    }

    @Test fun aGroupPageSaysWhichMessageArrivedLastAndWhatArrivedAboveOlderOnes() {
        val page = GroupChat.page(JSONObject("""{"messages":[
            {"kind":"message","message_id":"a","author":"p","text":"fetched later","earlier":true},
            {"kind":"retracted","message_id":"b","author":"p","earlier":true},
            {"kind":"message","message_id":"c","author":"p","text":"there before"}],
            "next_start":null,"last_arrived":"a","earlier":2,"earlier_ids":["a","z"]}"""), 0)
        assertEquals(listOf(true, false, false), page.messages.map { it.earlier })
        assertEquals("a", page.lastArrived)
        assertEquals(2, page.earlier)
        assertEquals(setOf("a", "z"), page.earlierIds)
        // A node from before the IDs only counts.
        assertNull(GroupChat.page(JSONObject("""{"messages":[],"earlier":1}"""), 0).earlierIds)
        // A node that was not asked with `since`, or one from before E-72, says neither.
        val plain = GroupChat.page(JSONObject("""{"messages":[]}"""), 0)
        assertNull(plain.lastArrived)
        assertNull(plain.earlier)
        assertNull(plain.earlierIds)
    }

    private fun row(id: String, earlier: Boolean = false) = GroupChat.Message(id, "p", 0, "text", false, earlier = earlier)

    @Test fun earlierMessagesCountOnlyWhatWasNotOnScreen() {
        val above = GroupChat.Earlier()
        assertNull(above.since)
        // The first page only says what arrived last: the count starts from there.
        above.read(GroupChat.Page(listOf(row("old")), null, lastArrived = "old"), emptySet())
        assertEquals("old", above.since)
        assertEquals(0, above.unseen)
        // Two arrived above older messages: one on this page, one on an older page.
        val newest = GroupChat.Page(listOf(row("m1", earlier = true), row("old"), row("new")), 32, lastArrived = "m1", earlier = 2)
        above.read(newest, emptySet())
        assertEquals(2, above.unseen)
        assertEquals("old", above.since)
        assertEquals("m1", above.next(newest)?.id)
        assertTrue(above.viewed(newest, listOf("m1", "new")))
        assertEquals(1, above.unseen)
        assertNull("the other one is on an older page", above.next(newest))
        assertFalse(above.viewed(newest, listOf("new")))
        val older = GroupChat.Page(listOf(row("m0", earlier = true)), null, lastArrived = "m1", earlier = 2)
        above.read(older, setOf("m1"))
        assertEquals(1, above.unseen)
        assertEquals("m0", above.next(older)?.id)
        above.viewed(older, listOf("m0"))
        assertEquals(0, above.unseen)
        // With nothing left to see, the next read counts again from the message that arrived last.
        above.read(newest, setOf("m0", "m1"))
        assertEquals("m1", above.since)
        assertEquals(0, above.unseen)
        // What was seen is kept when Android builds the screen again.
        val kept = GroupChat.Earlier("old", listOf("m1"))
        kept.read(newest, emptySet())
        assertEquals(1, kept.unseen)
        assertEquals(setOf("m1"), kept.seenIds)
    }

    @Test fun aSinceThatNamesNothingStartsTheCountAgainAndARetractedOneIsNoLongerCounted() {
        val above = GroupChat.Earlier("gone", listOf("x"))
        above.read(GroupChat.Page(listOf(row("a")), null, lastArrived = "a", earlier = null), setOf("x"))
        assertEquals("the count goes on from the same message", "a", above.since)
        assertEquals(0, above.unseen)
        assertTrue(above.seenIds.isEmpty())
        // Two were counted and one was seen; then the seen one is retracted and the node counts only the other.
        above.read(GroupChat.Page(listOf(row("x", earlier = true), row("y", earlier = true), row("a")), null, "a", 2), setOf("x"))
        assertEquals(1, above.unseen)
        above.read(GroupChat.Page(listOf(row("x"), row("y", earlier = true), row("a")), null, "a", 1), setOf("x"))
        assertEquals("the retracted one does not hide the one still to see", 1, above.unseen)
    }

    @Test fun aSeenOneRetractedWhileOnAnotherPageIsNoLongerCounted() {
        val above = GroupChat.Earlier("a")
        // x is on an older page and was seen there; y is on the newest page and not seen yet.
        val ids = setOf("x", "y")
        above.read(GroupChat.Page(listOf(row("x", earlier = true)), null, "y", 2, ids), setOf("x"))
        assertEquals(1, above.unseen)
        // x is retracted while the newest page is on screen: the node counts only y, and x is not on this page.
        above.read(GroupChat.Page(listOf(row("y", earlier = true), row("a")), 32, "y", 1, setOf("y")), setOf("a"))
        assertEquals("y is still to see", 1, above.unseen)
        assertEquals("the count goes on from the same message", "a", above.since)
        assertTrue(above.seenIds.isEmpty())
    }

    @Test fun onlyAQueuedWriteClearsTheDraftAndQueueingDoesNotClaimDelivery() {
        fun result(body: String) = GroupChat.outcome(JSONObject().put("ok", true).put("result", JSONObject(body)), false)
        assertFalse(result("""{"queued":false,"deferred":"no_history"}""").queued)
        assertFalse(result("""{"queued":false,"refused":"not_authorised"}""").queued)
        val sent = result("""{"queued":true,"fanout_copies":2,"skipped_count":1}""")
        assertTrue(sent.queued)
        assertTrue(sent.note.contains("queued for 2 members"))
        assertTrue(sent.note.contains("Skipped: 1"))
        assertFalse(sent.note.contains("delivered", ignoreCase = true))
        assertTrue(result("""{"queued":true,"fanout_copies":0}""").note.contains("here only"))
    }

    @Test fun deliveryCountsOnlyConfirmedCopiesAndKeepsUnknownHistoryDistinct() {
        val states = listOf("delivered", "in_flight", "queued", "unconfirmed", "expired", "cancelled",
            "cancelled_removed", "skipped", "unknown")
        val copies = JSONArray(states.mapIndexed { i, state ->
            JSONObject().put("member", "peer$i").put("state", state)
        })
        val row = JSONObject("""{"kind":"message","author":"me","message_id":"one","text":"hello"}""")
            .put("deliveries", copies)
        fun message() = GroupChat.page(JSONObject().put("messages", JSONArray().put(row)), 0).messages.single()
        val deliveries = message().deliveries!!
        assertEquals(states, deliveries.map { it.state })
        assertEquals("peer3", deliveries[3].member)
        assertEquals("Delivered to 1 of 9 · 1 skipped", GroupChat.deliverySummary(deliveries))
        assertEquals("Delivery unconfirmed", GroupChat.stateLabel(deliveries[3].state))
        assertEquals("Status unavailable", GroupChat.stateLabel(deliveries.last().state))
        assertEquals("Saved here only", GroupChat.deliverySummary(emptyList()))
        assertEquals("Delivery history unavailable", GroupChat.deliverySummary(null))
        row.put("kind", "retracted")
        assertNull(message().deliveries)
    }

    @Test fun personalQueueRequiresASavedIdAndPersonalHistoryKeepsSecurityWarnings() {
        val full = GroupChat.personalOutcome(JSONObject("""{"ok":false,"error":"outbox full; forget terminal entries first"}"""))
        assertFalse(full.queued)
        assertTrue(full.note, full.note.contains("still waiting") && "terminal" !in full.note)
        assertFalse(GroupChat.personalOutcome(JSONObject("""{"ok":true,"result":{}}""")).queued)
        assertTrue(GroupChat.personalOutcome(JSONObject("""{"ok":true,"result":{"message_id":"one"}}""")).queued)
        val page = GroupChat.page(JSONObject("""{"messages":[
            {"kind":"message","message_id":"one","author":"me","text":"hi","state":"in_flight"},
            {"kind":"message","message_id":"one","author":"peer","text":"hello",
                "plain_after_secure":true,"unconfirmed":true}]}"""), 0)
        assertEquals("in_flight", page.messages[0].state)
        assertEquals(SavedMessages.markers(true, true), page.messages[1].warnings)
        assertFalse(page.messages.any { it.canRetract })
    }

    @Test fun theCounterWarnsNearAndOverTheLimit() {
        assertEquals(GroupChat.CounterMode.HIDDEN, GroupChat.counterMode(399))
        assertEquals(GroupChat.CounterMode.BYTES, GroupChat.counterMode(400))
        assertEquals(GroupChat.CounterMode.BYTES, GroupChat.counterMode(512))
        assertEquals(GroupChat.CounterMode.PARTS, GroupChat.counterMode(513))
        assertEquals(GroupChat.CounterMode.PARTS, GroupChat.counterMode(3499))
        assertEquals(GroupChat.CounterMode.NEAR_LIMIT, GroupChat.counterMode(3500))
        assertEquals(GroupChat.CounterMode.NEAR_LIMIT, GroupChat.counterMode(4000))
        assertEquals(GroupChat.CounterMode.TOO_LONG, GroupChat.counterMode(4001))
    }

    @Test fun aPartlySentLongTextSaysSoAndKeepsOnlyTheRest() {
        val reply = JSONObject("""{"ok":true,"result":{"queued":true,"partial":2,"parts":5,"rest":"the rest","fanout_copies":3,"message_id":"x","seq":7}}""")
        val outcome = GroupChat.outcome(reply, retract = false)
        assertTrue(outcome.queued)
        assertEquals(R.string.chat_screen_sent_some_rest, outcome.noteRes)
        assertEquals(listOf(2, 5), outcome.noteArgs)
        // Every part saved: nothing is left to send again.
        val allSaved = JSONObject("""{"ok":true,"result":{"queued":true,"partial":5,"parts":5,"rest":"","fanout_copies":3,"message_id":"x","seq":7}}""")
        val allOutcome = GroupChat.outcome(allSaved, false)
        assertEquals(R.string.chat_screen_saved_will_send, allOutcome.noteRes)
        assertEquals(listOf(5), allOutcome.noteArgs)
        assertEquals(null, allOutcome.rest)
        assertEquals("the rest", outcome.rest)
        // Without a partial count the ordinary note stands and nothing is kept back.
        val whole = GroupChat.outcome(
            JSONObject("""{"ok":true,"result":{"queued":true,"fanout_copies":3}}"""), retract = false)
        assertEquals("Message queued for 3 members.", whole.note)
        assertEquals(null, whole.rest)
    }

    @Test fun theComposerTakes4000BytesAndCountsThePartsItGoesAs() {
        assertEquals(4000, GroupChat.MAX_BYTES)
        assertEquals(512, GroupChat.PART_BYTES)
        assertEquals(400, GroupChat.COUNTER_FROM_BYTES)
        assertNull(GroupChat.textProblem("a".repeat(4000)))
        assertEquals("Shorten your message to 4000 UTF-8 bytes.", GroupChat.textProblem("a".repeat(4001)))
        assertEquals(1, GroupChat.partCount("hello"))
        assertEquals(1, GroupChat.partCount("a".repeat(512)))
        assertEquals(2, GroupChat.partCount("a".repeat(513)))
        assertEquals(8, GroupChat.partCount("a".repeat(4000)))
        // Fewer than 400 bytes shows no counter; from 400 the byte count shows.
        assertTrue(GroupChat.utf8Bytes("a".repeat(399)) < GroupChat.COUNTER_FROM_BYTES)
        assertTrue(GroupChat.utf8Bytes("a".repeat(400)) >= GroupChat.COUNTER_FROM_BYTES)
    }

    @Test fun theComposerSplitMatchesTheSharedFixtures() {
        // The same file the node's split test reads, so the two rules cannot drift apart.
        var dir: java.io.File? = java.io.File("").absoluteFile
        var file: java.io.File? = null
        while (dir != null && file == null) {
            val candidate = java.io.File(dir, "crates/pathweft-node/src/text_split_cases.json")
            if (candidate.isFile) file = candidate else dir = dir.parentFile
        }
        val root = org.json.JSONObject(file!!.readText(Charsets.UTF_8))
        val cases = root.getJSONArray("cases")
        for (index in 0 until cases.length()) {
            val case = cases.getJSONObject(index)
            val name = case.getString("name")
            val expected = case.getJSONArray("parts")
            val lengths = GroupChat.splitParts(case.getString("text")).map { GroupChat.utf8Bytes(it) }
            assertEquals("case $name", expected.length(), lengths.size)
            for (part in 0 until expected.length()) assertEquals("case $name part $part", expected.getInt(part), lengths[part])
            assertTrue("case $name sends no whitespace-only part", lengths.size == 1 || case.getString("text").isNotBlank())
        }
    }

    @Test fun theComposerSplitMatchesTheNodeSplit() {
        // Words: joined with single spaces the parts give the text back.
        val words = "word ".repeat(300).trim()
        val parts = GroupChat.splitParts(words)
        assertEquals(words, parts.joinToString(" "))
        assertTrue(parts.all { GroupChat.utf8Bytes(it) <= GroupChat.PART_BYTES && it.isNotEmpty() })
        // Only spaces: 511 a part, one dropped at each cut.
        val spaces = GroupChat.splitParts(" ".repeat(4000))
        assertEquals(8, spaces.size)
        assertEquals(4000 - 7, spaces.sumOf { GroupChat.utf8Bytes(it) })
        // Lines: joined with line ends the text comes back.
        val lines = (0 until 200).joinToString("\n") { "line $it" }
        assertEquals(lines, GroupChat.splitParts(lines).joinToString("\n"))
        // A long multibyte word cuts at character boundaries only.
        val word = "é".repeat(600)
        val wordParts = GroupChat.splitParts(word)
        assertEquals(512, GroupChat.utf8Bytes(wordParts[0]))
        assertEquals(word, wordParts.joinToString(""))
        // A combining mark stays with its letter (the node backs the cut off to 510 bytes).
        val combining = "e\u0301".repeat(200)
        val combiningParts = GroupChat.splitParts(combining)
        assertEquals(510, GroupChat.utf8Bytes(combiningParts[0]))
        assertEquals(combining, combiningParts.joinToString(""))
        // A Hindi conjunct is not torn apart (510 would land before the last consonant).
        val hindi = "क\u094Dष".repeat(100)
        val hindiParts = GroupChat.splitParts(hindi)
        assertEquals(504, GroupChat.utf8Bytes(hindiParts[0]))
        assertTrue(hindiParts[0].endsWith("ष"))
        assertEquals(hindi, hindiParts.joinToString(""))
        // A ZWJ family is not torn apart.
        val family = "👨\u200D👩\u200D👧\u200D👦".repeat(30)
        val familyParts = GroupChat.splitParts(family)
        assertEquals(500, GroupChat.utf8Bytes(familyParts[0]))
        assertEquals(family, familyParts.joinToString(""))
        // A flag is not split between its two halves.
        val flag = "x" + "🇮🇳".repeat(100)
        val flagParts = GroupChat.splitParts(flag)
        assertEquals(505, GroupChat.utf8Bytes(flagParts[0]))
        assertEquals(flag, flagParts.joinToString(""))
    }
}
