package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale
import java.util.TimeZone

/**
 * Platform-independent model of the node's `sessions` answer (forward secrecy, slice 4b): one row per pinned
 * contact with its strict-restart flag, a waiting restart request, an unconfirmed (pending) restart, the
 * `peer_silent` flag and the durable restart log. Field names follow `Sessions::sessions` in
 * `crates/pathweft-node/src/sessions.rs`. With forward secrecy off the node answers
 * `{"forward_secrecy":false,"sessions":[]}` and every screen here has nothing to show.
 */
data class RestartRequest(val firstFlight: String?, val receivedMs: Long, val approved: Boolean)

data class PendingRestart(val firstFlight: String?, val sinceMs: Long)

/** One `restart_log` entry: `how` is `confirmed` (a new session replaced the old one on proof) or `lost`. */
data class RestartMark(val contact: String, val seq: Long, val atMs: Long, val how: String, val firstFlight: String?)

data class SessionRow(
    val id: String,
    val conversation: String,
    val session: String,
    val strict: Boolean,
    val request: RestartRequest?,
    val pending: PendingRestart?,
    val peerSilent: Boolean,
    val restarts: List<RestartMark>,
) {
    /** A request the owner still has to answer. An approved one waits for the sender's next copy instead. */
    val waitingForAnswer: Boolean get() = request != null && !request.approved
}

data class SessionsView(val enabled: Boolean, val rows: List<SessionRow>, val malformed: Int = 0) {
    val waitingRequests: Int get() = rows.count { it.waitingForAnswer }
    val silentContacts: Int get() = rows.count { it.peerSilent }
    fun row(contact: String): SessionRow? = rows.firstOrNull { it.id == contact }

    companion object {
        val DISABLED = SessionsView(false, emptyList())
    }
}

object SecureSessions {
    /** Events after which the `sessions` rows may have changed; they only trigger a fresh `sessions` read. */
    val REFRESH_EVENTS = setOf(
        "session_restart_pending", "session_restarted", "session_restart_expired", "session_restart_abandoned",
        "restart_deferred", "restart_requested", "restart_approved", "restart_rejected", "restart_request_expired",
        "peer_silent", "session_lost", "session_started",
    )

    /**
     * The id of the message when [event] carries `unconfirmed: true` (a text delivered from an unconfirmed
     * restart), else null. Only used to read the `sessions` rows again: the unconfirmed line in the saved
     * views comes from the node's own inbox row (E-1), and the live Received messages list from the event.
     */
    fun unconfirmedMessageId(event: JSONObject): String? {
        val name = event.opt("event")
        if (name != EventHistory.TEXT_RECEIVED && name != "app_text_received") return null
        val details = event.optJSONObject("details") ?: return null
        if (details.opt("unconfirmed") != true || details.isNull("message_id")) return null
        return (details.opt("message_id") as? String)?.takeIf { it.isNotEmpty() }
    }

    /** True when the event should make the app read the `sessions` rows again. */
    fun triggersRefresh(event: JSONObject): Boolean =
        event.opt("event") in REFRESH_EVENTS || unconfirmedMessageId(event) != null

    /** Parses a `sessions` result. Never throws; a row without an `id` is counted as malformed and skipped. */
    fun parse(result: JSONObject?): SessionsView {
        if (result == null || result.opt("forward_secrecy") != true) return SessionsView.DISABLED
        val rows = ArrayList<SessionRow>()
        var malformed = 0
        val list = result.optJSONArray("sessions")
        for (index in 0 until (list?.length() ?: 0)) {
            val json = list?.optJSONObject(index)
            val id = json?.let { text(it, "id") }
            if (json == null || id == null) { malformed++; continue }
            rows.add(SessionRow(
                id = id,
                conversation = text(json, "conversation") ?: "plain",
                session = text(json, "session") ?: "none",
                strict = json.opt("strict_restart") == true,
                request = json.optJSONObject("restart_request")?.let {
                    RestartRequest(text(it, "first_flight"), it.optLong("received_ms"), it.opt("approved") == true)
                },
                pending = json.optJSONObject("restart_pending")?.let {
                    PendingRestart(text(it, "first_flight"), it.optLong("since_ms"))
                },
                peerSilent = json.opt("peer_silent") == true,
                restarts = marks(id, json.optJSONArray("restarts")),
            ))
        }
        return SessionsView(true, rows, malformed)
    }

