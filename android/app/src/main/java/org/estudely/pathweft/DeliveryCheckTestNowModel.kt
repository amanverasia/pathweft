package org.estudely.pathweft

import android.content.res.Resources
import org.json.JSONArray
import org.json.JSONObject
import java.text.SimpleDateFormat
import java.util.Calendar
import java.util.Date
import java.util.Locale
import java.util.TimeZone

/*
 * delivery check (D-101): pure model, JSON parsers, formatters and text keys for the
 * "Test messages" section of Help test delivery. Kept separate from DeliveryCheckMsg so
 * the existing resource table tests stay unchanged.
 */

internal enum class TestNowMsg(val resource: String) {
    TEST_HEADING("delivery_check_test_heading"),
    TEST_INTRO("delivery_check_test_intro"),
    RESULTS_HEADING("delivery_check_results_heading"),
    TEST_NOW("delivery_check_test_now"),
    TESTING("delivery_check_testing"),
    NOT_SENT_BADGE("delivery_check_not_sent_badge"),
    WAITING_BADGE("delivery_check_waiting_badge"),
    ELAPSED_S("delivery_check_elapsed_s"),
    ELAPSED_MIN("delivery_check_elapsed_min"),
    ELAPSED_H("delivery_check_elapsed_h"),
    STATE_TAKING_PART_TITLE("delivery_check_state_taking_part_title"),
    LAST_TEST_ARRIVED("delivery_check_last_test_arrived"),
    LAST_TEST_DID_NOT_ARRIVE("delivery_check_last_test_did_not_arrive"),
    LAST_TEST_NONE("delivery_check_last_test_none"),
    STATE_WAITING_ANSWER_TITLE("delivery_check_state_waiting_answer_title"),
    STATE_WAITING_ANSWER_TEXT("delivery_check_state_waiting_answer_text"),
    STATE_WAITING_DELIVERY_TITLE("delivery_check_state_waiting_delivery_title"),
    STATE_WAITING_DELIVERY_TEXT("delivery_check_state_waiting_delivery_text"),
    STATE_WAITING_RETRY_TITLE("delivery_check_state_waiting_retry_title"),
    STATE_WAITING_RETRY_TEXT("delivery_check_state_waiting_retry_text"),
    STATE_NO_WAY_TITLE("delivery_check_state_no_way_title"),
    STATE_NO_WAY_TEXT("delivery_check_state_no_way_text"),
    STATE_NO_WAY_INTERNET_TEXT("delivery_check_state_no_way_internet_text"),
    STATE_OFF_TITLE("delivery_check_state_off_title"),
    STATE_OFF_TEXT("delivery_check_state_off_text"),
    STATE_UNKNOWN_TITLE("delivery_check_state_unknown_title"),
    STEP_SENT("delivery_check_step_sent"),
    STEP_NOT_SENT_YET("delivery_check_step_not_sent_yet"),
    STEP_NO_WAY_YET("delivery_check_step_no_way_yet"),
    STEP_NO_WAY("delivery_check_step_no_way"),
    STEP_NO_PLACE("delivery_check_step_no_place"),
    STEP_ARRIVED("delivery_check_step_arrived"),
    STEP_DID_NOT_ARRIVE("delivery_check_step_did_not_arrive"),
    WAY_BLUETOOTH("delivery_check_way_bluetooth"),
    WAY_WIFI("delivery_check_way_wifi"),
    WAY_INTERNET("delivery_check_way_internet"),
    WAY_OTHER("delivery_check_way_other"),
    NOTE_NOT_SENT_YET("delivery_check_note_not_sent_yet"),
    NOTE_NO_PLACE_YET("delivery_check_note_no_place_yet"),
    NOTE_AT_RELAY("delivery_check_note_at_relay"),
    NOTE_NOT_ARRIVED("delivery_check_note_not_arrived"),
    NOTE_NOT_ARRIVED_REASON("delivery_check_note_not_arrived_reason"),
    NOTE_NOT_ARRIVED_CANCELLED("delivery_check_note_not_arrived_cancelled"),
    TEST_EMPTY("delivery_check_test_empty"),
    TEST_STILL_WAITING("delivery_check_test_still_waiting"),
    TEST_COOLDOWN("delivery_check_test_cooldown"),
    TEST_FAILED("delivery_check_test_failed"),
    DUR_S_DECIMAL("delivery_check_dur_s_decimal"),
}

internal enum class TestNowPlural(val resource: String) {
    SUMMARY_ARRIVED("delivery_check_summary_arrived"),
    SUMMARY_ON_THE_WAY("delivery_check_summary_on_the_way"),
    SUMMARY_WAITING("delivery_check_summary_waiting"),
    SUMMARY_NOT_ARRIVED("delivery_check_summary_not_arrived"),
}

internal interface TestNowTexts : DeliveryCheckTexts {
    fun text(id: TestNowMsg, vararg args: Any): String
    fun plural(id: TestNowPlural, count: Int, vararg args: Any): String
}

