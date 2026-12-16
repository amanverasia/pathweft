package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test

/**
 * Row JSON here copies the shape written by `Sessions::sessions` in `crates/pathweft-node/src/sessions.rs`
 * (the default row, then `restart_pending`, `restart_request`, `restarts` = the `RestartEntry` log with
 * `seq`, `at_ms`, `how` and `first_flight`) and the `text_received` details emitted in `node.rs`
 * (`unconfirmed: true` only from a pending record).
 */
class SecureSessionsTest {
    private val alice = "a".repeat(64)
    private val bob = "b".repeat(64)
    private val time: (Long) -> String = { "t$it" }

    private fun row(
        id: String,
        strict: Boolean = false,
        request: JSONObject? = null,
        pending: JSONObject? = null,
        silent: Boolean = false,
        restarts: JSONArray = JSONArray(),
    ) = JSONObject().put("id", id).put("hello_issued_unused", 1).put("hello_acked", true)
        .put("peer_hello_id", 7).put("peer_speaks_protocol", true)
        .put("conversation", "secure").put("session", "established").put("first_flight", "hello")
        .put("peer_secure_seen", true)
        .put("restart_pending", pending ?: JSONObject.NULL).put("restarts", restarts)
        .put("strict_restart", strict).put("restart_request", request ?: JSONObject.NULL)
        .put("peer_silent", silent)

    private fun sessions(vararg rows: JSONObject) =
        JSONObject().put("forward_secrecy", true).put("sessions", JSONArray(rows.toList()))

    private fun request(received: Long, approved: Boolean = false, firstFlight: String = "hello") =
        JSONObject().put("first_flight", firstFlight).put("received_ms", received).put("approved", approved)

    private fun mark(seq: Long, at: Long, how: String = "confirmed", firstFlight: String? = "hello") =
        JSONObject().put("seq", seq).put("at_ms", at).put("how", how).put("first_flight", firstFlight ?: JSONObject.NULL)

    @Test fun forwardSecrecyOffShowsNothing() {
        val off = SecureSessions.parse(JSONObject().put("forward_secrecy", false).put("sessions", JSONArray()))
        assertFalse(off.enabled)
        assertTrue(off.rows.isEmpty())
        assertNull(SecureSessions.summary(off, 0))
        assertFalse(SecureSessions.parse(null).enabled)
        // A malformed answer never turns the screens on.
        assertFalse(SecureSessions.parse(JSONObject().put("forward_secrecy", "true")).enabled)
        val state = RestartUiState(openRequests = mapOf(alice to 5L))
        assertSame(state, state.reconcile(off, 100, time))
    }

    @Test fun parsesEveryRestartFieldOfARow() {
        val view = SecureSessions.parse(sessions(
            row(alice, strict = true, request = request(500, firstFlight = "fallback"),
                pending = JSONObject().put("first_flight", "hello").put("since_ms", 400), silent = true,
                restarts = JSONArray().put(mark(2, 300, "lost", null)).put(mark(1, 200))),
            row(bob),
            JSONObject().put("strict_restart", true),
        ))
        assertTrue(view.enabled)
        assertEquals(1, view.malformed)
        val a = view.row(alice)!!
        assertTrue(a.strict)
        assertEquals(RestartRequest("fallback", 500, false), a.request)
        assertEquals(PendingRestart("hello", 400), a.pending)
        assertTrue(a.peerSilent)
        assertEquals(listOf(1L, 2L), a.restarts.map { it.seq })
        assertEquals(RestartMark(alice, 2, 300, "lost", null), a.restarts[1])
        val b = view.row(bob)!!
        assertFalse(b.strict || b.peerSilent || b.waitingForAnswer)
        assertNull(b.request)
        assertNull(b.pending)
        assertEquals(1, view.waitingRequests)
        assertEquals(1, view.silentContacts)
        assertEquals("1 restart request · 1 contact not answering · 2 notices", SecureSessions.summary(view, 2))
    }

    @Test fun anApprovedRequestIsNotAskedAgain() {
        val view = SecureSessions.parse(sessions(row(alice, strict = true, request = request(500, approved = true))))
        val a = view.row(alice)!!
        assertFalse(a.waitingForAnswer)
        assertEquals(0, view.waitingRequests)
        assertTrue(SecureSessions.rowLines(a, time).any { it.startsWith("Approved (received t500)") })
    }