    private fun marks(contact: String, list: JSONArray?): List<RestartMark> {
        val out = ArrayList<RestartMark>()
        for (index in 0 until (list?.length() ?: 0)) {
            val json = list?.optJSONObject(index) ?: continue
            if (!json.has("seq")) continue
            out.add(RestartMark(contact, json.optLong("seq"), json.optLong("at_ms"),
                text(json, "how") ?: "confirmed", text(json, "first_flight")))
        }
        return out.sortedBy { it.seq }
    }

    private fun text(json: JSONObject, key: String): String? =
        if (json.isNull(key)) null else (json.opt(key) as? String)?.takeIf { it.isNotEmpty() }

    /** Short label for the main-screen button; null when there is nothing to report. */
    fun summary(view: SessionsView, notices: Int): String? {
        if (!view.enabled && notices == 0) return null
        val parts = listOfNotNull(
            view.waitingRequests.takeIf { it > 0 }?.let { if (it == 1) "1 restart request" else "$it restart requests" },
            view.silentContacts.takeIf { it > 0 }?.let { if (it == 1) "1 contact not answering" else "$it contacts not answering" },
            notices.takeIf { it > 0 }?.let { if (it == 1) "1 notice" else "$it notices" },
        )
        return parts.joinToString(" · ").ifEmpty { null }
    }

    fun time(ms: Long): String = if (ms <= 0) "unknown time" else
        SimpleDateFormat("yyyy-MM-dd HH:mm", Locale.US).apply { timeZone = TimeZone.getDefault() }.format(Date(ms))

    /** The history marker of section 13.6 for one `restart_log` entry. */
    fun markText(mark: RestartMark, timeText: String = time(mark.atMs)): String = buildString {
        append(if (mark.how == "lost") RestartWording.markerLost(SavedMessages.shortId(mark.contact), timeText)
            else RestartWording.markerRestarted(SavedMessages.shortId(mark.contact), timeText))
        if (mark.how != "lost" && mark.firstFlight == "fallback") append("\n").append(RestartWording.FALLBACK_NOTE)
        if (mark.how != "lost") append("\n").append(RestartWording.UNEXPECTED_RESTART_ADVICE)
    }

    /** All lines the contact's row shows, top to bottom. */
    fun rowLines(row: SessionRow, time: (Long) -> String = ::time): List<String> = buildList {
        add("${SavedMessages.shortId(row.id)} · ${describeSession(row)}")
        add(if (row.strict) RestartWording.STRICT_ON else RestartWording.STRICT_OFF)
        row.request?.let {
            add(if (it.approved) RestartWording.requestApprovedWaiting(time(it.receivedMs))
                else RestartWording.requestWaiting(time(it.receivedMs)))
            if (it.firstFlight == "fallback") add(RestartWording.FALLBACK_NOTE)
        }
        row.pending?.let { add(RestartWording.pendingRestart(time(it.sinceMs))) }
        if (row.peerSilent) add(RestartWording.PEER_SILENT)
    }

    private fun describeSession(row: SessionRow): String = when {
        row.session == "established" -> "secure session"
        row.session == "started" -> "secure session starting"
        row.conversation == "secure" -> "secure, no current session"
        else -> "plain messages"
    }
}

/**
 * Durable app-side rules: which restart-log entries were already reported, which waiting requests the owner
 * has seen, and the notices still on screen. The node's `sessions` rows are the source of truth; this only
 * remembers what was shown, so a missed event never hides a restart or an expired request.
 */
data class Notice(val contact: String, val kind: String, val atMs: Long, val text: String)