internal val TEST_NOW_STRINGS: Map<TestNowMsg, Int> = mapOf(
    TestNowMsg.TEST_HEADING to R.string.delivery_check_test_heading,
    TestNowMsg.TEST_INTRO to R.string.delivery_check_test_intro,
    TestNowMsg.RESULTS_HEADING to R.string.delivery_check_results_heading,
    TestNowMsg.TEST_NOW to R.string.delivery_check_test_now,
    TestNowMsg.TESTING to R.string.delivery_check_testing,
    TestNowMsg.NOT_SENT_BADGE to R.string.delivery_check_not_sent_badge,
    TestNowMsg.WAITING_BADGE to R.string.delivery_check_waiting_badge,
    TestNowMsg.ELAPSED_S to R.string.delivery_check_elapsed_s,
    TestNowMsg.ELAPSED_MIN to R.string.delivery_check_elapsed_min,
    TestNowMsg.ELAPSED_H to R.string.delivery_check_elapsed_h,
    TestNowMsg.STATE_TAKING_PART_TITLE to R.string.delivery_check_state_taking_part_title,
    TestNowMsg.LAST_TEST_ARRIVED to R.string.delivery_check_last_test_arrived,
    TestNowMsg.LAST_TEST_DID_NOT_ARRIVE to R.string.delivery_check_last_test_did_not_arrive,
    TestNowMsg.LAST_TEST_NONE to R.string.delivery_check_last_test_none,
    TestNowMsg.STATE_WAITING_ANSWER_TITLE to R.string.delivery_check_state_waiting_answer_title,
    TestNowMsg.STATE_WAITING_ANSWER_TEXT to R.string.delivery_check_state_waiting_answer_text,
    TestNowMsg.STATE_WAITING_DELIVERY_TITLE to R.string.delivery_check_state_waiting_delivery_title,
    TestNowMsg.STATE_WAITING_DELIVERY_TEXT to R.string.delivery_check_state_waiting_delivery_text,
    TestNowMsg.STATE_WAITING_RETRY_TITLE to R.string.delivery_check_state_waiting_retry_title,
    TestNowMsg.STATE_WAITING_RETRY_TEXT to R.string.delivery_check_state_waiting_retry_text,
    TestNowMsg.STATE_NO_WAY_TITLE to R.string.delivery_check_state_no_way_title,
    TestNowMsg.STATE_NO_WAY_TEXT to R.string.delivery_check_state_no_way_text,
    TestNowMsg.STATE_NO_WAY_INTERNET_TEXT to R.string.delivery_check_state_no_way_internet_text,
    TestNowMsg.STATE_OFF_TITLE to R.string.delivery_check_state_off_title,
    TestNowMsg.STATE_OFF_TEXT to R.string.delivery_check_state_off_text,
    TestNowMsg.STATE_UNKNOWN_TITLE to R.string.delivery_check_state_unknown_title,
    TestNowMsg.STEP_SENT to R.string.delivery_check_step_sent,
    TestNowMsg.STEP_NOT_SENT_YET to R.string.delivery_check_step_not_sent_yet,
    TestNowMsg.STEP_NO_WAY_YET to R.string.delivery_check_step_no_way_yet,
    TestNowMsg.STEP_NO_WAY to R.string.delivery_check_step_no_way,
    TestNowMsg.STEP_NO_PLACE to R.string.delivery_check_step_no_place,
    TestNowMsg.STEP_ARRIVED to R.string.delivery_check_step_arrived,
    TestNowMsg.STEP_DID_NOT_ARRIVE to R.string.delivery_check_step_did_not_arrive,
    TestNowMsg.WAY_BLUETOOTH to R.string.delivery_check_way_bluetooth,
    TestNowMsg.WAY_WIFI to R.string.delivery_check_way_wifi,
    TestNowMsg.WAY_INTERNET to R.string.delivery_check_way_internet,
    TestNowMsg.WAY_OTHER to R.string.delivery_check_way_other,
    TestNowMsg.NOTE_NOT_SENT_YET to R.string.delivery_check_note_not_sent_yet,
    TestNowMsg.NOTE_NO_PLACE_YET to R.string.delivery_check_note_no_place_yet,
    TestNowMsg.NOTE_AT_RELAY to R.string.delivery_check_note_at_relay,
    TestNowMsg.NOTE_NOT_ARRIVED to R.string.delivery_check_note_not_arrived,
    TestNowMsg.NOTE_NOT_ARRIVED_REASON to R.string.delivery_check_note_not_arrived_reason,
    TestNowMsg.NOTE_NOT_ARRIVED_CANCELLED to R.string.delivery_check_note_not_arrived_cancelled,
    TestNowMsg.TEST_EMPTY to R.string.delivery_check_test_empty,
    TestNowMsg.TEST_STILL_WAITING to R.string.delivery_check_test_still_waiting,
    TestNowMsg.TEST_COOLDOWN to R.string.delivery_check_test_cooldown,
    TestNowMsg.TEST_FAILED to R.string.delivery_check_test_failed,
    TestNowMsg.DUR_S_DECIMAL to R.string.delivery_check_dur_s_decimal,
)