    @Test fun rowLinesNameEveryState() {
        val a = SecureSessions.parse(sessions(row(alice, strict = true, request = request(9, firstFlight = "fallback"),
            pending = JSONObject().put("first_flight", "hello").put("since_ms", 8), silent = true))).row(alice)!!
        assertEquals(listOf(
            "aaaaaaaaaaaa… · secure session",
            RestartWording.STRICT_ON,
            RestartWording.requestWaiting("t9"),
            RestartWording.FALLBACK_NOTE,
            RestartWording.pendingRestart("t8"),
            RestartWording.PEER_SILENT,
        ), SecureSessions.rowLines(a, time))
        val b = SecureSessions.parse(sessions(row(bob))).row(bob)!!
        assertEquals(listOf("bbbbbbbbbbbb… · secure session", RestartWording.STRICT_OFF), SecureSessions.rowLines(b, time))
    }

    @Test fun markerTextFollowsHowAndFirstFlight() {
        val confirmed = SecureSessions.markText(RestartMark(alice, 1, 5, "confirmed", "hello"), "T")
        assertTrue(confirmed.startsWith(RestartWording.markerRestarted("aaaaaaaaaaaa…", "T")))
        assertFalse(confirmed.contains(RestartWording.FALLBACK_NOTE))
        assertTrue(confirmed.contains(RestartWording.UNEXPECTED_RESTART_ADVICE))
        val fallback = SecureSessions.markText(RestartMark(alice, 2, 5, "confirmed", "fallback"), "T")
        assertTrue(fallback.contains(RestartWording.FALLBACK_NOTE))
        val lost = SecureSessions.markText(RestartMark(alice, 3, 5, "lost", null), "T")
        assertEquals(RestartWording.markerLost("aaaaaaaaaaaa…", "T"), lost)
    }

    @Test fun unconfirmedFlagComesOnlyFromTheTextEvent() {
        fun event(name: String, details: JSONObject) = JSONObject().put("node", "n").put("event", name).put("details", details)
        val id = "11111111-2222-3333-4444-555555555555"
        assertEquals(id, SecureSessions.unconfirmedMessageId(event("text_received",
            JSONObject().put("message_id", id).put("source", alice).put("text", "hi").put("unconfirmed", true))))
        assertEquals(id, SecureSessions.unconfirmedMessageId(event("app_text_received",
            JSONObject().put("message_id", id).put("unconfirmed", true))))
        assertNull(SecureSessions.unconfirmedMessageId(event("text_received",
            JSONObject().put("message_id", id).put("source", alice).put("text", "hi"))))
        assertNull(SecureSessions.unconfirmedMessageId(event("text_received",
            JSONObject().put("message_id", id).put("unconfirmed", "true"))))
        assertNull(SecureSessions.unconfirmedMessageId(event("session_restart_pending",
            JSONObject().put("message_id", id).put("unconfirmed", true))))
        assertNull(SecureSessions.unconfirmedMessageId(event("text_received",
            JSONObject().put("message_id", JSONObject.NULL).put("unconfirmed", true))))
        assertTrue(SecureSessions.triggersRefresh(event("restart_requested",
            JSONObject().put("contact", alice).put("first_flight", "hello").put("strict", true))))
        assertTrue(SecureSessions.triggersRefresh(event("peer_silent", JSONObject().put("contact", alice).put("unanswered", 20))))
        assertFalse(SecureSessions.triggersRefresh(event("forwarded", JSONObject())))
    }

    @Test fun newRestartEntriesBecomeOneNoticeEachAndNeverRepeat() {
        val first = SecureSessions.parse(sessions(row(alice, restarts = JSONArray().put(mark(1, 10)).put(mark(2, 20)))))
        // First sighting (or a reinstall): only the newest entry is reported; the dialog lists the rest.
        val s1 = RestartUiState().reconcile(first, 1000, time)
        assertEquals(listOf("restart_confirmed"), s1.notices.map { it.kind })
        assertEquals(20L, s1.notices.single().atMs)
        assertEquals(2L, s1.seenSeq[alice])
        assertEquals(s1, s1.reconcile(first, 2000, time))
        val second = SecureSessions.parse(sessions(row(alice,
            restarts = JSONArray().put(mark(1, 10)).put(mark(2, 20)).put(mark(3, 30, "lost", null)).put(mark(4, 40, "confirmed", "fallback")))))
        val s2 = s1.reconcile(second, 3000, time)
        assertEquals(listOf("restart_confirmed", "restart_lost", "restart_confirmed"), s2.notices.map { it.kind })
        assertTrue(s2.notices.last().text.contains(RestartWording.FALLBACK_NOTE))
        assertEquals(4L, s2.seenSeq[alice])
        // A shorter log after the node trimmed it (max 8) never lowers what was seen.
        val trimmed = SecureSessions.parse(sessions(row(alice, restarts = JSONArray().put(mark(4, 40)))))
        assertEquals(s2, s2.reconcile(trimmed, 4000, time))
        assertTrue(s2.dismissAll().notices.isEmpty())
        assertEquals(4L, s2.dismissAll().seenSeq[alice])
    }