data class RestartUiState(
    /** Highest `restart_log` seq already reported, per contact. */
    val seenSeq: Map<String, Long> = emptyMap(),
    /** `at_ms` of that entry: the log counter lives in the contact's session file and restarts at 1 when the
     *  file is re-created, so a seq alone cannot tell a new entry from one already reported. */
    val seenAt: Map<String, Long> = emptyMap(),
    /** `received_ms` of requests the owner was shown and has not answered from this app. */
    val openRequests: Map<String, Long> = emptyMap(),
    val notices: List<Notice> = emptyList(),
) {
    fun toJson(): JSONObject = JSONObject()
        .put("seen_seq", JSONObject(seenSeq.mapValues { it.value }))
        .put("seen_at", JSONObject(seenAt.mapValues { it.value }))
        .put("open_requests", JSONObject(openRequests.mapValues { it.value }))
        .put("notices", JSONArray(notices.map {
            JSONObject().put("contact", it.contact).put("kind", it.kind).put("at_ms", it.atMs).put("text", it.text)
        }))

    /**
     * Folds a fresh [view] into this state. New restart-log entries become notices; a request that left the row
     * without an answer from this app is reported as expired. With forward secrecy off nothing changes.
     */
    fun reconcile(view: SessionsView, now: Long, time: (Long) -> String = SecureSessions::time): RestartUiState {
        if (!view.enabled) return this
        val seen = seenSeq.toMutableMap()
        val seenTimes = seenAt.toMutableMap()
        val open = openRequests.toMutableMap()
        val added = ArrayList<Notice>()
        for (row in view.rows) {
            val last = seen[row.id]
            val lastAt = seenTimes[row.id]
            val newest = row.restarts.maxByOrNull { it.seq }
            // The node keeps the newest 8 entries, so the entry reported last is still listed unless the contact's
            // session file was re-created and its counter started again at 1: then every listed entry is new.
            val recreated = last != null && newest != null && newest.seq <= last &&
                (if (lastAt == null) newest.seq < last else row.restarts.none { it.seq == last && it.atMs == lastAt })
            val report = when {
                // The first sighting of a contact's log reports nothing older than the newest entry: the dialog
                // lists the whole log, and a reinstall must not flood the screen with old notices.
                last == null -> listOfNotNull(newest)
                recreated -> row.restarts
                else -> row.restarts.filter { it.seq > last }
            }
            report.forEach { added.add(Notice(row.id, "restart_${it.how}", it.atMs, SecureSessions.markText(it, time(it.atMs)))) }
            if (newest != null && (last == null || recreated || newest.seq > last)) {
                seen[row.id] = newest.seq
                seenTimes[row.id] = newest.atMs
            }
            val request = row.request
            if (request != null && !request.approved) open[row.id] = request.receivedMs
            else open.remove(row.id)?.let { receivedMs ->
                // Gone (or approved elsewhere) without an answer from this app: the node lets an unanswered request
                // lapse after 7 days. An approved one is reported by its own restart entries later.
                if (request == null) added.add(Notice(row.id, "request_expired", now,
                    RestartWording.requestEnded(SavedMessages.shortId(row.id), time(receivedMs))))
            }
        }
        // Contacts no longer pinned keep no open request.
        open.keys.retainAll(view.rows.map { it.id }.toSet())
        return copy(seenSeq = seen, seenAt = seenTimes, openRequests = open, notices = (notices + added).takeLast(MAX_NOTICES))
    }

    /** The owner answered (or turned strict mode off) in this app: the request's end is not news. */
    fun answered(contact: String): RestartUiState = copy(openRequests = openRequests - contact)

    fun dismissAll(): RestartUiState = copy(notices = emptyList())

    companion object {
        const val MAX_NOTICES = 16

        fun fromJson(text: String?): RestartUiState = try {
            val json = JSONObject(text ?: "{}")
            fun longs(key: String): Map<String, Long> = json.optJSONObject(key)?.let { o ->
                o.keys().asSequence().associateWith { o.optLong(it) } } ?: emptyMap()
            val list = json.optJSONArray("notices")
            val notices = (0 until (list?.length() ?: 0)).mapNotNull { i ->
                list?.optJSONObject(i)?.let { Notice(it.optString("contact"), it.optString("kind"), it.optLong("at_ms"), it.optString("text")) }
            }
            RestartUiState(longs("seen_seq"), longs("seen_at"), longs("open_requests"), notices)
        } catch (_: Exception) { RestartUiState() }
    }
}