internal val TEST_NOW_PLURALS: Map<TestNowPlural, Int> = mapOf(
    TestNowPlural.SUMMARY_ARRIVED to R.plurals.delivery_check_summary_arrived,
    TestNowPlural.SUMMARY_ON_THE_WAY to R.plurals.delivery_check_summary_on_the_way,
    TestNowPlural.SUMMARY_WAITING to R.plurals.delivery_check_summary_waiting,
    TestNowPlural.SUMMARY_NOT_ARRIVED to R.plurals.delivery_check_summary_not_arrived,
)

internal class ResourceTestNowTexts(private val resources: Resources) : TestNowTexts {
    private val base = ResourceDeliveryCheckTexts(resources)

    override fun text(id: DeliveryCheckMsg, vararg args: Any): String = base.text(id, *args)

    override fun plural(id: DeliveryCheckPlural, count: Int, vararg args: Any): String =
        base.plural(id, count, *args)

    override fun text(id: TestNowMsg, vararg args: Any): String =
        resources.getString(TEST_NOW_STRINGS.getValue(id), *args)

    override fun plural(id: TestNowPlural, count: Int, vararg args: Any): String =
        resources.getQuantityString(TEST_NOW_PLURALS.getValue(id), count, *args)
}

internal enum class TestNowPersonState {
    TAKING_PART,
    WAITING_ANSWER,
    WAITING_DELIVERY,
    WAITING_RETRY,
    NO_WAY,
    OFF,
    UNKNOWN;

    companion object {
        fun parse(raw: String?): TestNowPersonState = when (raw) {
            "taking_part" -> TAKING_PART
            "waiting_answer" -> WAITING_ANSWER
            "waiting_delivery" -> WAITING_DELIVERY
            "waiting_retry" -> WAITING_RETRY
            "no_way" -> NO_WAY
            "off" -> OFF
            else -> UNKNOWN
        }
    }
}

internal enum class TestNowStage {
    NOT_SENT,
    AT_RELAY,
    LEFT,
    ARRIVED,
    NOT_ARRIVED,
    UNKNOWN;

    val isInProgress: Boolean
        get() = this == NOT_SENT || this == AT_RELAY || this == LEFT

    companion object {
        fun parse(raw: String?): TestNowStage = when (raw) {
            "not_sent" -> NOT_SENT
            "at_relay" -> AT_RELAY
            "left" -> LEFT
            "arrived" -> ARRIVED
            "not_arrived" -> NOT_ARRIVED
            else -> UNKNOWN
        }
    }
}

internal enum class TestNowWay {
    BLUETOOTH,
    WIFI,
    INTERNET,
    OTHER;

    companion object {
        fun parse(raw: String?): TestNowWay? = when (raw) {
            null, "" -> null
            "bluetooth" -> BLUETOOTH
            "lan", "direct_wifi" -> WIFI
            "internet" -> INTERNET
            else -> OTHER
        }
    }
}

internal data class TestNowLastResult(
    val atMs: Long? = null,
    val over: TestNowWay? = null,
    val tookMs: Long? = null,
    val result: String? = null,
)

internal data class TestNowProgress(
    val startedMs: Long? = null,
    val stage: TestNowStage = TestNowStage.UNKNOWN,
    val leftMs: Long? = null,
    val over: TestNowWay? = null,
    val tookMs: Long? = null,
    val error: String? = null,
)

internal data class TestNowPerson(
    val id: String,
    val state: TestNowPersonState,
    val internetSetUp: Boolean = false,
    val last: TestNowLastResult? = null,
    val test: TestNowProgress? = null,
) {
    /** The test to show. One that has ended says nothing about a person who no longer takes part. */
    val shownTest: TestNowProgress?
        get() = test?.takeIf {
            val ended = it.stage == TestNowStage.ARRIVED || it.stage == TestNowStage.NOT_ARRIVED
            !ended || state == TestNowPersonState.TAKING_PART || state == TestNowPersonState.UNKNOWN
        }
}