    @Test fun aReCreatedSessionFileWhoseLogStartsAgainAtOneIsStillReported() {
        val before = SecureSessions.parse(sessions(row(alice, restarts = JSONArray((1L..4L).map { mark(it, it * 10) }))))
        val seen = RestartUiState().reconcile(before, 100, time).dismissAll()
        assertEquals(4L, seen.seenSeq[alice])
        assertEquals(40L, seen.seenAt[alice])
        // The contact's file was lost and re-created: its counter is back at 1, below what was reported.
        val lost = SecureSessions.parse(sessions(row(alice, restarts = JSONArray().put(mark(1, 500, "confirmed", "fallback")))))
        val after = seen.reconcile(lost, 600, time)
        assertEquals(listOf(500L), after.notices.map { it.atMs })
        assertEquals(1L, after.seenSeq[alice])
        assertEquals(after, after.reconcile(lost, 700, time))
        // Same seq as the one reported, but a different entry (different time): also new.
        val sameSeq = SecureSessions.parse(sessions(row(alice, restarts = JSONArray().put(mark(4, 900)))))
        assertEquals(listOf(900L), seen.reconcile(sameSeq, 1000, time).notices.map { it.atMs })
        // State saved before seen_at existed: a lower seq still counts as a re-created file.
        val legacy = RestartUiState(seenSeq = mapOf(alice to 4L))
        assertEquals(listOf(500L), legacy.reconcile(lost, 600, time).notices.map { it.atMs })
    }

    @Test fun aRequestThatDisappearsUnansweredIsReportedAsEnded() {
        val waiting = SecureSessions.parse(sessions(row(alice, strict = true, request = request(500))))
        val gone = SecureSessions.parse(sessions(row(alice, strict = true)))
        val seen = RestartUiState().reconcile(waiting, 1000, time)
        assertEquals(mapOf(alice to 500L), seen.openRequests)
        assertTrue(seen.notices.isEmpty())
        val ended = seen.reconcile(gone, 2000, time)
        assertTrue(ended.openRequests.isEmpty())
        assertEquals(Notice(alice, "request_expired", 2000, RestartWording.requestEnded("aaaaaaaaaaaa…", "t500")), ended.notices.single())
        // Answered in this app (approve, reject, or strict turned off): its end is not news.
        assertTrue(seen.answered(alice).reconcile(gone, 2000, time).notices.isEmpty())
        // Approved: no longer open, and no "ended" notice when it is later admitted.
        val approved = SecureSessions.parse(sessions(row(alice, strict = true, request = request(500, approved = true))))
        val afterApproval = seen.reconcile(approved, 1500, time)
        assertTrue(afterApproval.openRequests.isEmpty())
        assertTrue(afterApproval.reconcile(gone, 2000, time).notices.isEmpty())
        // A newer request replaces the older one without a notice.
        val replaced = seen.reconcile(SecureSessions.parse(sessions(row(alice, strict = true, request = request(900)))), 1500, time)
        assertEquals(mapOf(alice to 900L), replaced.openRequests)
        assertTrue(replaced.notices.isEmpty())
        // A contact that is no longer pinned keeps no open request and gets no notice.
        assertTrue(seen.reconcile(SecureSessions.parse(sessions(row(bob))), 2000, time).let { it.openRequests.isEmpty() && it.notices.isEmpty() })
    }

    @Test fun stateSurvivesItsJsonAndBadJsonStartsEmpty() {
        val state = RestartUiState(mapOf(alice to 3L), mapOf(alice to 30L), mapOf(bob to 9L), listOf(Notice(alice, "restart_lost", 7, "text")))
        assertEquals(state, RestartUiState.fromJson(state.toJson().toString()))
        assertEquals(RestartUiState(), RestartUiState.fromJson("not json"))
        assertEquals(RestartUiState(), RestartUiState.fromJson(null))
    }