/**
 * Every user-facing sentence about restarts, in one place. Owner decisions from 21 November 2026 are
 * recorded in `docs/android.md`, "Forward-secrecy restarts on Android".
 */
object RestartWording {
    /**
     * Neutral by design (D13): nothing is proven when the message arrives, so no warning here.
     * Owner decision (21 Nov 2026): the marker stays on the message permanently, recording how it arrived.
     */
    const val UNCONFIRMED_MARKER = "Unconfirmed: arrived on a new secure session that was not yet confirmed"

    const val FALLBACK_NOTE = "The first messages of this new session are protected only as well as " +
        "plain encrypted messages."

    const val UNEXPECTED_RESTART_ADVICE = "If you did not expect this, check with the contact in person or by a voice call."

    fun markerRestarted(contact: String, time: String) =
        "The secure session with $contact was restarted ($time). A new session replaced the old one after the contact proved it holds it."

    fun markerLost(contact: String, time: String) =
        "The secure session with $contact was lost ($time). A new one starts with the next message."

    fun pendingRestart(since: String) =
        "The contact started a new secure session (not confirmed yet, since $since)."

    const val PEER_SILENT = "Your last 20 secure messages to this contact have had no answer. " +
        "Their device may be offline, or forward secrecy may be off on it. Nothing switches to plain messages by itself."

    const val STRICT_ON = "Strict: a new session from this contact waits for your approval."
    const val STRICT_OFF = "Not strict: a new session from this contact is accepted and confirmed automatically."

    // Owner decision (21 Nov 2026): explain both restart causes, show the verification code, note that it stays
    // the same after a restart (so a match confirms the key, not the restart), and advise asking the contact first.
    const val APPROVE_TITLE = "Approve new secure session?"
    fun approveMessage(contact: String) =
        "$contact wants to start a new secure session. This happens when they reinstall Pathweft or lose its data, " +
            "and can also happen by itself after a very large number of messages between you were lost.\n\n" +
            "Compare the verification code below with them in person or by a voice call. It stays the same after a " +
            "restart: a match shows the key is still theirs, not that they restarted. If neither of those things " +
            "happened, ask them before you approve."

    // Owner decision (21 Nov 2026): the prompt never opens by itself; this line on the main screen points to it.
    fun waitingNotice(count: Int) = if (count == 1) "A contact asks to start a new secure session. Open Secure sessions to answer."
        else "$count contacts ask to start a new secure session. Open Secure sessions to answer."

    fun requestWaiting(received: String) = "Restart request waiting for your answer (received $received)."

    fun requestApprovedWaiting(received: String) =
        "Approved (received $received). Their messages arrive when their device sends again."

    const val APPROVED_RESULT = "Approved. Nothing is delivered yet: the contact's device must send again " +
        "(it retries by itself; a relay copy arrives at the next pickup). If their message expired first, ask them to resend."

    const val REJECT_TITLE = "Reject new secure session?"
    const val REJECT_MESSAGE = "The contact is not told. Messages sent on this new session are not delivered, and " +
        "nothing you send goes to it. If the contact restarts again you will be asked again."
    const val REJECTED_RESULT = "Rejected. The contact was not told."

    // Owner decision (21 Nov 2026): an expired request leaves a notice until the owner clears it.
    fun requestEnded(contact: String, received: String) =
        "A restart request from $contact (received $received) ended without an answer. " +
            "Messages sent on that session were not delivered. Ask the contact to send again."

    // Owner decision (21 Nov 2026): ask for confirmation before turning strict mode off while a request waits.
    const val STRICT_OFF_WITH_REQUEST = "A restart request from this contact is waiting. Turning strict mode off " +
        "lets that new session in without your approval (it is still confirmed automatically). Continue?"

    const val DISABLED = "Forward secrecy is off on this device, so there are no secure sessions to show."
    const val STOPPED = "The network is stopped. Start it to see secure sessions."
}