internal data class DeliveryCheckPeopleStatus(
    val hasPeople: Boolean = false,
    val people: List<TestNowPerson> = emptyList(),
) {
    companion object {
        val ABSENT = DeliveryCheckPeopleStatus()

        fun parse(result: JSONObject?): DeliveryCheckPeopleStatus {
            if (result == null || !result.has("people") || result.isNull("people")) return ABSENT
            val array = result.optJSONArray("people") ?: return ABSENT
            val people = mutableListOf<TestNowPerson>()
            for (i in 0 until array.length()) {
                val row = array.optJSONObject(i) ?: continue
                val id = row.stringOrNull("id") ?: continue
                people += TestNowPerson(
                    id = id,
                    state = TestNowPersonState.parse(row.stringOrNull("state")),
                    internetSetUp = row.boolOrFalse("internet_set_up"),
                    last = row.optJSONObject("last")?.let(::parseLast),
                    test = row.optJSONObject("test")?.let(::parseTest),
                )
            }
            return DeliveryCheckPeopleStatus(hasPeople = true, people = people)
        }

        private fun parseLast(obj: JSONObject): TestNowLastResult = TestNowLastResult(
            atMs = obj.longOrNull("at_ms"),
            over = TestNowWay.parse(obj.stringOrNull("over")),
            tookMs = obj.longOrNull("took_ms", allowZero = true),
            result = obj.stringOrNull("result"),
        )

        private fun parseTest(obj: JSONObject): TestNowProgress = TestNowProgress(
            startedMs = obj.longOrNull("started_ms"),
            stage = TestNowStage.parse(obj.stringOrNull("stage")),
            leftMs = obj.longOrNull("left_ms"),
            over = TestNowWay.parse(obj.stringOrNull("over")),
            tookMs = obj.longOrNull("took_ms", allowZero = true),
            error = obj.stringOrNull("error"),
        )
    }
}

internal enum class TestNowErrorKind {
    COOLDOWN,
    NOT_ON,
    CHECK_OFF,
    UNKNOWN,
}

internal data class DeliveryCheckTestNowReply(
    val ok: Boolean,
    val sent: List<String> = emptyList(),
    val later: List<String> = emptyList(),
    val stillWaiting: List<String> = emptyList(),
    val nextPressMs: Long? = null,
    val errorKind: TestNowErrorKind? = null,
) {
    companion object {
        fun parse(response: JSONObject?): DeliveryCheckTestNowReply {
            if (response == null) return DeliveryCheckTestNowReply(ok = false, errorKind = TestNowErrorKind.UNKNOWN)
            if (!response.boolOrFalse("ok")) {
                return DeliveryCheckTestNowReply(
                    ok = false,
                    errorKind = classifyError(response.stringOrNull("error")),
                )
            }
            val result = response.optJSONObject("result")
                ?: return DeliveryCheckTestNowReply(ok = false, errorKind = TestNowErrorKind.UNKNOWN)
            return DeliveryCheckTestNowReply(
                ok = true,
                sent = stringIdList(result.optJSONArray("sent")),
                later = stringIdList(result.optJSONArray("later")),
                stillWaiting = stringIdList(result.optJSONArray("still_waiting")),
                nextPressMs = result.longOrNull("next_press_ms"),
            )
        }

        /** The words of the core for a refused press; anything else is a plain failure. */
        private fun classifyError(raw: String?): TestNowErrorKind = when (raw) {
            "node is stopped" -> TestNowErrorKind.NOT_ON
            "cooldown" -> TestNowErrorKind.COOLDOWN
            "delivery check is unavailable" -> TestNowErrorKind.CHECK_OFF
            else -> TestNowErrorKind.UNKNOWN
        }

        private fun stringIdList(array: JSONArray?): List<String> =
            if (array == null) emptyList() else (0 until array.length()).mapNotNull { array.opt(it) as? String }
    }
}

internal enum class TestNowStepState {
    DONE,
    PENDING,
    FAILED,
}

internal data class TestNowStepUi(
    val label: String,
    val state: TestNowStepState,
    val isInternet: Boolean = false,
)

internal sealed class DeliveryCheckRowUi {
    abstract val id: String
    abstract val name: String
    abstract val description: String

    /** Whether [other] is this row with only another badge: the running time, which is not read out. */
    fun differsOnlyInBadge(other: DeliveryCheckRowUi): Boolean =
        this is Progress && other is Progress && badge != null && other.badge != null && copy(badge = other.badge) == other

    data class Progress(
        override val id: String,
        override val name: String,
        val stage: TestNowStage,
        val badge: String?,
        val steps: List<TestNowStepUi>,
        val note: String?,
        val isInternet: Boolean,
        override val description: String,
    ) : DeliveryCheckRowUi()

    data class State(
        override val id: String,
        override val name: String,
        val state: TestNowPersonState,
        val title: String,
        val subtitle: String?,
        val badge: String?,
        override val description: String,
    ) : DeliveryCheckRowUi()
}

internal data class DeliveryCheckTestNowScreen(
    val hasPeople: Boolean,
    val participatingCount: Int,
    val buttonText: String,
    val buttonEnabled: Boolean,
    val isTesting: Boolean,
    val pollIntervalMs: Long,
    val summary: String?,
    val emptyNotice: String?,
    val rows: List<DeliveryCheckRowUi>,
)

/** What one poll of the page found. */
internal enum class TestNowPoll {
    NODE_STOPPED,
    NO_ANSWER,
    CHECK_OFF,
    ;

    /** A stopped node or a busy one can be back at the next poll; a check that is off is turned on elsewhere. */
    val keepsPolling: Boolean get() = this != CHECK_OFF

    /** The run start and the cooldown stay valid while only the node is away. */
    val keepsRun: Boolean get() = this != CHECK_OFF