    @Test fun noticesAreBounded() {
        var state = RestartUiState()
        for (seq in 1L..40L) {
            state = state.reconcile(SecureSessions.parse(sessions(row(alice,
                restarts = JSONArray((1L..seq).map { mark(it, it * 10) })))), seq, time)
        }
        assertEquals(RestartUiState.MAX_NOTICES, state.notices.size)
        assertEquals(400L, state.notices.last().atMs)
    }

    @Test fun savedViewsShowTheNeutralMarkerAndNoWarningForIt() {
        val entries = JSONArray().put(JSONObject().put("message_id", "m1").put("source", alice).put("unconfirmed", true))
            .put(JSONObject().put("message_id", "m2").put("source", alice).put("plain_after_secure", true))
        val parsed = SavedMessages.parseIncoming(entries)
        assertTrue(parsed[0].unconfirmed)
        assertFalse(parsed[1].unconfirmed)
        assertEquals("From aaaaaaaaaaaa…\nMessage m1\n${RestartWording.UNCONFIRMED_MARKER}", parsed[0].headline())
        assertFalse(RestartWording.UNCONFIRMED_MARKER.contains("Warning"))
        assertEquals("${RestartWording.UNCONFIRMED_MARKER}\n\nhello", SavedMessages.formatIncomingBody("hello", false, true))
        assertEquals("${SavedMessages.PLAIN_AFTER_SECURE_WARNING}\n${RestartWording.UNCONFIRMED_MARKER}\n\nhello",
            SavedMessages.formatIncomingBody("hello", true, true))
        assertEquals("hello", SavedMessages.formatIncomingBody("hello", false))
    }

    /** E-1: the node keeps the flag with the saved message, so the list needs no memory of its own. */
    @Test fun theUnconfirmedLineComesFromTheNodesRowAndNeedsNoAppSideRecord() {
        val bob = "b".repeat(64)
        // A row exactly as the node lists it after a restart: nothing was ever seen as an event.
        val entries = JSONArray()
            .put(JSONObject().put("message_id", "m1").put("source", alice).put("received_at_ms", 5).put("unconfirmed", true))
            .put(JSONObject().put("message_id", "m2").put("source", alice).put("received_at_ms", 6))
            // Only a boolean true counts: a string, a number, false or null do not (it fails open, as the node does).
            .put(JSONObject().put("message_id", "m3").put("source", alice).put("unconfirmed", "true"))
            .put(JSONObject().put("message_id", "m4").put("source", alice).put("unconfirmed", 1))
            .put(JSONObject().put("message_id", "m5").put("source", alice).put("unconfirmed", false))
            .put(JSONObject().put("message_id", "m6").put("source", alice).put("unconfirmed", JSONObject.NULL))
        val parsed = SavedMessages.parseIncoming(entries)
        assertEquals(listOf(true, false, false, false, false, false), parsed.map { it.unconfirmed })
        // More than 256 flagged messages cannot be lost: there is no bounded app-side list any more.
        val many = JSONArray()
        for (i in 0 until 300) many.put(JSONObject().put("message_id", "id$i").put("source", alice).put("unconfirmed", true))
        assertTrue(SavedMessages.parseIncoming(many).all { it.unconfirmed })
        assertEquals(300, SavedMessages.parseIncoming(many).size)
        // Two senders that used one id are two rows, each with its own flag (S-21): no marker shows on both.
        val shared = JSONArray()
            .put(JSONObject().put("message_id", "same").put("source", alice).put("unconfirmed", true))
            .put(JSONObject().put("message_id", "same").put("source", bob))
        val both = SavedMessages.parseIncoming(shared)
        assertEquals(listOf(true, false), both.map { it.unconfirmed })
        assertEquals(setOf("same"), SavedMessages.sharedIds(both))
        // An opened message ("inbox_read" result) carries the same flag next to its text.
        val read = JSONObject().put("message_id", "m1").put("source", alice).put("text", "hello").put("unconfirmed", true)
        assertEquals("${RestartWording.UNCONFIRMED_MARKER}\n\nhello",
            SavedMessages.formatIncomingBody(read.getString("text"), read.opt("plain_after_secure") == true, read.opt("unconfirmed") == true))
    }
}