    /** No answer keeps the page. Without a page yet, the first one leaves it empty until the retry. */
    fun showsUnavailable(hasPage: Boolean, failedBefore: Boolean): Boolean =
        this != NO_ANSWER || (!hasPage && failedBefore)
}

/** The contact names of one visit: looked up once, and again for an unknown id or after a failure. */
internal data class TestNowNames(
    val byId: Map<String, String> = emptyMap(),
    private val loaded: Boolean = false,
    private val asked: Set<String> = emptySet(),
) {
    /** The page was opened again: names may have changed, so they are looked up again; the old ones stay until then. */
    fun forNewVisit(): TestNowNames = copy(loaded = false)

    fun needsLookup(ids: Set<String>): Boolean = !loaded || !asked.containsAll(ids)

    /** The names after a lookup for [ids]; [found] is null when it failed, and then the next poll asks again. */
    fun after(found: Map<String, String>?, ids: Set<String>): TestNowNames =
        if (found == null) this else TestNowNames(found, loaded = true, asked = asked + ids)

    /** A person whose name could not be looked up yet is [neutral], not an id. */
    fun shown(ids: Set<String>, neutral: String): Map<String, String> =
        (ids - asked).associateWith { neutral } + byId
}

internal object DeliveryCheckTestNowModel {
    const val TESTING_TIMEOUT_MS = 60_000L
    const val CLOCK_SKEW_TOLERANCE_MS = 5_000L
    const val COOLDOWN_MAX_MS = 30_000L
    const val FAST_POLL_MS = 1_000L
    const val SLOW_POLL_MS = 5_000L

    fun build(
        peopleStatus: DeliveryCheckPeopleStatus,
        contactNamesById: Map<String, String>,
        nowMs: Long,
        timeZone: TimeZone,
        texts: TestNowTexts,
        testNowInFlight: Boolean = false,
        activeRunStartedMs: Long? = null,
        nextPressMs: Long? = null,
    ): DeliveryCheckTestNowScreen {
        val participatingCount = peopleStatus.people.count { it.state == TestNowPersonState.TAKING_PART }
        val tests = peopleStatus.people.mapNotNull { it.test }
        val anyInProgress = tests.any { it.stage.isInProgress }
        val allFinishedForRun = if (activeRunStartedMs != null) {
            val runTests = tests.filter { it.startedMs != null && it.startedMs >= activeRunStartedMs }
            runTests.isNotEmpty() && runTests.none { it.stage.isInProgress }
        } else {
            tests.isNotEmpty() && tests.none { it.stage.isInProgress }
        }
        val latestInProgressStartMs = tests.filter { it.stage.isInProgress }.mapNotNull { it.startedMs }.maxOrNull()
        val effectiveStartMs = if (anyInProgress) {
            listOfNotNull(latestInProgressStartMs, activeRunStartedMs).maxOrNull() ?: nowMs
        } else {
            activeRunStartedMs
        }
        val within60s = effectiveStartMs != null &&
            (nowMs - effectiveStartMs) in -CLOCK_SKEW_TOLERANCE_MS until TESTING_TIMEOUT_MS
        val isTesting = testNowInFlight ||
            (anyInProgress && within60s) ||
            (activeRunStartedMs != null && !allFinishedForRun && within60s)

        val cooldownActive = nextPressMs != null && (nextPressMs - nowMs) in 1L..COOLDOWN_MAX_MS
        val buttonEnabled = participatingCount > 0 && !isTesting && !cooldownActive
        val pollIntervalMs = if (isTesting) FAST_POLL_MS else SLOW_POLL_MS
        val buttonText = texts.text(if (isTesting) TestNowMsg.TESTING else TestNowMsg.TEST_NOW)
        val emptyNotice = if (peopleStatus.hasPeople && participatingCount == 0) {
            texts.text(TestNowMsg.TEST_EMPTY)
        } else {
            null
        }
        val shownTests = peopleStatus.people.mapNotNull { it.shownTest }
        val hasRun = shownTests.isNotEmpty() || isTesting
        val summary = formatSummary(shownTests, activeRunStartedMs, nowMs, timeZone, texts)
        val rows = peopleStatus.people.map { person ->
            buildRow(person, contactNamesById, nowMs, timeZone, texts, hasRun)
        }
        return DeliveryCheckTestNowScreen(
            hasPeople = peopleStatus.hasPeople,
            participatingCount = participatingCount,
            buttonText = buttonText,
            buttonEnabled = buttonEnabled,
            isTesting = isTesting,
            pollIntervalMs = pollIntervalMs,
            summary = summary,
            emptyNotice = emptyNotice,
            rows = rows,
        )
    }

    fun feedbackForReply(reply: DeliveryCheckTestNowReply, texts: TestNowTexts): String? {
        if (!reply.ok) {
            return when (reply.errorKind ?: TestNowErrorKind.UNKNOWN) {
                TestNowErrorKind.COOLDOWN -> texts.text(TestNowMsg.TEST_COOLDOWN)
                TestNowErrorKind.NOT_ON -> texts.text(DeliveryCheckMsg.SEND_NOT_ON)
                TestNowErrorKind.CHECK_OFF -> texts.text(DeliveryCheckMsg.SENT_UNAVAILABLE)
                TestNowErrorKind.UNKNOWN -> texts.text(TestNowMsg.TEST_FAILED)
            }
        }
        return if (reply.sent.isEmpty() && reply.later.isEmpty() && reply.stillWaiting.isNotEmpty()) {
            texts.text(TestNowMsg.TEST_STILL_WAITING)
        } else {
            null
        }
    }

    fun formatElapsedMs(elapsedMs: Long, texts: TestNowTexts): String {
        val s = elapsedMs.coerceAtLeast(0L) / 1_000L
        return when {
            s < 60L -> texts.text(TestNowMsg.ELAPSED_S, s)
            s < 3_600L -> texts.text(TestNowMsg.ELAPSED_MIN, s / 60L)
            else -> texts.text(TestNowMsg.ELAPSED_H, s / 3_600L)
        }
    }

    fun formatTookMs(tookMs: Long, texts: TestNowTexts): String {
        val clamped = tookMs.coerceAtLeast(0L)
        if (clamped < 5_000L) {
            val tenths = (clamped + 50L) / 100L
            if (tenths % 10L != 0L) {
                val formatted = String.format(Locale.ENGLISH, "%d.%d", tenths / 10L, tenths % 10L)
                return texts.text(TestNowMsg.DUR_S_DECIMAL, formatted)
            }
        }
        val seconds = (clamped + 500L) / 1_000L
        if (seconds < 60L) return texts.text(DeliveryCheckMsg.DUR_S, seconds)
        val minutes = (seconds + 30L) / 60L
        if (minutes < 60L) return texts.text(DeliveryCheckMsg.DUR_MIN, minutes)
        return texts.text(DeliveryCheckMsg.DUR_H, (seconds + 1_800L) / 3_600L)
    }

    private fun formatSummary(
        tests: List<TestNowProgress>,
        activeRunStartedMs: Long?,
        nowMs: Long,
        timeZone: TimeZone,
        texts: TestNowTexts,
    ): String? {
        if (tests.isEmpty()) return null
        var arrived = 0
        var onTheWay = 0
        var waiting = 0
        var notArrived = 0
        for (test in tests) {
            when (test.stage) {
                TestNowStage.ARRIVED -> arrived++
                TestNowStage.AT_RELAY, TestNowStage.LEFT -> onTheWay++
                TestNowStage.NOT_SENT -> waiting++
                TestNowStage.NOT_ARRIVED -> notArrived++
                TestNowStage.UNKNOWN -> Unit
            }
        }
        val parts = mutableListOf<String>()
        if (arrived > 0) parts += texts.plural(TestNowPlural.SUMMARY_ARRIVED, arrived, arrived)
        if (onTheWay > 0) parts += texts.plural(TestNowPlural.SUMMARY_ON_THE_WAY, onTheWay, onTheWay)
        if (waiting > 0) parts += texts.plural(TestNowPlural.SUMMARY_WAITING, waiting, waiting)
        if (notArrived > 0) parts += texts.plural(TestNowPlural.SUMMARY_NOT_ARRIVED, notArrived, notArrived)
        if (parts.isEmpty()) return null
        val summaryAtMs = tests.mapNotNull { it.startedMs }.maxOrNull() ?: activeRunStartedMs ?: nowMs
        val target = Calendar.getInstance(timeZone).apply { timeInMillis = summaryAtMs }
        val today = Calendar.getInstance(timeZone).apply { timeInMillis = nowMs }
        val whenText = if (DeliveryCheckFormat.sameDay(target, today)) {
            SimpleDateFormat("HH:mm", Locale.US).apply { this.timeZone = timeZone }.format(Date(summaryAtMs))
        } else {
            DeliveryCheckFormat.formatLastSent(summaryAtMs, nowMs, timeZone, texts)
                .replaceFirstChar { it.uppercase(Locale.ENGLISH) }
        }
        return (listOf(whenText) + parts).joinToString(" · ")
    }

    private fun buildRow(
        person: TestNowPerson,
        contactNamesById: Map<String, String>,
        nowMs: Long,
        timeZone: TimeZone,
        texts: TestNowTexts,
        hasRun: Boolean,
    ): DeliveryCheckRowUi {
        val name = DeliveryCheckFormat.displayName(person.id, contactNamesById)
        val test = person.shownTest
        if (test != null) {
            return buildProgressRow(person.id, name, test, nowMs, texts)
        }
        // Not beside a person whose test did go: then only the state is shown.
        val notSentBadge = if (hasRun && person.test == null && person.state != TestNowPersonState.TAKING_PART) {
            texts.text(TestNowMsg.NOT_SENT_BADGE)
        } else {
            null
        }
        val (title, subtitle, badge) = when (person.state) {
            TestNowPersonState.TAKING_PART -> Triple(
                texts.text(TestNowMsg.STATE_TAKING_PART_TITLE),
                formatLast(person.last, nowMs, timeZone, texts),
                null,
            )
            TestNowPersonState.WAITING_ANSWER -> Triple(
                texts.text(TestNowMsg.STATE_WAITING_ANSWER_TITLE),
                texts.text(TestNowMsg.STATE_WAITING_ANSWER_TEXT, name),
                notSentBadge,
            )
            TestNowPersonState.WAITING_DELIVERY -> Triple(
                texts.text(TestNowMsg.STATE_WAITING_DELIVERY_TITLE),
                texts.text(TestNowMsg.STATE_WAITING_DELIVERY_TEXT, name),
                notSentBadge,
            )
            TestNowPersonState.WAITING_RETRY -> Triple(
                texts.text(TestNowMsg.STATE_WAITING_RETRY_TITLE),
                texts.text(TestNowMsg.STATE_WAITING_RETRY_TEXT, name),
                notSentBadge,
            )
            TestNowPersonState.NO_WAY -> Triple(
                texts.text(TestNowMsg.STATE_NO_WAY_TITLE),
                if (person.internetSetUp) {
                    texts.text(TestNowMsg.STATE_NO_WAY_INTERNET_TEXT)
                } else {
                    texts.text(TestNowMsg.STATE_NO_WAY_TEXT, name)
                },
                notSentBadge,
            )
            TestNowPersonState.OFF -> Triple(
                texts.text(TestNowMsg.STATE_OFF_TITLE),
                texts.text(TestNowMsg.STATE_OFF_TEXT, name),
                notSentBadge,
            )
            TestNowPersonState.UNKNOWN -> Triple(
                texts.text(TestNowMsg.STATE_UNKNOWN_TITLE),
                null,
                notSentBadge,
            )
        }
        val description = listOfNotNull(name, title, badge, subtitle).joinToString(". ")
        return DeliveryCheckRowUi.State(
            id = person.id,
            name = name,
            state = person.state,
            title = title,
            subtitle = subtitle,
            badge = badge,
            description = description,
        )
    }

    private fun buildProgressRow(
        id: String,
        name: String,
        test: TestNowProgress,
        nowMs: Long,
        texts: TestNowTexts,
    ): DeliveryCheckRowUi.Progress {
        val stage = test.stage
        // There is a way, but five other tests are waiting.
        val noPlace = test.error == "probe_places_full"
        val step1Label = texts.text(
            when {
                stage == TestNowStage.NOT_ARRIVED && test.leftMs == null -> TestNowMsg.NOT_SENT_BADGE
                stage == TestNowStage.NOT_SENT || stage == TestNowStage.UNKNOWN -> TestNowMsg.STEP_NOT_SENT_YET
                else -> TestNowMsg.STEP_SENT
            },
        )
        val step1State = when (stage) {
            TestNowStage.LEFT, TestNowStage.AT_RELAY, TestNowStage.ARRIVED -> TestNowStepState.DONE
            TestNowStage.NOT_SENT, TestNowStage.UNKNOWN -> TestNowStepState.PENDING
            TestNowStage.NOT_ARRIVED -> if (test.leftMs != null) TestNowStepState.DONE else TestNowStepState.FAILED
        }

        val effectiveWay = test.over ?: when {
            stage == TestNowStage.AT_RELAY -> TestNowWay.INTERNET
            stage == TestNowStage.LEFT || stage == TestNowStage.ARRIVED ||
                (stage == TestNowStage.NOT_ARRIVED && test.leftMs != null) -> TestNowWay.OTHER
            else -> null
        }
        val isInternet = effectiveWay == TestNowWay.INTERNET
        val step2Label = effectiveWay?.let { wayLabel(it, texts) } ?: texts.text(
            when {
                noPlace -> TestNowMsg.STEP_NO_PLACE
                stage == TestNowStage.NOT_ARRIVED -> TestNowMsg.STEP_NO_WAY
                else -> TestNowMsg.STEP_NO_WAY_YET
            },
        )
        val step2State = if (effectiveWay != null && stage != TestNowStage.UNKNOWN) {
            TestNowStepState.DONE
        } else {
            TestNowStepState.PENDING
        }

        val step3Label = texts.text(
            if (stage == TestNowStage.NOT_ARRIVED) TestNowMsg.STEP_DID_NOT_ARRIVE else TestNowMsg.STEP_ARRIVED,
        )
        val step3State = when (stage) {
            TestNowStage.ARRIVED -> TestNowStepState.DONE
            TestNowStage.NOT_ARRIVED -> TestNowStepState.FAILED
            else -> TestNowStepState.PENDING
        }

        val steps = listOf(
            TestNowStepUi(label = step1Label, state = step1State),
            TestNowStepUi(label = step2Label, state = step2State, isInternet = isInternet),
            TestNowStepUi(label = step3Label, state = step3State),
        )

        val badge = when (stage) {
            TestNowStage.NOT_SENT -> texts.text(TestNowMsg.WAITING_BADGE)
            TestNowStage.LEFT, TestNowStage.AT_RELAY -> {
                val sinceMs = test.leftMs ?: test.startedMs ?: nowMs
                formatElapsedMs(nowMs - sinceMs, texts)
            }
            TestNowStage.ARRIVED -> test.tookMs?.let { formatTookMs(it, texts) }
            TestNowStage.NOT_ARRIVED, TestNowStage.UNKNOWN -> null
        }

        val note = when (stage) {
            TestNowStage.NOT_SENT -> texts.text(
                if (noPlace) TestNowMsg.NOTE_NO_PLACE_YET else TestNowMsg.NOTE_NOT_SENT_YET,
            )
            TestNowStage.AT_RELAY -> texts.text(TestNowMsg.NOTE_AT_RELAY, name)
            TestNowStage.NOT_ARRIVED -> when {
                test.error == "cancelled" -> texts.text(
                    TestNowMsg.NOTE_NOT_ARRIVED_CANCELLED,
                    DeliveryCheckFormat.failureText("cancelled", texts),
                )
                // Once it has left, only a missing receipt says why; other reasons would deny that it went.
                test.error != null && (test.leftMs == null || test.error == "receipt_timeout") -> texts.text(
                    TestNowMsg.NOTE_NOT_ARRIVED_REASON,
                    DeliveryCheckFormat.failureText(test.error, texts),
                )
                else -> texts.text(TestNowMsg.NOTE_NOT_ARRIVED)
            }
            TestNowStage.UNKNOWN -> texts.text(TestNowMsg.STATE_UNKNOWN_TITLE)
            TestNowStage.LEFT, TestNowStage.ARRIVED -> null
        }

        val notSentYetText = texts.text(TestNowMsg.STEP_NOT_SENT_YET)
        val spokenSteps = steps
            .filter { it.state != TestNowStepState.PENDING || it.label == notSentYetText }
            .joinToString(", ") { it.label }
            .takeIf { it.isNotEmpty() }
        val spokenBadge = if (stage == TestNowStage.LEFT || stage == TestNowStage.AT_RELAY) null else badge
        val description = listOfNotNull(name, spokenBadge, spokenSteps, note).joinToString(". ")
        return DeliveryCheckRowUi.Progress(
            id = id,
            name = name,
            stage = stage,
            badge = badge,
            steps = steps,
            note = note,
            isInternet = isInternet,
            description = description,
        )
    }

    /** Null when the core's words are not understood: then nothing is said. */
    private fun formatLast(last: TestNowLastResult?, nowMs: Long, timeZone: TimeZone, texts: TestNowTexts): String? {
        if (last == null) return texts.text(TestNowMsg.LAST_TEST_NONE)
        val at = DeliveryCheckFormat.formatLastSent(last.atMs ?: return null, nowMs, timeZone, texts)
        return when (last.result) {
            "delivered" -> texts.text(
                TestNowMsg.LAST_TEST_ARRIVED,
                at,
                wayInSentence(last.over ?: TestNowWay.OTHER, texts),
                formatTookMs(last.tookMs ?: return null, texts),
            )
            "expired" -> texts.text(TestNowMsg.LAST_TEST_DID_NOT_ARRIVE, at)
            else -> null
        }
    }

    private fun wayLabel(way: TestNowWay, texts: TestNowTexts): String = when (way) {
        TestNowWay.BLUETOOTH -> texts.text(TestNowMsg.WAY_BLUETOOTH)
        TestNowWay.WIFI -> texts.text(TestNowMsg.WAY_WIFI)
        TestNowWay.INTERNET -> texts.text(TestNowMsg.WAY_INTERNET)
        TestNowWay.OTHER -> texts.text(TestNowMsg.WAY_OTHER)
    }

    private fun wayInSentence(way: TestNowWay, texts: TestNowTexts): String {
        val label = wayLabel(way, texts)
        return when (way) {
            TestNowWay.BLUETOOTH, TestNowWay.WIFI -> label
            TestNowWay.INTERNET, TestNowWay.OTHER -> label.lowercase(Locale.ENGLISH)
        }
    }
}

private fun JSONObject.stringOrNull(key: String): String? {
    if (!has(key) || isNull(key)) return null
    return (opt(key) as? String)?.takeIf { it.isNotEmpty() }
}

private fun JSONObject.longOrNull(key: String, allowZero: Boolean = false): Long? {
    if (!has(key) || isNull(key)) return null
    val value = when (val raw = opt(key)) {
        is Long -> raw
        is Int -> raw.toLong()
        is Short -> raw.toLong()
        is Byte -> raw.toLong()
        else -> return null
    }
    return value.takeIf { if (allowZero) it >= 0L else it > 0L }
}

private fun JSONObject.boolOrFalse(key: String): Boolean {
    if (!has(key) || isNull(key)) return false
    return (opt(key) as? Boolean) ?: false
}
