@file:android.annotation.SuppressLint("ViewConstructor")

package org.estudely.pathweft

import android.app.Activity
import android.app.AlertDialog
import android.app.Dialog
import android.content.Context
import android.content.res.ColorStateList
import android.content.res.Configuration
import android.content.res.Resources
import android.graphics.Canvas
import android.graphics.DashPathEffect
import android.graphics.Paint
import android.graphics.Path
import android.graphics.drawable.ColorDrawable
import android.graphics.drawable.GradientDrawable
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.text.TextUtils
import android.util.TypedValue
import android.view.Gravity
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.view.Window
import android.view.WindowManager
import android.widget.CheckBox
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import org.json.JSONArray
import org.json.JSONObject
import java.io.IOException
import java.lang.ref.WeakReference
import java.net.URL
import java.text.SimpleDateFormat
import java.util.Base64
import java.util.Calendar
import java.util.Date
import java.util.Locale
import java.util.TimeZone
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.ScheduledExecutorService
import java.util.concurrent.ScheduledFuture
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong
import java.util.concurrent.atomic.AtomicReference
import javax.net.ssl.HttpsURLConnection

/*
 * delivery check (D-94): all Android code for "Help test delivery" — status parsing, Settings rows,
 * turning on/off bottom sheets, the "What is sent" page, and the background upload worker.
 * Kept in this one file (plus res/values/delivery_check.xml) so the whole feature can be deleted
 * in one change before the public beta.
 */

internal object DeliveryCheckKey {
    private val PATTERN = Regex("^[0-9a-f]{32}$")

    /** Test-only override so UI and JVM tests can simulate a valid or missing app key. */
    @Volatile var appKeyForTest: String? = null

    fun isValid(key: String?): Boolean = key != null && PATTERN.matches(key)

    fun current(): String {
        val raw = appKeyForTest ?: BuildConfig.CHECK_APP_KEY
        return if (isValid(raw)) raw else ""
    }
}

internal data class DeliveryCheckStatus(
    val available: Boolean = false,
    val on: Boolean = false,
    val damaged: Boolean = false,
    val tester: String = "",
    val testerDisplay: String = "",
    val takingPart: List<String> = emptyList(),
    val notTakingPart: List<String> = emptyList(),
    val lastUploadMs: Long? = null,
    val lastReport: JSONObject? = null,
    val deletePending: Boolean = false,
    val hasPeople: Boolean = false,
    val people: List<TestNowPerson> = emptyList(),
) {
    /** Everybody this status names. */
    fun contactIds(): Set<String> = (takingPart + notTakingPart + people.map { it.id }).toSet()

    companion object {
        val UNAVAILABLE = DeliveryCheckStatus()

        fun formatTester(raw: String): String =
            if (raw.length == 8) "${raw.substring(0, 4)}-${raw.substring(4)}" else raw

        /**
         * Parses a bridge response from `check_status` or `check_set`.
         * Any bridge error (including `"unknown native operation"` from an older native library),
         * missing result, or empty/invalid [appKey] is treated as not available.
         */
        fun parse(response: JSONObject?, appKey: String): DeliveryCheckStatus {
            if (response == null || !response.optBoolean("ok", false)) return UNAVAILABLE
            val result = response.optJSONObject("result") ?: return UNAVAILABLE
            val keyOk = DeliveryCheckKey.isValid(appKey)
            val damaged = result.optBoolean("damaged", false)
            val coreAvailable = !damaged && result.optBoolean("available", false)
            val coreOn = !damaged && result.optBoolean("on", false)
            // Keep the row visible whenever the core is already on so a tester who updated to a build
            // without CHECK_APP_KEY can still turn delivery check off.
            val available = (keyOk && coreAvailable) || coreOn
            val on = coreOn
            val tester = if (result.has("tester") && !result.isNull("tester")) result.optString("tester", "") else ""
            val display = if (result.has("tester_display") && !result.isNull("tester_display")) {
                result.optString("tester_display", "").ifEmpty { formatTester(tester) }
            } else {
                formatTester(tester)
            }
            val lastUpload = if (result.has("last_upload_ms") && !result.isNull("last_upload_ms")) {
                result.optLong("last_upload_ms", -1L).takeIf { it > 0L }
            } else null
            val lastReport = if (result.has("last_report") && !result.isNull("last_report")) {
                result.optJSONObject("last_report")
            } else null
            val peopleStatus = if (damaged) DeliveryCheckPeopleStatus.ABSENT else DeliveryCheckPeopleStatus.parse(result)
            return DeliveryCheckStatus(
                available = available,
                on = on,
                damaged = damaged,
                tester = tester,
                testerDisplay = display,
                takingPart = stringList(result.optJSONArray("taking_part")),
                notTakingPart = stringList(result.optJSONArray("not_taking_part")),
                lastUploadMs = lastUpload,
                lastReport = lastReport,
                deletePending = keyOk && !damaged && result.optBoolean("delete_pending", false),
                hasPeople = peopleStatus.hasPeople,
                people = peopleStatus.people,
            )
        }

        private fun stringList(array: JSONArray?): List<String> {
            if (array == null) return emptyList()
            return (0 until array.length()).mapNotNull { index ->
                if (array.isNull(index)) null else array.optString(index, "").takeIf { it.isNotEmpty() }
            }
        }
    }
}

internal enum class DeliveryCheckMsg(val resource: String) {
    TITLE("delivery_check_title"),
    OFF("delivery_check_off"),
    ON_NOT_SENT("delivery_check_on_not_sent"),
    ON_LAST_SENT("delivery_check_on_last_sent"),
    ON_NO_NUMBER_NOT_SENT("delivery_check_on_no_number_not_sent"),
    ON_NO_NUMBER_LAST_SENT("delivery_check_on_no_number_last_sent"),
    TODAY_AT("delivery_check_today_at"),
    YESTERDAY_AT("delivery_check_yesterday_at"),
    DATE_AT("delivery_check_date_at"),
    WHAT_IS_SENT("delivery_check_what_is_sent"),
    ON_TITLE("delivery_check_on_title"),
    ON_P1("delivery_check_on_p1"),
    ON_P2("delivery_check_on_p2"),
    ON_P3("delivery_check_on_p3"),
    NOT_NOW("delivery_check_not_now"),
    TURN_ON("delivery_check_turn_on"),
    OFF_TITLE("delivery_check_off_title"),
    OFF_BODY("delivery_check_off_body"),
    OFF_DELETE("delivery_check_off_delete"),
    CANCEL("delivery_check_cancel"),
    TURN_OFF("delivery_check_turn_off"),
    FAILED("delivery_check_failed"),
    SENT_UNAVAILABLE("delivery_check_sent_unavailable"),
    SENT_NONE_YET("delivery_check_sent_none_yet"),
    SENT_HEADER_NUMBER("delivery_check_sent_header_number"),
    SENT_HEADER_APP("delivery_check_sent_header_app"),
    SENT_HEADER_ANDROID("delivery_check_sent_header_android"),
    SENT_DAY_TODAY("delivery_check_sent_day_today"),
    SENT_DAY_YESTERDAY("delivery_check_sent_day_yesterday"),
    SENT_DAY_ON("delivery_check_sent_day_on"),
    SENT_DAY_LATEST("delivery_check_sent_day_latest"),
    SENT_NONE("delivery_check_sent_none"),
    ARRIVED_WITH_BREAKDOWN("delivery_check_arrived_with_breakdown"),
    ARRIVED_PLAIN("delivery_check_arrived_plain"),
    PATH_NEARBY_MEDIAN("delivery_check_path_nearby_median"),
    PATH_NEARBY("delivery_check_path_nearby"),
    PATH_INTERNET_MEDIAN("delivery_check_path_internet_median"),
    PATH_INTERNET("delivery_check_path_internet"),
    PATH_OTHER_MEDIAN("delivery_check_path_other_median"),
    PATH_OTHER("delivery_check_path_other"),
    NOT_ARRIVED("delivery_check_not_arrived"),
    NOT_ARRIVED_REASON("delivery_check_not_arrived_reason"),
    SKIPPED("delivery_check_skipped"),
    NOT_SENT("delivery_check_not_sent"),
    SENT_ONLY_SKIPPED("delivery_check_sent_only_skipped"),
    SKIP_PREVIOUS("delivery_check_skip_previous"),
    SKIP_PLACES("delivery_check_skip_places"),
    SKIP_BUTTON("delivery_check_skip_button"),
    SKIP_QUEUE("delivery_check_skip_queue"),
    REASON_NO_ROUTE("delivery_check_reason_no_route"),
    REASON_NO_RELAY("delivery_check_reason_no_relay"),
    REASON_CONNECT_FAILED("delivery_check_reason_connect_failed"),
    REASON_RECEIPT_TIMEOUT("delivery_check_reason_receipt_timeout"),
    REASON_CANCELLED("delivery_check_reason_cancelled"),
    REASON_OTHER("delivery_check_reason_other"),
    RECEIVED_NONE("delivery_check_received_none"),
    TRIMMED("delivery_check_trimmed"),
    TAKING_PART("delivery_check_taking_part"),
    TAKING_PART_NONE("delivery_check_taking_part_none"),
    NOT_TAKING_PART("delivery_check_not_taking_part"),
    LAST_SENT_LINE("delivery_check_last_sent_line"),
    NOT_SENT_LINE("delivery_check_not_sent_line"),
    SEND_NOW("delivery_check_send_now"),
    SENDING("delivery_check_sending"),
    SEND_SENT("delivery_check_send_sent"),
    SEND_NOTHING_NEW("delivery_check_send_nothing_new"),
    SEND_LIMIT("delivery_check_send_limit"),
    SEND_NO_NETWORK("delivery_check_send_no_network"),
    SEND_FAILED("delivery_check_send_failed"),
    SEND_NOT_ON("delivery_check_send_not_on"),
    DUR_S("delivery_check_dur_s"),
    DUR_MIN("delivery_check_dur_min"),
    DUR_H("delivery_check_dur_h"),
}

internal enum class DeliveryCheckPlural(val resource: String) {
    SENT_TOTAL("delivery_check_sent_total"),
    SENT_TOTAL_DAYS("delivery_check_sent_total_days"),
    RECEIVED_TOTAL("delivery_check_received_total"),
    PHONE_EVENTS("delivery_check_phone_events"),
}

internal interface DeliveryCheckTexts {
    fun text(id: DeliveryCheckMsg, vararg args: Any): String
    fun plural(id: DeliveryCheckPlural, count: Int, vararg args: Any): String
}

internal val DELIVERY_CHECK_STRINGS: Map<DeliveryCheckMsg, Int> = mapOf(
    DeliveryCheckMsg.TITLE to R.string.delivery_check_title,
    DeliveryCheckMsg.OFF to R.string.delivery_check_off,
    DeliveryCheckMsg.ON_NOT_SENT to R.string.delivery_check_on_not_sent,
    DeliveryCheckMsg.ON_LAST_SENT to R.string.delivery_check_on_last_sent,
    DeliveryCheckMsg.ON_NO_NUMBER_NOT_SENT to R.string.delivery_check_on_no_number_not_sent,
    DeliveryCheckMsg.ON_NO_NUMBER_LAST_SENT to R.string.delivery_check_on_no_number_last_sent,
    DeliveryCheckMsg.TODAY_AT to R.string.delivery_check_today_at,
    DeliveryCheckMsg.YESTERDAY_AT to R.string.delivery_check_yesterday_at,
    DeliveryCheckMsg.DATE_AT to R.string.delivery_check_date_at,
    DeliveryCheckMsg.WHAT_IS_SENT to R.string.delivery_check_what_is_sent,
    DeliveryCheckMsg.ON_TITLE to R.string.delivery_check_on_title,
    DeliveryCheckMsg.ON_P1 to R.string.delivery_check_on_p1,
    DeliveryCheckMsg.ON_P2 to R.string.delivery_check_on_p2,
    DeliveryCheckMsg.ON_P3 to R.string.delivery_check_on_p3,
    DeliveryCheckMsg.NOT_NOW to R.string.delivery_check_not_now,
    DeliveryCheckMsg.TURN_ON to R.string.delivery_check_turn_on,
    DeliveryCheckMsg.OFF_TITLE to R.string.delivery_check_off_title,
    DeliveryCheckMsg.OFF_BODY to R.string.delivery_check_off_body,
    DeliveryCheckMsg.OFF_DELETE to R.string.delivery_check_off_delete,
    DeliveryCheckMsg.CANCEL to R.string.delivery_check_cancel,
    DeliveryCheckMsg.TURN_OFF to R.string.delivery_check_turn_off,
    DeliveryCheckMsg.FAILED to R.string.delivery_check_failed,
    DeliveryCheckMsg.SENT_UNAVAILABLE to R.string.delivery_check_sent_unavailable,
    DeliveryCheckMsg.SENT_NONE_YET to R.string.delivery_check_sent_none_yet,
    DeliveryCheckMsg.SENT_HEADER_NUMBER to R.string.delivery_check_sent_header_number,
    DeliveryCheckMsg.SENT_HEADER_APP to R.string.delivery_check_sent_header_app,
    DeliveryCheckMsg.SENT_HEADER_ANDROID to R.string.delivery_check_sent_header_android,
    DeliveryCheckMsg.SENT_DAY_TODAY to R.string.delivery_check_sent_day_today,
    DeliveryCheckMsg.SENT_DAY_YESTERDAY to R.string.delivery_check_sent_day_yesterday,
    DeliveryCheckMsg.SENT_DAY_ON to R.string.delivery_check_sent_day_on,
    DeliveryCheckMsg.SENT_DAY_LATEST to R.string.delivery_check_sent_day_latest,
    DeliveryCheckMsg.SENT_NONE to R.string.delivery_check_sent_none,
    DeliveryCheckMsg.ARRIVED_WITH_BREAKDOWN to R.string.delivery_check_arrived_with_breakdown,
    DeliveryCheckMsg.ARRIVED_PLAIN to R.string.delivery_check_arrived_plain,
    DeliveryCheckMsg.PATH_NEARBY_MEDIAN to R.string.delivery_check_path_nearby_median,
    DeliveryCheckMsg.PATH_NEARBY to R.string.delivery_check_path_nearby,
    DeliveryCheckMsg.PATH_INTERNET_MEDIAN to R.string.delivery_check_path_internet_median,
    DeliveryCheckMsg.PATH_INTERNET to R.string.delivery_check_path_internet,
    DeliveryCheckMsg.PATH_OTHER_MEDIAN to R.string.delivery_check_path_other_median,
    DeliveryCheckMsg.PATH_OTHER to R.string.delivery_check_path_other,
    DeliveryCheckMsg.NOT_ARRIVED to R.string.delivery_check_not_arrived,
    DeliveryCheckMsg.NOT_ARRIVED_REASON to R.string.delivery_check_not_arrived_reason,
    DeliveryCheckMsg.SKIPPED to R.string.delivery_check_skipped,
    DeliveryCheckMsg.NOT_SENT to R.string.delivery_check_not_sent,
    DeliveryCheckMsg.SENT_ONLY_SKIPPED to R.string.delivery_check_sent_only_skipped,
    DeliveryCheckMsg.SKIP_PREVIOUS to R.string.delivery_check_skip_previous,
    DeliveryCheckMsg.SKIP_PLACES to R.string.delivery_check_skip_places,
    DeliveryCheckMsg.SKIP_BUTTON to R.string.delivery_check_skip_button,
    DeliveryCheckMsg.SKIP_QUEUE to R.string.delivery_check_skip_queue,
    DeliveryCheckMsg.REASON_NO_ROUTE to R.string.delivery_check_reason_no_route,
    DeliveryCheckMsg.REASON_NO_RELAY to R.string.delivery_check_reason_no_relay,
    DeliveryCheckMsg.REASON_CONNECT_FAILED to R.string.delivery_check_reason_connect_failed,
    DeliveryCheckMsg.REASON_RECEIPT_TIMEOUT to R.string.delivery_check_reason_receipt_timeout,
    DeliveryCheckMsg.REASON_CANCELLED to R.string.delivery_check_reason_cancelled,
    DeliveryCheckMsg.REASON_OTHER to R.string.delivery_check_reason_other,
    DeliveryCheckMsg.RECEIVED_NONE to R.string.delivery_check_received_none,
    DeliveryCheckMsg.TRIMMED to R.string.delivery_check_trimmed,
    DeliveryCheckMsg.TAKING_PART to R.string.delivery_check_taking_part,
    DeliveryCheckMsg.TAKING_PART_NONE to R.string.delivery_check_taking_part_none,
    DeliveryCheckMsg.NOT_TAKING_PART to R.string.delivery_check_not_taking_part,
    DeliveryCheckMsg.LAST_SENT_LINE to R.string.delivery_check_last_sent_line,
    DeliveryCheckMsg.NOT_SENT_LINE to R.string.delivery_check_not_sent_line,
    DeliveryCheckMsg.SEND_NOW to R.string.delivery_check_send_now,
    DeliveryCheckMsg.SENDING to R.string.delivery_check_sending,
    DeliveryCheckMsg.SEND_SENT to R.string.delivery_check_send_sent,
    DeliveryCheckMsg.SEND_NOTHING_NEW to R.string.delivery_check_send_nothing_new,
    DeliveryCheckMsg.SEND_LIMIT to R.string.delivery_check_send_limit,
    DeliveryCheckMsg.SEND_NO_NETWORK to R.string.delivery_check_send_no_network,
    DeliveryCheckMsg.SEND_FAILED to R.string.delivery_check_send_failed,
    DeliveryCheckMsg.SEND_NOT_ON to R.string.delivery_check_send_not_on,
    DeliveryCheckMsg.DUR_S to R.string.delivery_check_dur_s,
    DeliveryCheckMsg.DUR_MIN to R.string.delivery_check_dur_min,
    DeliveryCheckMsg.DUR_H to R.string.delivery_check_dur_h,
)

internal val DELIVERY_CHECK_PLURALS: Map<DeliveryCheckPlural, Int> = mapOf(
    DeliveryCheckPlural.SENT_TOTAL to R.plurals.delivery_check_sent_total,
    DeliveryCheckPlural.SENT_TOTAL_DAYS to R.plurals.delivery_check_sent_total_days,
    DeliveryCheckPlural.RECEIVED_TOTAL to R.plurals.delivery_check_received_total,
    DeliveryCheckPlural.PHONE_EVENTS to R.plurals.delivery_check_phone_events,
)

internal class ResourceDeliveryCheckTexts(private val resources: Resources) : DeliveryCheckTexts {
    override fun text(id: DeliveryCheckMsg, vararg args: Any): String =
        resources.getString(DELIVERY_CHECK_STRINGS.getValue(id), *args)

    override fun plural(id: DeliveryCheckPlural, count: Int, vararg args: Any): String =
        resources.getQuantityString(DELIVERY_CHECK_PLURALS.getValue(id), count, *args)

    fun raw(resId: Int, vararg args: Any): String =
        if (args.isEmpty()) resources.getString(resId) else resources.getString(resId, *args)
}

internal data class DeliveryCheckReportView(
    val header: String,
    val sentParagraph: String,
    val receivedParagraph: String?,
    val notes: List<String>,
    val participantsParagraph: String,
    val lastSentLine: String?,
)

internal object DeliveryCheckFormat {
    private val APP_CODE_SUFFIX = Regex("""\s+\(\d+\)$""")

    fun formatLastSent(
        lastUploadMs: Long,
        nowMs: Long,
        timeZone: TimeZone,
        texts: DeliveryCheckTexts,
    ): String {
        val timeFormat = SimpleDateFormat("HH:mm", Locale.US).apply { this.timeZone = timeZone }
        val hhmm = timeFormat.format(Date(lastUploadMs))
        val target = Calendar.getInstance(timeZone).apply { timeInMillis = lastUploadMs }
        val today = Calendar.getInstance(timeZone).apply { timeInMillis = nowMs }
        val yesterday = Calendar.getInstance(timeZone).apply {
            timeInMillis = nowMs
            add(Calendar.DAY_OF_YEAR, -1)
        }
        return when {
            sameDay(target, today) -> texts.text(DeliveryCheckMsg.TODAY_AT, hhmm)
            sameDay(target, yesterday) -> texts.text(DeliveryCheckMsg.YESTERDAY_AT, hhmm)
            else -> {
                val dateFormat = SimpleDateFormat("d MMM", Locale.ENGLISH).apply { this.timeZone = timeZone }
                texts.text(DeliveryCheckMsg.DATE_AT, dateFormat.format(Date(lastUploadMs)), hhmm)
            }
        }
    }

    fun formatReport(
        status: DeliveryCheckStatus,
        contactNamesById: Map<String, String>,
        appVersion: String,
        phoneModel: String,
        androidVersion: String,
        nowMs: Long,
        timeZone: TimeZone,
        texts: DeliveryCheckTexts,
    ): DeliveryCheckReportView {
        val report = status.lastReport
        val testerDisplay = report?.optString("tester", "")?.takeIf { it.isNotEmpty() }
            ?.let { DeliveryCheckStatus.formatTester(it) }
            ?: status.testerDisplay
        // The header is about this phone now; the last report may be from before an update.
        val appDisplay = appVersion.replace(APP_CODE_SUFFIX, "")

        val headerParts = mutableListOf<String>()
        if (testerDisplay.isNotEmpty()) headerParts += texts.text(DeliveryCheckMsg.SENT_HEADER_NUMBER, testerDisplay)
        if (appDisplay.isNotEmpty()) headerParts += texts.text(DeliveryCheckMsg.SENT_HEADER_APP, appDisplay)
        if (phoneModel.isNotEmpty()) headerParts += phoneModel
        if (androidVersion.isNotEmpty()) headerParts += texts.text(DeliveryCheckMsg.SENT_HEADER_ANDROID, androidVersion)
        val header = headerParts.joinToString(" · ")

        val lastSentLine = status.lastUploadMs?.let {
            texts.text(DeliveryCheckMsg.LAST_SENT_LINE, formatLastSent(it, nowMs, timeZone, texts))
        } ?: texts.text(DeliveryCheckMsg.NOT_SENT_LINE)

        val participants = formatParticipants(status.takingPart, status.notTakingPart, contactNamesById, texts)

        if (report == null) {
            return DeliveryCheckReportView(
                header = header,
                sentParagraph = texts.text(DeliveryCheckMsg.SENT_NONE_YET),
                receivedParagraph = null,
                notes = emptyList(),
                participantsParagraph = participants,
                lastSentLine = lastSentLine,
            )
        }

        val sentRows = objects(report.optJSONArray("sent"))
        val gotRows = objects(report.optJSONArray("got"))
        val phoneRows = objects(report.optJSONArray("phone_events"))
        // A skipped test was never sent: it neither counts as sent nor dates the sentence.
        val sent = sentRows.filter { it.optString("result", "") != "skipped" && !neverWentOut(it) }
        val dayLabel = reportDayLabel(report, sent, nowMs, timeZone, texts)

        val sentParagraph = formatSent(sentRows, sent.size, dayLabel, texts)
        val receivedParagraph = if (gotRows.isEmpty()) {
            texts.text(DeliveryCheckMsg.RECEIVED_NONE)
        } else {
            texts.plural(DeliveryCheckPlural.RECEIVED_TOTAL, gotRows.size, gotRows.size)
        }
        val notes = mutableListOf<String>()
        if (phoneRows.isNotEmpty()) {
            notes += texts.plural(DeliveryCheckPlural.PHONE_EVENTS, phoneRows.size, phoneRows.size)
        }
        if (report.optBoolean("trimmed", false)) {
            notes += texts.text(DeliveryCheckMsg.TRIMMED)
        }
        return DeliveryCheckReportView(
            header = header,
            sentParagraph = sentParagraph,
            receivedParagraph = receivedParagraph,
            notes = notes,
            participantsParagraph = participants,
            lastSentLine = lastSentLine,
        )
    }

    /** A button test that ended without ever leaving this phone (no way, or no free place). */
    private fun neverWentOut(row: JSONObject): Boolean =
        row.optString("by", "") == "button" && row.optString("result", "") == "expired" &&
            !row.has("left") && row.optString("failure", "") != "missing"

    /** [dayLabel] is null when the sent tests are of several days: the sentence then names none. */
    private fun formatSent(rows: List<JSONObject>, sent: Int, dayLabel: String?, texts: DeliveryCheckTexts): String {
        if (rows.isEmpty()) return texts.text(DeliveryCheckMsg.SENT_NONE)
        val sentences = mutableListOf<String>()
        sentences += when {
            sent == 0 -> texts.text(DeliveryCheckMsg.SENT_ONLY_SKIPPED)
            dayLabel == null -> texts.plural(DeliveryCheckPlural.SENT_TOTAL_DAYS, sent, sent)
            else -> texts.plural(DeliveryCheckPlural.SENT_TOTAL, sent, sent, dayLabel)
        }

        var arrived = 0
        var nearby = 0
        val nearbyDelays = mutableListOf<Long>()
        var internet = 0
        val internetDelays = mutableListOf<Long>()
        var other = 0
        val otherDelays = mutableListOf<Long>()
        var expired = 0
        val expiredReasons = mutableListOf<String>()
        val skipReasons = mutableListOf<DeliveryCheckMsg>()
        val notSentReasons = mutableListOf<String>()

        for (row in rows) {
            if (neverWentOut(row)) {
                val code = row.optString("failure", "")
                notSentReasons += if (code == "probe_places_full") texts.text(DeliveryCheckMsg.SKIP_PLACES)
                    else failureText(code, texts)
                continue
            }
            when (row.optString("result", "")) {
                "delivered" -> {
                    arrived++
                    val delay = delaySeconds(row)
                    when (row.optString("over", "")) {
                        "bluetooth", "lan", "direct_wifi", "wifi_aware", "wifi_direct" -> {
                            nearby++
                            if (delay != null) nearbyDelays += delay
                        }
                        "internet" -> {
                            internet++
                            if (delay != null) internetDelays += delay
                        }
                        else -> {
                            other++
                            if (delay != null) otherDelays += delay
                        }
                    }
                }
                "expired" -> {
                    expired++
                    row.optString("failure", "").takeIf { it.isNotEmpty() }?.let { expiredReasons += it }
                }
                "skipped" -> skipReasons += when (row.optString("failure", "")) {
                    "previous_probe_waiting" -> DeliveryCheckMsg.SKIP_PREVIOUS
                    "probe_places_full" -> DeliveryCheckMsg.SKIP_PLACES
                    "button_test_waiting" -> DeliveryCheckMsg.SKIP_BUTTON
                    "queue_failed" -> DeliveryCheckMsg.SKIP_QUEUE
                    else -> DeliveryCheckMsg.REASON_OTHER
                }
            }
        }

        if (arrived > 0) {
            val parts = mutableListOf<String>()
            if (nearby > 0) {
                val med = median(nearbyDelays)
                parts += if (med != null) {
                    texts.text(DeliveryCheckMsg.PATH_NEARBY_MEDIAN, nearby, formatDuration(med, texts))
                } else {
                    texts.text(DeliveryCheckMsg.PATH_NEARBY, nearby)
                }
            }
            if (internet > 0) {
                val med = median(internetDelays)
                parts += if (med != null) {
                    texts.text(DeliveryCheckMsg.PATH_INTERNET_MEDIAN, internet, formatDuration(med, texts))
                } else {
                    texts.text(DeliveryCheckMsg.PATH_INTERNET, internet)
                }
            }
            if (other > 0) {
                val med = median(otherDelays)
                parts += if (med != null) {
                    texts.text(DeliveryCheckMsg.PATH_OTHER_MEDIAN, other, formatDuration(med, texts))
                } else {
                    texts.text(DeliveryCheckMsg.PATH_OTHER, other)
                }
            }
            sentences += if (parts.isNotEmpty()) {
                texts.text(DeliveryCheckMsg.ARRIVED_WITH_BREAKDOWN, arrived, parts.joinToString(", "))
            } else {
                texts.text(DeliveryCheckMsg.ARRIVED_PLAIN, arrived)
            }
        }

        if (expired > 0) {
            val topReason = expiredReasons.groupingBy { it }.eachCount().maxByOrNull { it.value }?.key
            val friendly = topReason?.let { failureText(it, texts) }
            sentences += if (friendly != null) {
                texts.text(DeliveryCheckMsg.NOT_ARRIVED_REASON, expired, friendly)
            } else {
                texts.text(DeliveryCheckMsg.NOT_ARRIVED, expired)
            }
        }

        for ((reason, count) in notSentReasons.groupingBy { it }.eachCount()) {
            sentences += texts.text(DeliveryCheckMsg.NOT_SENT, count, reason)
        }

        for ((reason, count) in skipReasons.groupingBy { it }.eachCount()) {
            sentences += texts.text(DeliveryCheckMsg.SKIPPED, count, texts.text(reason))
        }

        return sentences.joinToString(" ")
    }

    private fun delaySeconds(row: JSONObject): Long? {
        if (!row.has("receipt") || row.isNull("receipt")) return null
        val receipt = row.optLong("receipt", Long.MIN_VALUE)
        if (receipt == Long.MIN_VALUE) return null
        val start = when {
            row.has("left") && !row.isNull("left") -> row.optLong("left", Long.MIN_VALUE)
            row.has("queued") && !row.isNull("queued") -> row.optLong("queued", Long.MIN_VALUE)
            else -> Long.MIN_VALUE
        }
        if (start == Long.MIN_VALUE) return null
        return (receipt - start).coerceAtLeast(0L)
    }

    private fun median(values: List<Long>): Long? {
        if (values.isEmpty()) return null
        val sorted = values.sorted()
        val mid = sorted.size / 2
        return if (sorted.size % 2 == 1) sorted[mid] else (sorted[mid - 1] + sorted[mid]) / 2L
    }

    internal fun formatDuration(seconds: Long, texts: DeliveryCheckTexts): String {
        val clamped = seconds.coerceAtLeast(0L)
        return when {
            clamped < 60L -> texts.text(DeliveryCheckMsg.DUR_S, clamped)
            clamped < 3600L -> texts.text(DeliveryCheckMsg.DUR_MIN, (clamped + 30L) / 60L)
            else -> texts.text(DeliveryCheckMsg.DUR_H, (clamped + 1800L) / 3600L)
        }
    }

    internal fun failureText(code: String, texts: DeliveryCheckTexts): String = when (code) {
        "no_route" -> texts.text(DeliveryCheckMsg.REASON_NO_ROUTE)
        "no_relay", "mailbox_unavailable", "mailbox_full" -> texts.text(DeliveryCheckMsg.REASON_NO_RELAY)
        "connect_failed", "write_failed" -> texts.text(DeliveryCheckMsg.REASON_CONNECT_FAILED)
        "receipt_timeout" -> texts.text(DeliveryCheckMsg.REASON_RECEIPT_TIMEOUT)
        "cancelled" -> texts.text(DeliveryCheckMsg.REASON_CANCELLED)
        else -> texts.text(DeliveryCheckMsg.REASON_OTHER)
    }

    private fun reportDayLabel(
        report: JSONObject,
        sentRows: List<JSONObject>,
        nowMs: Long,
        timeZone: TimeZone,
        texts: DeliveryCheckTexts,
    ): String? {
        val dayFormat = SimpleDateFormat("yyyy-MM-dd", Locale.US).apply { this.timeZone = timeZone }
        val today = dayFormat.format(Date(nowMs))
        val yesterday = dayFormat.format(Calendar.getInstance(timeZone).apply {
            timeInMillis = nowMs
            add(Calendar.DAY_OF_YEAR, -1)
        }.time)
        val sentDays = sentRows.mapNotNull { it.optString("day", "").takeIf { d -> d.isNotEmpty() } }.toSet()
        if (sentDays.size > 1) return null
        val chosen = sentDays.singleOrNull() ?: report.optString("day", "")
        return when {
            chosen.isEmpty() -> texts.text(DeliveryCheckMsg.SENT_DAY_LATEST)
            chosen == today -> texts.text(DeliveryCheckMsg.SENT_DAY_TODAY)
            chosen == yesterday -> texts.text(DeliveryCheckMsg.SENT_DAY_YESTERDAY)
            else -> texts.text(DeliveryCheckMsg.SENT_DAY_ON, chosen)
        }
    }

    internal fun displayName(id: String, contactNamesById: Map<String, String>): String =
        contactNamesById[id]?.takeIf { it.isNotBlank() } ?: if (id.length > 12) "${id.take(12)}…" else id

    private fun formatParticipants(
        takingPart: List<String>,
        notTakingPart: List<String>,
        contactNamesById: Map<String, String>,
        texts: DeliveryCheckTexts,
    ): String {
        val parts = mutableListOf<String>()
        parts += if (takingPart.isEmpty()) {
            texts.text(DeliveryCheckMsg.TAKING_PART_NONE)
        } else {
            texts.text(DeliveryCheckMsg.TAKING_PART, takingPart.joinToString(", ") { displayName(it, contactNamesById) })
        }
        if (notTakingPart.isNotEmpty()) {
            parts += texts.text(DeliveryCheckMsg.NOT_TAKING_PART, notTakingPart.joinToString(", ") { displayName(it, contactNamesById) })
        }
        return parts.joinToString(" ")
    }

    private fun objects(array: JSONArray?): List<JSONObject> {
        if (array == null) return emptyList()
        return (0 until array.length()).mapNotNull { index ->
            if (array.isNull(index)) null else array.optJSONObject(index)
        }
    }

    internal fun sameDay(a: Calendar, b: Calendar): Boolean =
        a.get(Calendar.ERA) == b.get(Calendar.ERA) &&
            a.get(Calendar.YEAR) == b.get(Calendar.YEAR) &&
            a.get(Calendar.DAY_OF_YEAR) == b.get(Calendar.DAY_OF_YEAR)
}

/**
 * Reuses the bridge's `internet_status` network eligibility decision (`NetworkFacts::reason()`
 * in `crates/pathweft-android/src/internet.rs`): validated, not blocked, not captive, not suspended
 * and not roaming. Mobile data and metered Wi-Fi count like any other network (D-121).
 */
internal object DeliveryCheckNetwork {
    fun isEligible(internetStatusResult: JSONObject?): Boolean {
        if (internetStatusResult == null) return false
        val network = internetStatusResult.optJSONObject("network") ?: return false
        return network.optBoolean("known", false) &&
            network.optBoolean("eligible", false) &&
            network.optString("reason", "") == "ok"
    }
}

/** Pauses after failures: 15 min, 1 h, 6 h, then next day (24 h). Reset on 2xx or a fresh deletion. */
internal class DeliveryCheckBackoff {
    private var failures = 0
    private var nextAllowedAtMs = 0L

    @Synchronized fun canRun(nowMs: Long): Boolean = nowMs >= nextAllowedAtMs

    @Synchronized fun nextAllowedAt(): Long = nextAllowedAtMs

    @Synchronized fun failureCount(): Int = failures

    @Synchronized fun onSuccess() {
        failures = 0
        nextAllowedAtMs = 0L
    }

    @Synchronized fun reset() {
        failures = 0
        nextAllowedAtMs = 0L
    }

    @Synchronized fun onFailure(nowMs: Long): Long {
        val index = failures.coerceAtMost(PAUSES_MS.lastIndex)
        val pause = PAUSES_MS[index]
        failures = (failures + 1).coerceAtMost(PAUSES_MS.size)
        nextAllowedAtMs = nowMs + pause
        return pause
    }

    companion object {
        val PAUSES_MS = longArrayOf(
            15L * 60_000L,
            60L * 60_000L,
            6L * 60L * 60_000L,
            24L * 60L * 60_000L,
        )
    }
}

internal enum class DeliveryCheckMethod { PUT, DELETE }

internal data class DeliveryCheckUploadRequest(
    val method: DeliveryCheckMethod,
    val url: String,
    val uploadKey: String,
    val id: String?,
    val body: ByteArray?,
)

internal data class ValidatedDeliveryCheckRequest(
    val url: URL,
    val method: String,
    val headers: Map<String, String>,
    val body: ByteArray?,
)

internal interface DeliveryCheckTransport {
    fun execute(request: DeliveryCheckUploadRequest, appKey: String): Boolean
    fun cancelActive()
}

internal class HttpsDeliveryCheckTransport : DeliveryCheckTransport {
    private val active = AtomicReference<HttpsURLConnection?>(null)

    override fun execute(request: DeliveryCheckUploadRequest, appKey: String): Boolean {
        val validated = validate(request, appKey) ?: return false
        val connection = try {
            (validated.url.openConnection() as? HttpsURLConnection) ?: return false
        } catch (_: Throwable) {
            return false
        }
        active.set(connection)
        return try {
            connection.instanceFollowRedirects = false
            connection.connectTimeout = TIMEOUT_MS
            connection.readTimeout = TIMEOUT_MS
            connection.useCaches = false
            connection.requestMethod = validated.method
            for ((name, value) in validated.headers) {
                connection.setRequestProperty(name, value)
            }
            if (validated.body != null) {
                connection.doOutput = true
                connection.setFixedLengthStreamingMode(validated.body.size)
                connection.outputStream.use { out ->
                    out.write(validated.body)
                    out.flush()
                }
            }
            val code = connection.responseCode
            // Drain/close stream without logging or keeping response content.
            runCatching { (if (code in 200..299) connection.inputStream else connection.errorStream)?.close() }
            code in 200..299
        } catch (_: IOException) {
            false
        } catch (_: Throwable) {
            false
        } finally {
            active.compareAndSet(connection, null)
            runCatching { connection.disconnect() }
        }
    }

    override fun cancelActive() {
        active.getAndSet(null)?.let { conn -> runCatching { conn.disconnect() } }
    }

    companion object {
        const val ALLOWED_HOST = "checks.pathweft.com"
        const val TIMEOUT_MS = 20_000
        const val MAX_BODY_BYTES = 64 * 1024
        private val PATH_PATTERN = Regex("^/v1/[A-Za-z0-9_-]+(?:/[A-Za-z0-9_-]+)?$")

        fun validate(request: DeliveryCheckUploadRequest, appKey: String): ValidatedDeliveryCheckRequest? {
            if (!DeliveryCheckKey.isValid(appKey)) return null
            if (request.uploadKey.isEmpty() || request.uploadKey.any { it !in '\u0021'..'\u007e' }) return null
            val parsed = try {
                URL(request.url)
            } catch (_: Exception) {
                return null
            }
            if (!parsed.protocol.equals("https", ignoreCase = true)) return null
            if (!parsed.host.equals(ALLOWED_HOST, ignoreCase = true)) return null
            if (parsed.port != -1 && parsed.port != 443) return null
            if (parsed.userInfo != null || parsed.query != null || parsed.ref != null) return null
            val path = parsed.path ?: return null
            if (".." in path || !PATH_PATTERN.matches(path)) return null

            val headers = linkedMapOf(
                "Authorization" to "Bearer ${request.uploadKey}",
                "X-Pathweft-App" to appKey,
            )
            when (request.method) {
                DeliveryCheckMethod.PUT -> {
                    val body = request.body ?: return null
                    if (body.size > MAX_BODY_BYTES) return null
                    headers["Content-Type"] = "application/octet-stream"
                    return ValidatedDeliveryCheckRequest(parsed, "PUT", headers, body)
                }
                DeliveryCheckMethod.DELETE -> {
                    if (request.body != null) return null
                    return ValidatedDeliveryCheckRequest(parsed, "DELETE", headers, null)
                }
            }
        }
    }
}

internal interface DeliveryCheckBridge {
    fun isRunning(): Boolean
    fun checkStatus(): JSONObject
    fun checkSet(payload: JSONObject): JSONObject
    fun checkNextUpload(): JSONObject
    fun checkUploaded(id: String?, deletion: Boolean, ok: Boolean): JSONObject
    fun internetStatus(): JSONObject

    /** "Send now" (D-94): the native reply carries only an outcome. Default: not available. */
    fun checkSendNow(): JSONObject = JSONObject().put("ok", false).put("error", "unknown native operation")

    /** "Send a test message now" (D-101): queues a probe to participating people. Default: not available. */
    fun checkTestNow(): JSONObject = JSONObject().put("ok", false).put("error", "unknown native operation")

    /** testing telemetry (D-118): ingest sanitized telemetry payload into the sealed report store. */
    fun checkTelemetry(payload: JSONObject): JSONObject = JSONObject().put("ok", false).put("error", "unknown native operation")
}

/**
 * What one manual "Send now" press ended with, for the one line under the button.
 * [NOT_ON] means Pathweft itself is not running ("Turn Pathweft on first."); [CHECK_OFF]
 * means the delivery check was switched off (or became unavailable) meanwhile, so the page
 * simply shows its normal off state instead of that line.
 */
internal enum class DeliveryCheckSendNowOutcome { SENT, NOTHING_NEW, LIMIT, NO_NETWORK, UPLOAD_FAILED, NOT_ON, CHECK_OFF }

/** How one upload round ended; the scheduled round ignores it, "Send now" maps it to a line. */
internal enum class DeliveryCheckRoundResult { UPLOADED, NO_NETWORK, FAILED, NONE, ABORTED }

private object NodeDeliveryCheckBridge : DeliveryCheckBridge {
    private const val BRIDGE_WAIT_SECONDS = 30L

    private fun askSync(command: String, payload: JSONObject = JSONObject()): JSONObject {
        val latch = CountDownLatch(1)
        val out = AtomicReference<JSONObject>()
        NodeController.checkAsk(command, payload) { reply ->
            out.set(reply)
            latch.countDown()
        }
        if (!latch.await(BRIDGE_WAIT_SECONDS, TimeUnit.SECONDS)) {
            return JSONObject().put("ok", false).put("error", "check:timeout")
        }
        return out.get() ?: JSONObject().put("ok", false).put("error", "check:empty")
    }

    override fun isRunning(): Boolean = NodeController.running

    override fun checkStatus(): JSONObject = askSync("check_status")

    override fun checkSet(payload: JSONObject): JSONObject = askSync("check_set", payload)

    override fun checkNextUpload(): JSONObject = askSync("check_next_upload")

    override fun checkSendNow(): JSONObject = askSync("check_send_now")

    override fun checkTestNow(): JSONObject = askSync("check_test_now")

    override fun checkTelemetry(payload: JSONObject): JSONObject = askSync("check_telemetry", payload)

    override fun checkUploaded(id: String?, deletion: Boolean, ok: Boolean): JSONObject {
        val payload = JSONObject().put("deletion", deletion).put("ok", ok)
        if (id != null) payload.put("id", id)
        return askSync("check_uploaded", payload)
    }

    override fun internetStatus(): JSONObject = askSync("internet_status")
}

internal class DeliveryCheckWorker(
    private val bridgeProvider: () -> DeliveryCheckBridge,
    private val transport: DeliveryCheckTransport = HttpsDeliveryCheckTransport(),
    private val appKeyProvider: () -> String = { DeliveryCheckKey.current() },
    private val nowMs: () -> Long = { System.currentTimeMillis() },
    private val sleeper: (Long) -> Boolean = { ms ->
        try {
            Thread.sleep(ms)
            true
        } catch (_: InterruptedException) {
            Thread.currentThread().interrupt()
            false
        }
    },
    private val executor: ScheduledExecutorService = Executors.newSingleThreadScheduledExecutor { task ->
        Thread(task, "pathweft-delivery-check").apply { isDaemon = true }
    },
) {
    private val backoff = DeliveryCheckBackoff()
    private val generation = AtomicLong(0L)
    private val pendingSwitchOff = AtomicInteger(0)
    private val roundLock = Any()
    @Volatile private var serviceActive = false
    private var scheduled: ScheduledFuture<*>? = null

    @Synchronized fun serviceStarted() {
        serviceActive = true
        if (scheduled == null || scheduled?.isCancelled == true) {
            scheduled = executor.scheduleWithFixedDelay(
                { runRoundSafely(forceFreshDelete = false) },
                INITIAL_DELAY_MS,
                PERIOD_MS,
                TimeUnit.MILLISECONDS,
            )
        }
    }

    @Synchronized fun serviceStopped() {
        serviceActive = false
        generation.incrementAndGet()
        scheduled?.cancel(false)
        scheduled = null
        runCatching { transport.cancelActive() }
    }

    // testing telemetry (D-118): run an upload round immediately when an urgent report is ready.
    fun triggerUrgentUpload() {
        try {
            executor.execute { runRoundSafely(forceFreshDelete = false) }
        } catch (_: Throwable) {
            // Never throw if shutting down.
        }
    }

    fun switchOn(payload: JSONObject, onDone: (DeliveryCheckStatus) -> Unit) {
        try {
            executor.execute {
                val appKey = appKeyProvider()
                val bridge = bridgeProvider()
                val status = try {
                    if (!bridge.isRunning()) {
                        CheckPrefs.saveDeliveryChoice(on = true, deleteResults = false)
                        CheckPrefs.deliveryOfflineStatus(appKey)
                    } else {
                        val reply = bridge.checkSet(payload)
                        val parsed = DeliveryCheckStatus.parse(reply, appKey)
                        if (reply.optBoolean("ok", false)) CheckPrefs.clearDeliveryPending(parsed)
                        parsed
                    }
                } catch (_: Throwable) {
                    DeliveryCheckStatus.UNAVAILABLE
                }
                if (serviceActive) serviceStarted()
                runCatching { onDone(status) }
            }
        } catch (_: Throwable) {
            runCatching { onDone(DeliveryCheckStatus.UNAVAILABLE) }
        }
    }

    /**
     * Cancels any running upload immediately, waits on the single worker thread until it has
     * completely ended, then calls `check_set(on=false, delete_results=...)`. When
     * [deleteResults] is true, resets failure pauses and runs the fresh DELETE immediately.
     * When Pathweft is off, saves the choice locally so it takes effect at the next start.
     */
    fun switchOff(
        payload: JSONObject,
        deleteResults: Boolean,
        afterDelete: Boolean = false,
        onDone: (DeliveryCheckStatus) -> Unit,
    ) {
        val targetGen = generation.incrementAndGet()
        pendingSwitchOff.incrementAndGet()
        // Run socket disconnect off the calling (UI) thread to avoid NetworkOnMainThreadException.
        Thread({ runCatching { transport.cancelActive() } }, "pathweft-check-cancel")
            .apply { isDaemon = true }
            .start()
        try {
            executor.execute {
                val appKey = appKeyProvider()
                val bridge = bridgeProvider()
                var ranOffline = false
                val status = try {
                    if (!bridge.isRunning()) {
                        ranOffline = true
                        CheckPrefs.saveDeliveryChoice(on = false, deleteResults = deleteResults)
                        CheckPrefs.deliveryOfflineStatus(appKey)
                    } else {
                        val reply = bridge.checkSet(payload)
                        val parsed = DeliveryCheckStatus.parse(reply, appKey)
                        if (reply.optBoolean("ok", false)) CheckPrefs.clearDeliveryPending(parsed)
                        parsed
                    }
                } catch (_: Throwable) {
                    DeliveryCheckStatus.UNAVAILABLE
                } finally {
                    pendingSwitchOff.decrementAndGet()
                }
                if (!afterDelete) runCatching { onDone(status) }
                if (!ranOffline && deleteResults && generation.get() == targetGen) {
                    backoff.reset()
                    runRoundLocked(targetGen, forceFreshDelete = true)
                }
                if (afterDelete) runCatching { onDone(status) }
            }
        } catch (_: Throwable) {
            pendingSwitchOff.decrementAndGet()
            runCatching { onDone(DeliveryCheckStatus.UNAVAILABLE) }
        }
    }

    fun runRoundSafely(forceFreshDelete: Boolean = false) {
        try {
            if (!forceFreshDelete && pendingSwitchOff.get() > 0) return
            val gen = generation.get()
            runRoundLocked(gen, forceFreshDelete)
        } catch (_: Throwable) {
            // Never throw out of the worker, and never log ids, keys or addresses.
        }
    }

    /**
     * One upload round. The returned end is the round's real end: [DeliveryCheckRoundResult.UPLOADED]
     * only when at least one report PUT succeeded and nothing was left; a failure, a lost eligible
     * network or an abort after an earlier success (or after only a deletion) is reported as such.
     * The scheduled round ignores the result; what it does (uploads, pauses, reports) is unchanged.
     */
    internal fun runRoundLocked(expectedGen: Long, forceFreshDelete: Boolean): DeliveryCheckRoundResult {
        synchronized(roundLock) {
            try {
                val appKey = appKeyProvider()
                if (!DeliveryCheckKey.isValid(appKey)) return DeliveryCheckRoundResult.ABORTED
                if (forceFreshDelete) backoff.reset()
                if (!backoff.canRun(nowMs())) return DeliveryCheckRoundResult.ABORTED

                val bridge = bridgeProvider()
                if (!bridge.isRunning()) return DeliveryCheckRoundResult.ABORTED
                val status = DeliveryCheckStatus.parse(bridge.checkStatus(), appKey)
                if (!status.on && !status.deletePending) return DeliveryCheckRoundResult.NONE

                var completed = 0
                var putsSucceeded = 0
                while (completed < MAX_REQUESTS_PER_ROUND) {
                    if (generation.get() != expectedGen) return DeliveryCheckRoundResult.ABORTED
                    val netReply = bridge.internetStatus()
                    // A failing or timed-out internet_status is a failed send, not "no connection allowed".
                    if (!netReply.optBoolean("ok", false)) return DeliveryCheckRoundResult.FAILED
                    if (!DeliveryCheckNetwork.isEligible(netReply.optJSONObject("result"))) return DeliveryCheckRoundResult.NO_NETWORK

                    val nextReply = bridge.checkNextUpload()
                    if (!nextReply.optBoolean("ok", false)) return DeliveryCheckRoundResult.FAILED
                    val next = nextReply.optJSONObject("result") ?: return DeliveryCheckRoundResult.FAILED
                    val action = next.optString("action", "none")
                    if (action == "none" || action.isEmpty()) {
                        return if (putsSucceeded > 0) DeliveryCheckRoundResult.UPLOADED else DeliveryCheckRoundResult.NONE
                    }

                    if (completed > 0) {
                        if (!sleeper(BETWEEN_REQUESTS_MS)) return DeliveryCheckRoundResult.ABORTED
                        if (generation.get() != expectedGen) return DeliveryCheckRoundResult.ABORTED
                        val recheckNet = bridge.internetStatus()
                        if (!recheckNet.optBoolean("ok", false)) return DeliveryCheckRoundResult.FAILED
                        if (!DeliveryCheckNetwork.isEligible(recheckNet.optJSONObject("result"))) return DeliveryCheckRoundResult.NO_NETWORK
                    }

                    val request = parseAction(next)
                    if (request == null) {
                        val isDelete = action == "delete"
                        val id = next.optString("id", "").takeIf { it.isNotEmpty() }
                        runCatching { bridge.checkUploaded(id, isDelete, false) }
                        if (generation.get() == expectedGen) backoff.onFailure(nowMs())
                        return DeliveryCheckRoundResult.FAILED
                    }

                    val ok = try {
                        transport.execute(request, appKey)
                    } catch (_: Throwable) {
                        false
                    }
                    val cancelled = generation.get() != expectedGen
                    runCatching {
                        bridge.checkUploaded(request.id, request.method == DeliveryCheckMethod.DELETE, ok)
                    }
                    if (ok) {
                        backoff.onSuccess()
                        completed++
                        if (request.method == DeliveryCheckMethod.PUT) putsSucceeded++
                    } else {
                        if (!cancelled) backoff.onFailure(nowMs())
                        return if (cancelled) DeliveryCheckRoundResult.ABORTED else DeliveryCheckRoundResult.FAILED
                    }
                }
                // The per-round cap ended the round with possibly more left: not "everything uploaded".
                return DeliveryCheckRoundResult.FAILED
            } catch (_: Throwable) {
                // Never throw out of the worker.
                return DeliveryCheckRoundResult.ABORTED
            }
        }
    }

    private val sendNowInFlight = AtomicBoolean(false)
    private val sendNowListenersLock = Any()
    private val sendNowListeners = mutableListOf<(DeliveryCheckSendNowOutcome) -> Unit>()

    fun isSendNowInFlight(): Boolean = sendNowInFlight.get()

    /**
     * Attach to the press already running (a recreated "What is sent" page showing Sending…).
     * Returns false when none runs; the callback then never fires and no second send starts.
     */
    fun addSendNowListener(onDone: (DeliveryCheckSendNowOutcome) -> Unit): Boolean =
        synchronized(sendNowListenersLock) {
            if (!sendNowInFlight.get()) {
                false
            } else {
                sendNowListeners.add(onDone)
                true
            }
        }

    /**
     * "Send now" on the worker's single executor thread: clear the failure pause, ask the node
     * to build a report (`check_send_now`), then run one normal round under the same network
     * rules. The generation is read here, at the press, and passed in: if it changed (or a
     * switch-off is pending) before the queued task starts, nothing is asked of the node at all.
     * Returns false (and does nothing) when a send-now already runs, so a double tap cannot
     * send twice. Callbacks run on the worker thread, after the in-flight flag is cleared.
     */
    fun sendNow(onDone: (DeliveryCheckSendNowOutcome) -> Unit): Boolean {
        val gen = generation.get()
        if (!sendNowInFlight.compareAndSet(false, true)) return false
        synchronized(sendNowListenersLock) { sendNowListeners.add(onDone) }
        try {
            executor.execute {
                val outcome = try {
                    runSendNow(gen)
                } catch (_: Throwable) {
                    DeliveryCheckSendNowOutcome.UPLOAD_FAILED
                }
                // Clear the in-flight flag and take the listeners BEFORE calling them, so a
                // callback that presses again (or a test awaiting it) cannot race the flag.
                val listeners = synchronized(sendNowListenersLock) {
                    sendNowInFlight.set(false)
                    val taken = sendNowListeners.toList()
                    sendNowListeners.clear()
                    taken
                }
                listeners.forEach { listener -> runCatching { listener(outcome) } }
            }
        } catch (_: Throwable) {
            synchronized(sendNowListenersLock) {
                sendNowInFlight.set(false)
                sendNowListeners.clear()
            }
            runCatching { onDone(DeliveryCheckSendNowOutcome.NOT_ON) }
        }
        return true
    }

    private fun DeliveryCheckRoundResult.toSendNowOutcome(): DeliveryCheckSendNowOutcome = when (this) {
        DeliveryCheckRoundResult.UPLOADED -> DeliveryCheckSendNowOutcome.SENT
        DeliveryCheckRoundResult.NO_NETWORK -> DeliveryCheckSendNowOutcome.NO_NETWORK
        else -> DeliveryCheckSendNowOutcome.UPLOAD_FAILED
    }

    private fun runSendNow(gen: Long): DeliveryCheckSendNowOutcome = synchronized(roundLock) {
        // Gave up before asking the node anything: switched off (or stopping) since the press.
        if (generation.get() != gen || pendingSwitchOff.get() > 0) {
            return@synchronized DeliveryCheckSendNowOutcome.CHECK_OFF
        }
        // The press itself clears the failure pause, before anything is asked of the node.
        backoff.reset()
        val appKey = appKeyProvider()
        if (!DeliveryCheckKey.isValid(appKey)) return@synchronized DeliveryCheckSendNowOutcome.CHECK_OFF
        val bridge = bridgeProvider()
        if (!bridge.isRunning()) return@synchronized DeliveryCheckSendNowOutcome.NOT_ON
        val reply = try {
            bridge.checkSendNow()
        } catch (_: Throwable) {
            return@synchronized DeliveryCheckSendNowOutcome.UPLOAD_FAILED
        }
        if (generation.get() != gen) return@synchronized DeliveryCheckSendNowOutcome.CHECK_OFF
        if (!reply.optBoolean("ok", false)) return@synchronized DeliveryCheckSendNowOutcome.UPLOAD_FAILED
        val outcome = reply.optJSONObject("result")?.optString("outcome", "") ?: ""
        when (outcome) {
            "unavailable" -> return@synchronized DeliveryCheckSendNowOutcome.CHECK_OFF
            "made", "waiting", "nothing_new", "limit" -> Unit
            else -> return@synchronized DeliveryCheckSendNowOutcome.UPLOAD_FAILED
        }
        // One normal round, on this thread, so it never runs beside another round.
        val round = runRoundLocked(gen, forceFreshDelete = false)
        if (generation.get() != gen) return@synchronized DeliveryCheckSendNowOutcome.CHECK_OFF
        when (outcome) {
            "nothing_new" -> DeliveryCheckSendNowOutcome.NOTHING_NEW
            "limit" -> DeliveryCheckSendNowOutcome.LIMIT
            "made" -> round.toSendNowOutcome()
            else -> {
                // "waiting", and the round uploaded everything that waited: ask once more, so
                // rows that finished meanwhile are covered by "Sent." too. Once only.
                if (round != DeliveryCheckRoundResult.UPLOADED) {
                    round.toSendNowOutcome()
                } else {
                    val again = try {
                        bridge.checkSendNow()
                    } catch (_: Throwable) {
                        null
                    }
                    if (generation.get() != gen) {
                        DeliveryCheckSendNowOutcome.CHECK_OFF
                    } else if (again == null || !again.optBoolean("ok", false)) {
                        // Everything waiting was uploaded; the re-ask itself failing changes that not.
                        DeliveryCheckSendNowOutcome.SENT
                    } else if (again.optJSONObject("result")?.optString("outcome", "") == "limit") {
                        DeliveryCheckSendNowOutcome.LIMIT
                    } else if (again.optJSONObject("result")?.optString("outcome", "") == "made") {
                        val second = runRoundLocked(gen, forceFreshDelete = false)
                        if (generation.get() != gen) {
                            DeliveryCheckSendNowOutcome.CHECK_OFF
                        } else {
                            second.toSendNowOutcome()
                        }
                    } else {
                        DeliveryCheckSendNowOutcome.SENT
                    }
                }
            }
        }
    }

    internal fun backoffForTest(): DeliveryCheckBackoff = backoff

    companion object {
        const val INITIAL_DELAY_MS = 15_000L
        const val PERIOD_MS = 15L * 60_000L
        const val BETWEEN_REQUESTS_MS = 1_000L
        const val MAX_REQUESTS_PER_ROUND = 9

        internal fun parseAction(next: JSONObject): DeliveryCheckUploadRequest? {
            val action = next.optString("action", "")
            val url = next.optString("url", "")
            val uploadKey = next.optString("upload_key", "")
            if (url.isEmpty() || uploadKey.isEmpty()) return null
            return when (action) {
                "delete" -> DeliveryCheckUploadRequest(
                    method = DeliveryCheckMethod.DELETE,
                    url = url,
                    uploadKey = uploadKey,
                    id = null,
                    body = null,
                )
                "put" -> {
                    val id = next.optString("id", "").takeIf { it.isNotEmpty() } ?: return null
                    val b64 = next.optString("bytes_base64", "")
                    if (b64.isEmpty()) return null
                    val bytes = try {
                        Base64.getDecoder().decode(b64)
                    } catch (_: IllegalArgumentException) {
                        return null
                    }
                    DeliveryCheckUploadRequest(
                        method = DeliveryCheckMethod.PUT,
                        url = url,
                        uploadKey = uploadKey,
                        id = id,
                        body = bytes,
                    )
                }
                else -> null
            }
        }
    }
}

internal object DeliveryCheck {
    /** Test-only bridge override (for JVM and instrumented tests). */
    @Volatile var bridgeForTest: DeliveryCheckBridge? = null
    /** Test-only local contact name lookup override (nodeId -> name, never sent). */
    @Volatile var contactNamesForTest: Map<String, String>? = null

    private val worker = DeliveryCheckWorker(bridgeProvider = { activeBridge() })
    private val ioExecutor = Executors.newSingleThreadExecutor { task ->
        Thread(task, "pathweft-delivery-check-io").apply { isDaemon = true }
    }
    private val testNowInFlight = AtomicBoolean(false)
    private val testNowListenersLock = Any()
    private val testNowListeners = mutableListOf<(DeliveryCheckTestNowReply) -> Unit>()

    fun activeBridge(): DeliveryCheckBridge = bridgeForTest ?: NodeDeliveryCheckBridge

    fun serviceStarted(context: Context? = null) {
        worker.serviceStarted()
        // testing telemetry (D-118): auto-enable once Terms v2 consent is given.
        if (context == null || !Terms.agreed(context)) return
        val app = context.applicationContext
        CheckPrefs.init(app)
        runOnIo {
            val bridge = activeBridge()
            val directBridge = DirectCheck.bridge()
            // E-116: apply any offline DeliveryCheck change first (including a pending delete).
            if (CheckPrefs.isDeliveryPending()) {
                runCatching {
                    CheckPrefs.applyPending(bridge, directBridge) { triggerUrgentUpload() }
                }
            }
            if (TestingTelemetry.required) {
                runCatching {
                    // Re-check consent on the IO thread in case Terms.revoke() ran meanwhile.
                    if (!TestingTelemetry.required || !Terms.agreed(app)) return@runOnIo
                    val appKey = DeliveryCheckKey.current()
                    if (bridge.isRunning() && DeliveryCheckKey.isValid(appKey)) {
                        val status = DeliveryCheckStatus.parse(bridge.checkStatus(), appKey)
                        if (status.available && !status.on) {
                            val reply = bridge.checkSet(buildSetPayload(on = true, deleteResults = false))
                            CheckPrefs.recordDelivery(DeliveryCheckStatus.parse(reply, appKey))
                        } else {
                            CheckPrefs.recordDelivery(status)
                        }
                    }
                    TestingTelemetry.collectExitInfo(app)
                    TestingTelemetry.flushAsync(app, urgent = false)
                }
            }
            // E-116: apply any offline direct-test toggle BEFORE defaultOn() so an offline
            // turn-off is never overwritten by D-122.
            runCatching {
                CheckPrefs.applyPending(bridge, directBridge) { triggerUrgentUpload() }
            }
            // D-122: after the testing data above, which the direct tests need to be on.
            if (Terms.agreed(app) && !CheckPrefs.isDirectPending()) {
                runCatching { DirectCheck.defaultOn() }
            }
        }
    }

    fun triggerUrgentUpload() = worker.triggerUrgentUpload()

    fun serviceStopped() = worker.serviceStopped()

    fun runOnIo(task: () -> Unit) {
        try {
            ioExecutor.execute(task)
        } catch (_: Throwable) {
            // Never throw if shutting down.
        }
    }

    /** Whether a "Send a test message now" press is running across activity recreation. */
    fun isTestNowInFlight(): Boolean = testNowInFlight.get()

    /** Attach to the running test-now press and receive its reply; false when none runs. */
    fun addTestNowListener(onDone: (DeliveryCheckTestNowReply) -> Unit): Boolean =
        synchronized(testNowListenersLock) {
            if (!testNowInFlight.get()) {
                false
            } else {
                testNowListeners.add(onDone)
                true
            }
        }

    /**
     * Calls `check_test_now` on [ioExecutor] (separate from report upload worker so uploads never
     * block a test press). Returns false when a press is already in flight.
     */
    fun testNow(onDone: (DeliveryCheckTestNowReply) -> Unit): Boolean {
        if (!testNowInFlight.compareAndSet(false, true)) return false
        synchronized(testNowListenersLock) { testNowListeners.add(onDone) }
        try {
            ioExecutor.execute {
                val replyJson = try {
                    val bridge = activeBridge()
                    if (!bridge.isRunning()) {
                        JSONObject().put("ok", false).put("error", "node is stopped")
                    } else {
                        bridge.checkTestNow()
                    }
                } catch (_: Throwable) {
                    JSONObject().put("ok", false).put("error", "test_now_failed")
                }
                val parsed = DeliveryCheckTestNowReply.parse(replyJson)
                val listeners = synchronized(testNowListenersLock) {
                    testNowInFlight.set(false)
                    val taken = testNowListeners.toList()
                    testNowListeners.clear()
                    taken
                }
                listeners.forEach { listener -> runCatching { listener(parsed) } }
            }
        } catch (_: Throwable) {
            synchronized(testNowListenersLock) {
                testNowInFlight.set(false)
                testNowListeners.clear()
            }
            runCatching { onDone(DeliveryCheckTestNowReply(ok = false, errorKind = TestNowErrorKind.UNKNOWN)) }
        }
        return true
    }

    fun readStatus(onDone: (DeliveryCheckStatus) -> Unit) {
        val appKey = DeliveryCheckKey.current()
        val testBridge = bridgeForTest
        if (testBridge != null) {
            val status = if (testBridge.isRunning()) {
                if (CheckPrefs.hasPending()) {
                    CheckPrefs.applyPending(testBridge, DirectCheck.bridge()) { triggerUrgentUpload() }
                }
                runCatching {
                    val parsed = DeliveryCheckStatus.parse(testBridge.checkStatus(), appKey)
                    CheckPrefs.recordDelivery(parsed)
                    parsed
                }.getOrDefault(DeliveryCheckStatus.UNAVAILABLE)
            } else {
                CheckPrefs.deliveryOfflineStatus(appKey)
            }
            onDone(status)
            return
        }
        if (!NodeController.running) {
            onDone(CheckPrefs.deliveryOfflineStatus(appKey))
            return
        }
        if (!DeliveryCheckKey.isValid(appKey)) {
            val offline = CheckPrefs.deliveryOfflineStatus(appKey)
            if (!offline.available) {
                onDone(DeliveryCheckStatus.UNAVAILABLE)
                return
            }
        }
        fun askLive() {
            NodeController.checkAsk("check_status") { reply ->
                val parsed = DeliveryCheckStatus.parse(reply, appKey)
                CheckPrefs.recordDelivery(parsed)
                onDone(parsed)
            }
        }
        if (CheckPrefs.hasPending()) {
            runOnIo {
                CheckPrefs.applyPending(activeBridge(), DirectCheck.bridge()) { triggerUrgentUpload() }
                askLive()
            }
        } else {
            askLive()
        }
    }

    fun devicePhoneModel(): String {
        val manufacturer = Build.MANUFACTURER.orEmpty().trim()
        val model = Build.MODEL.orEmpty().trim()
        return when {
            manufacturer.isEmpty() -> model
            model.isEmpty() -> manufacturer
            model.startsWith(manufacturer, ignoreCase = true) -> model
            else -> "$manufacturer $model"
        }
    }

    fun deviceAppVersion(): String = "${BuildConfig.VERSION_NAME} (${BuildConfig.VERSION_CODE})"

    /**
     * The phone as it is now, for the node (E-101): with every start of it, and when the time
     * zone or the clock changes. The node keeps it only while the delivery check is on.
     */
    fun deviceValues(
        nowMs: Long = System.currentTimeMillis(),
        timeZone: TimeZone = TimeZone.getDefault(),
        phoneModel: String = devicePhoneModel(),
        androidVersion: String = Build.VERSION.RELEASE.orEmpty(),
        appVersion: String = deviceAppVersion(),
    ): JSONObject = JSONObject()
        .put("utc_offset_secs", timeZone.getOffset(nowMs) / 1000)
        .put("phone_model", phoneModel)
        .put("android_version", androidVersion)
        .put("app_version", appVersion)

    fun buildSetPayload(
        on: Boolean,
        deleteResults: Boolean = false,
        nowMs: Long = System.currentTimeMillis(),
        timeZone: TimeZone = TimeZone.getDefault(),
        phoneModel: String = devicePhoneModel(),
        androidVersion: String = Build.VERSION.RELEASE.orEmpty(),
        appVersion: String = deviceAppVersion(),
    ): JSONObject = JSONObject()
        .put("on", on)
        .put("utc_offset", timeZone.getOffset(nowMs) / 1000)
        .put("phone_model", phoneModel)
        .put("android_version", androidVersion)
        .put("app_version", appVersion)
        .put("delete_results", deleteResults)

    fun turnOn(onDone: (DeliveryCheckStatus) -> Unit) {
        worker.switchOn(buildSetPayload(on = true, deleteResults = false), onDone)
    }

    fun turnOff(deleteResults: Boolean, onDone: (DeliveryCheckStatus) -> Unit) {
        worker.switchOff(buildSetPayload(on = false, deleteResults = deleteResults), deleteResults, afterDelete = false, onDone = onDone)
    }

    // testing telemetry (D-118): wait until the immediate DELETE round finishes before calling onDone.
    fun turnOffAndDelete(onDone: (DeliveryCheckStatus) -> Unit) {
        worker.switchOff(buildSetPayload(on = false, deleteResults = true), deleteResults = true, afterDelete = true, onDone = onDone)
    }

    /** "Send now" from the "What is sent" page; false when one is already running. */
    fun sendNow(onDone: (DeliveryCheckSendNowOutcome) -> Unit): Boolean = worker.sendNow(onDone)

    /** Whether a "Send now" press is running (a recreated page then shows Sending…). */
    fun isSendNowInFlight(): Boolean = worker.isSendNowInFlight()

    /** Attach to the running press and get its result; false when none runs. */
    fun addSendNowListener(onDone: (DeliveryCheckSendNowOutcome) -> Unit): Boolean =
        worker.addSendNowListener(onDone)

    fun settingsItems(
        status: DeliveryCheckStatus,
        texts: DeliveryCheckTexts?,
        nowMs: Long = System.currentTimeMillis(),
        timeZone: TimeZone = TimeZone.getDefault(),
    ): List<SettingsItem> {
        if (!status.available || texts == null) return emptyList()
        // testing telemetry (D-118): non-toggle row tapping straight to the testing data page.
        if (TestingTelemetry.required) {
            val title = if (texts is ResourceDeliveryCheckTexts) {
                texts.raw(R.string.delivery_check_required_title)
            } else {
                "Testing data (required)"
            }
            val subtitle = if (status.testerDisplay.isNotEmpty()) {
                if (texts is ResourceDeliveryCheckTexts) {
                    texts.raw(R.string.delivery_check_required_on, status.testerDisplay)
                } else {
                    "On for this test version. Test number ${status.testerDisplay}."
                }
            } else {
                if (texts is ResourceDeliveryCheckTexts) {
                    texts.raw(R.string.delivery_check_required_on_no_number)
                } else {
                    "On for this test version."
                }
            }
            return listOf(
                SettingsItem.Link(
                    key = "row:delivery_check_required",
                    target = SettingsTarget.DELIVERY_CHECK_SENT,
                    title = title,
                    text = subtitle,
                    description = "$title. $subtitle",
                ),
            )
        }
        val title = texts.text(DeliveryCheckMsg.TITLE)
        val subtitle = if (!status.on) {
            texts.text(DeliveryCheckMsg.OFF)
        } else {
            val sent = status.lastUploadMs?.let { DeliveryCheckFormat.formatLastSent(it, nowMs, timeZone, texts) }
            when {
                status.testerDisplay.isNotEmpty() && sent != null ->
                    texts.text(DeliveryCheckMsg.ON_LAST_SENT, status.testerDisplay, sent)
                status.testerDisplay.isNotEmpty() ->
                    texts.text(DeliveryCheckMsg.ON_NOT_SENT, status.testerDisplay)
                sent != null ->
                    texts.text(DeliveryCheckMsg.ON_NO_NUMBER_LAST_SENT, sent)
                else ->
                    texts.text(DeliveryCheckMsg.ON_NO_NUMBER_NOT_SENT)
            }
        }
        val items = mutableListOf<SettingsItem>(
            SettingsItem.DeliveryCheckToggle("switch:delivery_check", title, subtitle, status.on)
        )
        if (status.on) {
            val sentTitle = texts.text(DeliveryCheckMsg.WHAT_IS_SENT)
            items += SettingsItem.Link(
                key = "row:delivery_check_sent",
                target = SettingsTarget.DELIVERY_CHECK_SENT,
                title = sentTitle,
                text = null,
                description = sentTitle,
            )
        }
        return items
    }
}

internal object DeliveryCheckDialogs {
    private var openSheet: WeakReference<Dialog>? = null
    private var openScroll: WeakReference<ScrollView>? = null
    private var openColumn: WeakReference<LinearLayout>? = null

    fun dismiss() {
        openSheet?.get()?.let { if (it.isShowing) runCatching { it.dismiss() } }
        openSheet = null
        openScroll = null
        openColumn = null
    }

    fun updateHeight(activity: Activity) {
        val dialog = openSheet?.get() ?: return
        val scrollView = openScroll?.get() ?: return
        val column = openColumn?.get() ?: return
        if (!dialog.isShowing) return
        scrollView.post {
            val spec = View.MeasureSpec.makeMeasureSpec(0, View.MeasureSpec.UNSPECIFIED)
            column.measure(spec, spec)
            val capped = (activity.resources.displayMetrics.heightPixels * 0.85).toInt()
            scrollView.layoutParams = scrollView.layoutParams.apply {
                height = if (column.measuredHeight > capped) capped else WRAP_CONTENT
            }
            dialog.window?.setLayout(MATCH_PARENT, WRAP_CONTENT)
        }
    }

    /** Also used by the iroh trial's question (DirectCheck.kt). */
    fun openBottomSheet(activity: Activity, windowTitle: String, buildInner: (Dialog, Look, LinearLayout) -> Unit, onDismiss: () -> Unit) {
        if (activity.isFinishing || activity.isDestroyed) return
        if (openSheet?.get()?.let { it.isShowing && it.ownerActivity?.isDestroyed == false } == true) return
        val look = Look(activity)
        val dialog = Dialog(activity).apply {
            requestWindowFeature(Window.FEATURE_NO_TITLE)
            setTitle(windowTitle)
        }
        openSheet = WeakReference(dialog)
        dialog.setOwnerActivity(activity)

        val handle = View(activity).apply {
            background = GradientDrawable().apply { cornerRadius = look.dp(2f); setColor(look.none) }
            importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
        }
        val inner = LinearLayout(activity).apply { orientation = LinearLayout.VERTICAL }
        buildInner(dialog, look, inner)

        val column = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER_HORIZONTAL
            setPadding(look.px(20f), look.px(12f), look.px(20f), look.px(20f))
            addView(handle, LinearLayout.LayoutParams(look.px(32f), look.px(4f)).apply { bottomMargin = look.px(14f) })
            addView(inner, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
            background = GradientDrawable().apply {
                shape = GradientDrawable.RECTANGLE
                cornerRadii = floatArrayOf(look.dp(20f), look.dp(20f), look.dp(20f), look.dp(20f), 0f, 0f, 0f, 0f)
                setColor(look.ground)
            }
        }
        val scrollView = ScrollView(activity).apply { addView(column) }
        openScroll = WeakReference(scrollView)
        openColumn = WeakReference(column)
        dialog.setContentView(scrollView)
        dialog.window?.apply {
            setLayout(MATCH_PARENT, WRAP_CONTENT)
            setGravity(Gravity.BOTTOM)
            setBackgroundDrawable(ColorDrawable(0))
            @Suppress("DEPRECATION") addFlags(WindowManager.LayoutParams.FLAG_DIM_BEHIND)
            attributes = attributes.apply { dimAmount = 0.45f }
        }
        dialog.setOnDismissListener {
            if (openSheet?.get() === dialog) {
                openSheet = null
                openScroll = null
                openColumn = null
            }
            onDismiss()
        }
        dialog.show()
        updateHeight(activity)
    }

    fun showTurnOnSheet(activity: Activity, onConfirm: () -> Unit, onDismiss: () -> Unit) {
        val titleText = activity.getString(R.string.delivery_check_on_title)
        openBottomSheet(activity, titleText, { dialog, look, inner ->
            inner.addView(look.label(20f, look.ink, look.semibold).apply {
                id = R.id.delivery_check_sheet_title
                letterSpacing = -0.018f
                text = titleText
                look.heading(this)
            })
            val bodyText = listOf(
                activity.getString(R.string.delivery_check_on_p1),
                activity.getString(R.string.delivery_check_on_p2),
                activity.getString(R.string.delivery_check_on_p3),
            ).joinToString("\n\n")
            inner.addView(look.internetRunning(look.soft).apply {
                id = R.id.delivery_check_sheet_body
                text = bodyText
                setPadding(0, look.px(10f), 0, look.px(6f))
            })
            inner.addView(
                look.internetFilledButton(activity, activity.getString(R.string.delivery_check_turn_on)) {
                    dialog.dismiss()
                    onConfirm()
                }.apply { id = R.id.delivery_check_turn_on },
                LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = look.px(16f) },
            )
            inner.addView(
                look.internetTextButton(activity, activity.getString(R.string.delivery_check_not_now), look.live) {
                    dialog.dismiss()
                }.apply { id = R.id.delivery_check_not_now },
                LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = look.px(4f) },
            )
        }, onDismiss)
    }

    fun showTurnOffSheet(
        activity: Activity,
        initialDeleteChecked: Boolean = true,
        onDeleteCheckedChanged: (Boolean) -> Unit = {},
        onConfirm: (deleteResults: Boolean) -> Unit,
        onDismiss: () -> Unit,
    ) {
        val titleText = activity.getString(R.string.delivery_check_off_title)
        openBottomSheet(activity, titleText, { dialog, look, inner ->
            inner.addView(look.label(20f, look.ink, look.semibold).apply {
                id = R.id.delivery_check_sheet_title
                letterSpacing = -0.018f
                text = titleText
                look.heading(this)
            })
            inner.addView(look.internetRunning(look.soft).apply {
                id = R.id.delivery_check_sheet_body
                setText(R.string.delivery_check_off_body)
                setPadding(0, look.px(10f), 0, look.px(10f))
            })
            val deleteBox = CheckBox(activity).apply {
                id = R.id.delivery_check_delete_box
                setText(R.string.delivery_check_off_delete)
                setTextSize(TypedValue.COMPLEX_UNIT_SP, 15.5f)
                setTextColor(look.ink)
                typeface = look.text
                buttonTintList = ColorStateList.valueOf(look.live)
                minimumHeight = look.px(48f)
                setPadding(look.px(8f), look.px(8f), 0, look.px(8f))
                isChecked = initialDeleteChecked
                setOnCheckedChangeListener { _, checked -> onDeleteCheckedChanged(checked) }
            }
            inner.addView(deleteBox, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
            inner.addView(
                look.internetFilledButton(activity, activity.getString(R.string.delivery_check_turn_off)) {
                    val deleteResults = deleteBox.isChecked
                    dialog.dismiss()
                    onConfirm(deleteResults)
                }.apply { id = R.id.delivery_check_turn_off },
                LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = look.px(16f) },
            )
            inner.addView(
                look.internetTextButton(activity, activity.getString(R.string.delivery_check_cancel), look.live) {
                    dialog.dismiss()
                }.apply { id = R.id.delivery_check_cancel },
                LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = look.px(4f) },
            )
        }, onDismiss)
    }
}

/** Crisp 18 dp Canvas-drawn status badge for non-participating / taking-part state rows. */
private class TestNowStatusIcon(context: Context, private val look: Look) : View(context) {
    private val paint = Paint(Paint.ANTI_ALIAS_FLAG)
    private val checkPath = Path()
    private var state: TestNowPersonState = TestNowPersonState.UNKNOWN

    init {
        importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO
    }

    fun show(next: TestNowPersonState) {
        state = next
        invalidate()
    }

    override fun onMeasure(widthSpec: Int, heightSpec: Int) {
        val size = look.px(18f)
        setMeasuredDimension(size, size)
    }

    override fun onDraw(canvas: Canvas) {
        val cx = width / 2f
        val cy = height / 2f
        val stroke = look.dp(1.6f)
        val r = (minOf(width, height) / 2f) - stroke
        paint.strokeCap = Paint.Cap.ROUND
        paint.strokeJoin = Paint.Join.ROUND
        when (state) {
            TestNowPersonState.TAKING_PART -> {
                paint.style = Paint.Style.FILL
                paint.color = look.live
                canvas.drawCircle(cx, cy, minOf(width, height) / 2f, paint)
                paint.style = Paint.Style.STROKE
                paint.strokeWidth = look.dp(2f)
                paint.color = look.onLive
                checkPath.reset()
                checkPath.moveTo(cx - r * 0.48f, cy + r * 0.04f)
                checkPath.lineTo(cx - r * 0.14f, cy + r * 0.38f)
                checkPath.lineTo(cx + r * 0.50f, cy - r * 0.32f)
                canvas.drawPath(checkPath, paint)
            }
            TestNowPersonState.WAITING_ANSWER -> {
                paint.style = Paint.Style.STROKE
                paint.strokeWidth = stroke
                paint.color = look.soft
                canvas.drawCircle(cx, cy, r, paint)
                paint.style = Paint.Style.FILL
                paint.textAlign = Paint.Align.CENTER
                paint.typeface = look.bold
                paint.textSize = r * 1.45f
                val textY = cy - (paint.descent() + paint.ascent()) / 2f
                canvas.drawText("?", cx, textY, paint)
            }
            TestNowPersonState.WAITING_DELIVERY, TestNowPersonState.WAITING_RETRY -> {
                paint.style = Paint.Style.STROKE
                paint.strokeWidth = stroke
                paint.color = look.soft
                canvas.drawCircle(cx, cy, r, paint)
                canvas.drawLine(cx, cy, cx, cy - r * 0.55f, paint)
                canvas.drawLine(cx, cy, cx + r * 0.42f, cy + r * 0.25f, paint)
            }
            TestNowPersonState.NO_WAY -> {
                paint.style = Paint.Style.STROKE
                paint.strokeWidth = stroke
                paint.color = look.wait
                canvas.drawCircle(cx, cy, r, paint)
                val d = r * 0.68f
                canvas.drawLine(cx - d, cy - d, cx + d, cy + d, paint)
            }
            TestNowPersonState.OFF -> {
                paint.style = Paint.Style.STROKE
                paint.strokeWidth = stroke
                paint.color = look.soft
                canvas.drawCircle(cx, cy, r, paint)
                canvas.drawLine(cx - r * 0.48f, cy, cx + r * 0.48f, cy, paint)
            }
            TestNowPersonState.UNKNOWN -> {
                paint.style = Paint.Style.STROKE
                paint.strokeWidth = stroke
                paint.color = look.soft
                canvas.drawCircle(cx, cy, r, paint)
                paint.style = Paint.Style.FILL
                canvas.drawCircle(cx, cy, look.dp(1.8f), paint)
            }
        }
    }
}

/** Draws a single stepper node circle (done tick, internet tick, failed cross, or pending ring). */
private fun drawStepperNode(
    canvas: Canvas,
    cx: Float,
    cy: Float,
    radius: Float,
    step: TestNowStepUi,
    look: Look,
    paint: Paint,
    path: Path,
) {
    paint.strokeCap = Paint.Cap.ROUND
    paint.strokeJoin = Paint.Join.ROUND
    when (step.state) {
        TestNowStepState.DONE -> {
            val fill = if (step.isInternet) look.sky else look.live
            val tick = if (step.isInternet) look.ground else look.onLive
            paint.style = Paint.Style.FILL
            paint.color = fill
            canvas.drawCircle(cx, cy, radius, paint)
            paint.style = Paint.Style.STROKE
            paint.strokeWidth = look.dp(1.9f)
            paint.color = tick
            path.reset()
            path.moveTo(cx - radius * 0.44f, cy + radius * 0.04f)
            path.lineTo(cx - radius * 0.12f, cy + radius * 0.35f)
            path.lineTo(cx + radius * 0.46f, cy - radius * 0.30f)
            canvas.drawPath(path, paint)
        }
        TestNowStepState.FAILED -> {
            paint.style = Paint.Style.FILL
            paint.color = look.wait
            canvas.drawCircle(cx, cy, radius, paint)
            paint.style = Paint.Style.STROKE
            paint.strokeWidth = look.dp(1.9f)
            paint.color = look.onWait
            val d = radius * 0.36f
            canvas.drawLine(cx - d, cy - d, cx + d, cy + d, paint)
            canvas.drawLine(cx - d, cy + d, cx + d, cy - d, paint)
        }
        TestNowStepState.PENDING -> {
            val stroke = look.dp(1.6f)
            paint.style = Paint.Style.FILL
            paint.color = look.ground
            canvas.drawCircle(cx, cy, radius - stroke / 2f, paint)
            paint.style = Paint.Style.STROKE
            paint.strokeWidth = stroke
            paint.color = look.none
            canvas.drawCircle(cx, cy, radius - stroke / 2f, paint)
        }
    }
}

private fun stepLabelColor(index: Int, step: TestNowStepUi, look: Look): Int = when {
    step.state == TestNowStepState.FAILED -> look.wait
    step.state == TestNowStepState.DONE && step.isInternet -> look.sky
    step.state == TestNowStepState.DONE -> look.ink
    index == 0 -> look.ink
    else -> look.soft
}

/** 3-circle horizontal track with solid/dotted connecting lines for standard screens. */
private class TestNowHorizontalTrack(context: Context, private val look: Look) : View(context) {
    private val paint = Paint(Paint.ANTI_ALIAS_FLAG)
    private val path = Path()
    private val dashEffect = DashPathEffect(floatArrayOf(look.dp(2f), look.dp(4f)), 0f)
    private var steps: List<TestNowStepUi> = emptyList()

    init {
        importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO
    }

    fun show(next: List<TestNowStepUi>) {
        steps = next
        invalidate()
    }

    override fun onMeasure(widthSpec: Int, heightSpec: Int) {
        val w = MeasureSpec.getSize(widthSpec)
        setMeasuredDimension(w, look.px(20f))
    }

    override fun onDraw(canvas: Canvas) {
        if (steps.size < 3) return
        val radius = look.dp(9f)
        val cy = height / 2f
        val rtl = layoutDirection == View.LAYOUT_DIRECTION_RTL
        val x0 = if (rtl) width - radius else radius
        val x1 = width / 2f
        val x2 = if (rtl) radius else width - radius

        val seg0Start = minOf(x0, x1) + radius
        val seg0End = maxOf(x0, x1) - radius
        val seg1Start = minOf(x1, x2) + radius
        val seg1End = maxOf(x1, x2) - radius
        drawSegment(canvas, seg0Start, seg0End, cy, steps[0], steps[1], isSecond = false)
        drawSegment(canvas, seg1Start, seg1End, cy, steps[1], steps[2], isSecond = true)

        drawStepperNode(canvas, x0, cy, radius, steps[0], look, paint, path)
        drawStepperNode(canvas, x1, cy, radius, steps[1], look, paint, path)
        drawStepperNode(canvas, x2, cy, radius, steps[2], look, paint, path)
    }

    private fun drawSegment(
        canvas: Canvas,
        startX: Float,
        endX: Float,
        cy: Float,
        from: TestNowStepUi,
        to: TestNowStepUi,
        isSecond: Boolean,
    ) {
        if (endX <= startX) return
        val solid: Boolean
        val color: Int
        when {
            to.state == TestNowStepState.DONE -> {
                solid = true
                color = if (!isSecond && to.isInternet) look.sky else look.live
            }
            to.state == TestNowStepState.FAILED -> {
                solid = false
                color = look.wait
            }
            isSecond && from.state == TestNowStepState.DONE && from.isInternet -> {
                solid = false
                color = look.sky
            }
            else -> {
                solid = false
                color = look.none
            }
        }
        paint.style = Paint.Style.STROKE
        paint.strokeWidth = look.dp(2f)
        paint.strokeCap = Paint.Cap.ROUND
        paint.color = color
        paint.pathEffect = if (solid) null else dashEffect
        path.reset()
        path.moveTo(startX, cy)
        path.lineTo(endX, cy)
        canvas.drawPath(path, paint)
        paint.pathEffect = null
    }
}

/** Single 20 dp node view for the vertical 3-step layout (font >= 1.5x or width < 340 dp). */
private class TestNowStepNodeView(context: Context, private val look: Look) : View(context) {
    private val paint = Paint(Paint.ANTI_ALIAS_FLAG)
    private val path = Path()
    private var step: TestNowStepUi = TestNowStepUi("", TestNowStepState.PENDING)

    init {
        importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO
    }

    fun show(next: TestNowStepUi) {
        step = next
        invalidate()
    }

    override fun onMeasure(widthSpec: Int, heightSpec: Int) {
        val size = look.px(20f)
        setMeasuredDimension(size, size)
    }

    override fun onDraw(canvas: Canvas) {
        drawStepperNode(canvas, width / 2f, height / 2f, look.dp(9f), step, look, paint, path)
    }
}

/**
 * delivery check (D-94 / D-101): the page "Help test delivery" with Test messages and Results. It asks
 * for the state every second while a test runs, and changes only the views whose content changed, so
 * scroll position and TalkBack focus stay.
 */
internal class DeliveryCheckSentActivity : InternetPage() {
    private val texts by lazy { ResourceDeliveryCheckTexts(resources) }
    private val testNowTexts by lazy { ResourceTestNowTexts(resources) }
    private val handler = Handler(Looper.getMainLooper())
    private val pollRunnable = Runnable { if (active) load() }
    private val cooldownRunnable = Runnable {
        if (!active || isFinishing || isDestroyed) return@Runnable
        lastStatus?.let { renderStatus(it) }
    }

    private class PersonRowHolder(
        var row: DeliveryCheckRowUi,
        val root: View,
        val badgeView: TextView?,
    )

    private var active = false
    private var loading = false
    private var reloadAfterLoad = false
    /** A press found Pathweft off: the page stays, with its "Turn Pathweft on first.", until the node answers again. */
    private var keptForNotOn = false
    private var lastLoadShouldStopPolling = false
    private var names = TestNowNames()
    private var firstLoadFailed = false
    private var generation = 0

    private var lastStatus: DeliveryCheckStatus? = null
    private var lastReportView: DeliveryCheckReportView? = null
    private val rowHolders = LinkedHashMap<String, PersonRowHolder>()
    private var lastStepperHorizontal: Boolean? = null
    private var lastSummaryText: String? = null
    private var lastFeedbackText: String? = null
    private var lastPollIntervalMs = DeliveryCheckTestNowModel.SLOW_POLL_MS

    private var activeRunStartedMs: Long? = null
    private var nextPressMs: Long? = null
    private var testFeedback: String? = null
    private var testingRequest = false
    private var testNowToken = 0

    private var sending = false
    private var sendToken = 0
    private var sendStatusText: String? = null

    private lateinit var unavailableView: TextView
    private lateinit var contentContainer: LinearLayout
    private lateinit var testSection: LinearLayout
    private lateinit var testNowButton: TextView
    private lateinit var testNowEnabledBg: android.graphics.drawable.Drawable
    private lateinit var testNowDisabledBg: android.graphics.drawable.Drawable
    private lateinit var testFeedbackView: TextView
    private lateinit var testSummaryView: TextView
    private lateinit var testEmptyView: TextView
    private lateinit var peopleList: LinearLayout
    // iroh trial (D-97): the "Direct connections" part.
    private var directSection: DirectPageSection? = null
    private lateinit var resultsDivider: View
    private lateinit var resultsHeading: TextView
    private lateinit var reportHeaderView: TextView
    private lateinit var lastSentView: TextView
    private lateinit var reportBodyView: TextView
    private lateinit var legacyParticipantsDivider: View
    private lateinit var participantsView: TextView
    private lateinit var sendButton: TextView
    private lateinit var sendStatusView: TextView
    // testing telemetry (D-118)
    private lateinit var telemetrySection: LinearLayout
    private lateinit var markFeedbackView: TextView

    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        setHeadTitle(if (TestingTelemetry.required) R.string.delivery_check_required_title else R.string.delivery_check_title)
        buildViews()
        restoreState(state)
    }

    private fun buildViews() {
        val hPad = look.px(20f)
        val ruleHeight = 1.coerceAtLeast(look.px(1f))

        unavailableView = look.internetRunning(look.soft).apply {
            setText(R.string.delivery_check_sent_unavailable)
            setPadding(hPad, look.px(16f), hPad, look.px(16f))
            visibility = View.GONE
        }
        column.addView(unavailableView, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))

        contentContainer = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            visibility = View.GONE
        }
        column.addView(contentContainer, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))

        // --- Test messages section (visible when core returns `people`) ---
        testSection = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            visibility = View.GONE
        }
        testSection.addView(
            look.label(20f, look.ink, look.bold).apply {
                id = R.id.delivery_check_test_heading
                letterSpacing = -0.018f
                setText(R.string.delivery_check_test_heading)
                look.heading(this)
                setPadding(hPad, look.px(12f), hPad, look.px(6f))
            },
            LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT),
        )
        testSection.addView(
            look.internetRunning(look.soft, size = 15f).apply {
                id = R.id.delivery_check_test_intro
                setText(R.string.delivery_check_test_intro)
                setPadding(hPad, 0, hPad, look.px(14f))
            },
            LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT),
        )
        testNowEnabledBg = look.internetPressed(look.internetRounded(look.live))
        testNowDisabledBg = look.internetRounded(look.bar)
        testNowButton = look.internetFilledButton(this, getString(R.string.delivery_check_test_now)) {
            onTestNowClicked()
        }.apply {
            id = R.id.delivery_check_test_now
            maxLines = Int.MAX_VALUE
            ellipsize = null
            accessibilityDelegate = object : View.AccessibilityDelegate() {
                override fun onInitializeAccessibilityNodeInfo(
                    host: View,
                    info: android.view.accessibility.AccessibilityNodeInfo,
                ) {
                    super.onInitializeAccessibilityNodeInfo(host, info)
                    info.className = "android.widget.Button"
                }
            }
        }
        setTestNowButtonEnabled(true)
        testSection.addView(
            testNowButton,
            LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply {
                setMargins(hPad, 0, hPad, 0)
            },
        )
        testFeedbackView = look.internetRunning(look.soft, size = 14.5f).apply {
            id = R.id.delivery_check_test_feedback
            accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
            setPadding(hPad, look.px(10f), hPad, 0)
            visibility = View.GONE
        }
        testSection.addView(testFeedbackView, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        testSummaryView = look.label(14.5f, look.ink, look.semibold).apply {
            id = R.id.delivery_check_test_summary
            accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
            setPadding(hPad, look.px(12f), hPad, look.px(10f))
            visibility = View.GONE
        }
        testSection.addView(testSummaryView, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        testEmptyView = look.internetRunning(look.soft, size = 15f).apply {
            id = R.id.delivery_check_test_empty
            setPadding(hPad, look.px(12f), hPad, look.px(8f))
            visibility = View.GONE
        }
        testSection.addView(testEmptyView, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        peopleList = LinearLayout(this).apply {
            id = R.id.delivery_check_people_list
            orientation = LinearLayout.VERTICAL
        }
        testSection.addView(
            peopleList,
            LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply {
                topMargin = look.px(10f)
            },
        )
        contentContainer.addView(testSection, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))

        // iroh trial (D-97)
        if (DirectTrial.shown) {
            directSection = DirectPageSection(this, look).also {
                contentContainer.addView(it.view, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
            }
        }

        // --- Results section ---
        resultsDivider = look.internetRule(this).apply { visibility = View.GONE }
        contentContainer.addView(resultsDivider, LinearLayout.LayoutParams(MATCH_PARENT, ruleHeight))
        resultsHeading = look.label(20f, look.ink, look.bold).apply {
            id = R.id.delivery_check_results_heading
            letterSpacing = -0.018f
            setText(R.string.delivery_check_results_heading)
            look.heading(this)
            setPadding(hPad, look.px(18f), hPad, look.px(6f))
            visibility = View.GONE
        }
        contentContainer.addView(resultsHeading, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))

        reportHeaderView = look.internetRunning(look.soft, size = 14.5f, font = look.medium).apply {
            id = R.id.delivery_check_sent_header
            setPadding(hPad, look.px(12f), hPad, look.px(10f))
            visibility = View.GONE
        }
        contentContainer.addView(reportHeaderView, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        lastSentView = look.internetRunning(look.soft, size = 14.5f).apply {
            setPadding(hPad, 0, hPad, look.px(12f))
            visibility = View.GONE
        }
        contentContainer.addView(lastSentView, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        contentContainer.addView(look.internetRule(this), LinearLayout.LayoutParams(MATCH_PARENT, ruleHeight))
        reportBodyView = look.internetRunning(look.ink).apply {
            id = R.id.delivery_check_sent_body
            setPadding(hPad, look.px(16f), hPad, look.px(16f))
        }
        contentContainer.addView(reportBodyView, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))

        legacyParticipantsDivider = look.internetRule(this)
        contentContainer.addView(legacyParticipantsDivider, LinearLayout.LayoutParams(MATCH_PARENT, ruleHeight))
        participantsView = look.internetRunning(look.soft).apply {
            id = R.id.delivery_check_sent_participants
            setPadding(hPad, look.px(16f), hPad, look.px(16f))
        }
        contentContainer.addView(participantsView, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))

        sendButton = look.internetFilledButton(this, getString(R.string.delivery_check_send_now)) {
            onSendNowClicked()
        }.apply {
            id = R.id.delivery_check_send_now
        }
        contentContainer.addView(
            sendButton,
            LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply {
                setMargins(hPad, look.px(4f), hPad, 0)
            },
        )
        sendStatusView = look.internetRunning(look.ink).apply {
            id = R.id.delivery_check_send_status
            accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
        }
        contentContainer.addView(sendStatusView, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))

        // testing telemetry (D-118): summary, 5 fixed problem-mark buttons, and Delete & close.
        telemetrySection = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            visibility = if (TestingTelemetry.required) View.VISIBLE else View.GONE
        }
        telemetrySection.addView(
            look.internetRule(this),
            LinearLayout.LayoutParams(MATCH_PARENT, ruleHeight).apply { topMargin = look.px(12f) },
        )
        telemetrySection.addView(
            look.label(20f, look.ink, look.bold).apply {
                id = R.id.delivery_check_telemetry_heading
                letterSpacing = -0.018f
                setText(R.string.delivery_check_telemetry_heading)
                look.heading(this)
                setPadding(hPad, look.px(18f), hPad, look.px(6f))
            },
            LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT),
        )
        telemetrySection.addView(
            look.internetRunning(look.soft, size = 14.5f).apply {
                id = R.id.delivery_check_telemetry_summary
                setText(R.string.delivery_check_telemetry_summary)
                setPadding(hPad, 0, hPad, look.px(12f))
            },
            LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT),
        )
        telemetrySection.addView(
            look.label(18f, look.ink, look.semibold).apply {
                id = R.id.delivery_check_marks_heading
                setText(R.string.delivery_check_marks_heading)
                look.heading(this)
                setPadding(hPad, look.px(6f), hPad, look.px(4f))
            },
            LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT),
        )
        telemetrySection.addView(
            look.internetRunning(look.soft, size = 14f).apply {
                setText(R.string.delivery_check_marks_intro)
                setPadding(hPad, 0, hPad, look.px(8f))
            },
            LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT),
        )
        val markButtons = listOf(
            Triple("message_stuck", R.id.delivery_check_mark_message_stuck, R.string.delivery_check_mark_message_stuck),
            Triple("bluetooth_dropped", R.id.delivery_check_mark_bluetooth_dropped, R.string.delivery_check_mark_bluetooth_dropped),
            Triple("wifi_internet_issue", R.id.delivery_check_mark_wifi_internet_issue, R.string.delivery_check_mark_wifi_internet_issue),
            Triple("app_froze_slow", R.id.delivery_check_mark_app_froze_slow, R.string.delivery_check_mark_app_froze_slow),
            Triple("battery_killed", R.id.delivery_check_mark_battery_killed, R.string.delivery_check_mark_battery_killed),
        )
        for ((tag, viewId, labelRes) in markButtons) {
            val label = getString(labelRes)
            telemetrySection.addView(
                look.internetTextButton(this, label, look.live) {
                    val saved = TestingTelemetry.markProblem(this, tag)
                    markFeedbackView.visibility = View.VISIBLE
                    markFeedbackView.text = if (saved) {
                        getString(R.string.delivery_check_mark_saved, label)
                    } else {
                        getString(R.string.delivery_check_mark_cooldown)
                    }
                }.apply {
                    id = viewId
                    gravity = Gravity.START or Gravity.CENTER_VERTICAL
                    setPadding(hPad, look.px(10f), hPad, look.px(10f))
                },
                LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT),
            )
        }
        markFeedbackView = look.internetRunning(look.soft, size = 14f).apply {
            id = R.id.delivery_check_mark_feedback
            accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
            setPadding(hPad, look.px(4f), hPad, look.px(10f))
            visibility = View.GONE
        }
        telemetrySection.addView(markFeedbackView, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        telemetrySection.addView(
            look.internetRule(this),
            LinearLayout.LayoutParams(MATCH_PARENT, ruleHeight).apply { topMargin = look.px(8f) },
        )
        telemetrySection.addView(
            look.internetTextButton(this, getString(R.string.delivery_check_delete_close), look.wait) {
                confirmDeleteAndClose()
            }.apply {
                id = R.id.delivery_check_delete_close
                setPadding(hPad, look.px(14f), hPad, look.px(20f))
            },
            LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT),
        )
        contentContainer.addView(telemetrySection, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
    }

    private fun confirmDeleteAndClose() {
        if (isFinishing || isDestroyed) return
        AlertDialog.Builder(this)
            .setTitle(R.string.delivery_check_delete_close_title)
            .setMessage(R.string.delivery_check_delete_close_body)
            .setNegativeButton(R.string.delivery_check_cancel, null)
            .setPositiveButton(R.string.delivery_check_delete_close_confirm) { _, _ ->
                val app = applicationContext
                Terms.revoke(app)
                val done = CountDownLatch(1)
                DeliveryCheck.turnOffAndDelete { done.countDown() }
                DeliveryCheck.runOnIo {
                    runCatching { done.await(8, TimeUnit.SECONDS) }
                    runOnUiThread {
                        runCatching { PathweftService.stopForGood(app) }
                        if (!isFinishing && !isDestroyed) finishAffinity()
                    }
                }
            }.show()
    }

    private fun setTestNowButtonEnabled(enabled: Boolean) {
        testNowButton.isEnabled = enabled
        testNowButton.isClickable = enabled
        testNowButton.alpha = 1f
        testNowButton.setTextColor(if (enabled) look.onLive else look.soft)
        testNowButton.background = if (enabled) testNowEnabledBg else testNowDisabledBg
    }

    override fun onSaveInstanceState(out: Bundle) {
        super.onSaveInstanceState(out)
        activeRunStartedMs?.let { out.putLong(STATE_ACTIVE_RUN_MS, it) }
        nextPressMs?.let { out.putLong(STATE_NEXT_PRESS_MS, it) }
    }

    private fun restoreState(state: Bundle?) {
        if (state == null) return
        if (state.containsKey(STATE_ACTIVE_RUN_MS)) activeRunStartedMs = state.getLong(STATE_ACTIVE_RUN_MS)
        if (state.containsKey(STATE_NEXT_PRESS_MS)) nextPressMs = state.getLong(STATE_NEXT_PRESS_MS)
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        lastStatus?.let { renderStatus(it) }
    }

    override fun onResume() {
        super.onResume()
        active = true
        keptForNotOn = false
        lastLoadShouldStopPolling = false
        // The old names stay on the page until the new lookup succeeds.
        names = names.forNewVisit()
        firstLoadFailed = false
        generation++
        if (DeliveryCheck.isSendNowInFlight()) {
            sending = true
            val candidate = sendToken + 1
            if (registerSendNowListener(candidate)) {
                sendToken = candidate
            } else {
                sending = false
                lastReportView = null
            }
        }
        if (DeliveryCheck.isTestNowInFlight()) {
            testingRequest = true
            val candidate = testNowToken + 1
            if (registerTestNowListener(candidate)) {
                testNowToken = candidate
            } else {
                testingRequest = false
            }
        }
        handler.removeCallbacks(pollRunnable)
        load()
        directSection?.start()
    }

    override fun onPause() {
        directSection?.stop()
        active = false
        loading = false
        reloadAfterLoad = false
        generation++
        handler.removeCallbacks(pollRunnable)
        handler.removeCallbacks(cooldownRunnable)
        super.onPause()
    }

    private fun currentNowMs(): Long =
        (if (BuildConfig.DEBUG) debugNowMs else null) ?: System.currentTimeMillis()

    private fun requestReload() {
        if (!active) return
        if (loading) {
            reloadAfterLoad = true
            return
        }
        handler.removeCallbacks(pollRunnable)
        load()
    }

    private fun finishLoad(seq: Int) {
        if (seq != generation) return
        loading = false
        if (!active || isFinishing || isDestroyed) return
        handler.removeCallbacks(pollRunnable)
        if (reloadAfterLoad) {
            reloadAfterLoad = false
            handler.post(pollRunnable)
        } else if (!lastLoadShouldStopPolling) {
            handler.postDelayed(pollRunnable, lastPollIntervalMs)
        }
    }

    private fun load() {
        if (!active || loading) return
        loading = true
        val seq = generation
        val debugNow = if (BuildConfig.DEBUG) debugNowMs else null
        val appContext = applicationContext
        val knownNames = names

        DeliveryCheck.runOnIo {
            val appKey = DeliveryCheckKey.current()
            val bridge = DeliveryCheck.activeBridge()
            val running = try {
                bridge.isRunning()
            } catch (_: Throwable) {
                false
            }
            if (seq != generation) return@runOnIo
            if (!running) {
                val offline = CheckPrefs.deliveryOfflineStatus(appKey)
                if (offline.available && offline.on) {
                    deliverNetworkOff(seq, offline)
                } else {
                    deliverMissed(seq, TestNowPoll.NODE_STOPPED)
                }
                return@runOnIo
            }

            val reply = try {
                bridge.checkStatus()
            } catch (_: Throwable) {
                null
            }
            if (seq != generation) return@runOnIo
            if (reply == null || !reply.optBoolean("ok", false)) {
                deliverMissed(seq, TestNowPoll.NO_ANSWER)
                return@runOnIo
            }

            val status = DeliveryCheckStatus.parse(reply, appKey)
            if (!status.available || !status.on) {
                deliverMissed(seq, TestNowPoll.CHECK_OFF)
                return@runOnIo
            }

            val stopPolling = !status.hasPeople
            val neededIds = status.contactIds()
            val overrideNames = DeliveryCheck.contactNamesForTest
            if (overrideNames != null) {
                deliverLoaded(seq, status, knownNames.after(overrideNames, neededIds), debugNow, stopPolling)
                return@runOnIo
            }
            if (!knownNames.needsLookup(neededIds)) {
                deliverLoaded(seq, status, knownNames, debugNow, stopPolling)
                return@runOnIo
            }
            // One lookup in a poll at most; a failed one is made again at the next poll.
            fun deliver(found: Map<String, String>?) =
                deliverLoaded(seq, status, knownNames.after(found, neededIds), debugNow, stopPolling)
            try {
                val namesByKey = ContactNames.read(appContext)
                val keys = JSONObject(NodeController.contactSettings()).optJSONArray("contacts") ?: JSONArray()
                if (keys.length() == 0) {
                    deliver(if (neededIds.isEmpty()) emptyMap() else null)
                    return@runOnIo
                }
                NodeController.submit("contact_ids", JSONObject().put("keys", keys)) { nameReply ->
                    val contacts = nameReply.takeIf { it.optBoolean("ok") }?.optJSONObject("result")?.optJSONArray("contacts")
                    deliver(
                        contacts?.let {
                            val result = HashMap<String, String>()
                            for (i in 0 until it.length()) {
                                val entry = it.optJSONObject(i) ?: continue
                                val id = entry.optString("id", "")
                                val name = namesByKey[entry.optString("key", "")]
                                if (id.isNotEmpty() && !name.isNullOrBlank()) result[id] = name
                            }
                            result
                        },
                    )
                }
            } catch (_: Exception) {
                deliver(null)
            }
        }
    }

    /** Pathweft is off while delivery check is saved on: keep the page and explain why actions wait. */
    private fun deliverNetworkOff(seq: Int, offline: DeliveryCheckStatus) {
        runOnUiThread {
            if (seq != generation || isFinishing || isDestroyed) return@runOnUiThread
            lastStatus = null
            lastReportView = null
            rowHolders.clear()
            lastSummaryText = null
            lastFeedbackText = null
            lastPollIntervalMs = DeliveryCheckTestNowModel.SLOW_POLL_MS
            lastLoadShouldStopPolling = false
            unavailableView.visibility = View.GONE
            contentContainer.visibility = View.VISIBLE

            val notOn = texts.text(DeliveryCheckMsg.SEND_NOT_ON)
            testSection.visibility = View.VISIBLE
            resultsDivider.visibility = View.VISIBLE
            resultsHeading.visibility = View.VISIBLE
            legacyParticipantsDivider.visibility = View.GONE
            participantsView.visibility = View.GONE

            testNowButton.text = testNowTexts.text(TestNowMsg.TEST_NOW)
            setTestNowButtonEnabled(true)
            testFeedback = notOn
            lastFeedbackText = notOn
            testFeedbackView.visibility = View.VISIBLE
            testFeedbackView.text = notOn
            testSummaryView.text = ""
            testSummaryView.visibility = View.GONE
            testEmptyView.visibility = View.GONE
            peopleList.removeAllViews()

            val reportView = DeliveryCheckFormat.formatReport(
                status = offline,
                contactNamesById = emptyMap(),
                appVersion = BuildConfig.VERSION_NAME,
                phoneModel = DeliveryCheck.devicePhoneModel(),
                androidVersion = Build.VERSION.RELEASE.orEmpty(),
                nowMs = currentNowMs(),
                timeZone = TimeZone.getDefault(),
                texts = texts,
            )
            if (reportView.header.isEmpty()) {
                reportHeaderView.visibility = View.GONE
            } else {
                reportHeaderView.text = reportView.header
                reportHeaderView.visibility = View.VISIBLE
            }
            lastSentView.visibility = View.GONE
            reportBodyView.text = notOn
            sendButton.text = getString(if (sending) R.string.delivery_check_sending else R.string.delivery_check_send_now)
            sendButton.isEnabled = !sending
            val line = sendStatusText
            if (line.isNullOrEmpty()) {
                if (sendStatusView.text.isNotEmpty()) sendStatusView.text = ""
                sendStatusView.setPadding(0, 0, 0, 0)
            } else {
                if (sendStatusView.text.toString() != line) sendStatusView.text = line
                sendStatusView.setPadding(look.px(20f), look.px(12f), look.px(20f), look.px(16f))
            }
            finishLoad(seq)
        }
    }

    /** A poll without a status: what stays on the page and whether it goes on is decided in [TestNowPoll]. */
    private fun deliverMissed(seq: Int, poll: TestNowPoll) {
        runOnUiThread {
            if (seq != generation || isFinishing || isDestroyed) return@runOnUiThread
            lastLoadShouldStopPolling = !poll.keepsPolling
            val hasPage = lastStatus != null
            if (poll == TestNowPoll.NODE_STOPPED && keptForNotOn && hasPage) {
                lastPollIntervalMs = DeliveryCheckTestNowModel.SLOW_POLL_MS
            } else if (poll.showsUnavailable(hasPage, firstLoadFailed)) {
                renderUnavailable(poll.keepsRun)
            } else if (!hasPage) {
                lastPollIntervalMs = DeliveryCheckTestNowModel.FAST_POLL_MS
            }
            firstLoadFailed = true
            finishLoad(seq)
        }
    }

    private fun deliverLoaded(
        seq: Int,
        status: DeliveryCheckStatus,
        newNames: TestNowNames,
        debugNowOverride: Long?,
        stopPolling: Boolean,
    ) {
        if (seq != generation) return
        val nowMs = debugNowOverride ?: System.currentTimeMillis()
        runOnUiThread {
            if (seq != generation || isFinishing || isDestroyed) return@runOnUiThread
            lastStatus = status
            names = newNames
            if (keptForNotOn) {
                // Pathweft is on again: what asked to turn it on has been done.
                keptForNotOn = false
                val notOn = texts.text(DeliveryCheckMsg.SEND_NOT_ON)
                if (testFeedback == notOn) testFeedback = null
                if (sendStatusText == notOn) sendStatusText = null
            }
            lastLoadShouldStopPolling = stopPolling
            // "Still on its way" goes when nothing waits any more.
            if (testFeedback == testNowTexts.text(TestNowMsg.TEST_STILL_WAITING) &&
                status.people.none { it.test?.stage?.isInProgress == true }
            ) {
                testFeedback = null
            }
            renderStatus(status, nowMs = nowMs)
            finishLoad(seq)
        }
    }

    private fun renderUnavailable(keepRun: Boolean) {
        lastStatus = null
        lastReportView = null
        rowHolders.clear()
        lastSummaryText = null
        lastFeedbackText = null
        lastPollIntervalMs = DeliveryCheckTestNowModel.SLOW_POLL_MS
        if (!keepRun) {
            activeRunStartedMs = null
            testingRequest = false
            sending = false
        }
        testFeedback = null
        sendStatusText = null
        peopleList.removeAllViews()
        testSummaryView.text = ""
        testSummaryView.visibility = View.GONE
        testFeedbackView.text = ""
        testFeedbackView.visibility = View.GONE
        contentContainer.visibility = View.GONE
        unavailableView.visibility = View.VISIBLE
    }

    private fun renderStatus(
        status: DeliveryCheckStatus,
        nowMs: Long = currentNowMs(),
    ) {
        val namesById = names.shown(status.contactIds(), getString(R.string.network_internet_contact))
        unavailableView.visibility = View.GONE
        contentContainer.visibility = View.VISIBLE

        if (status.hasPeople) {
            val screen = DeliveryCheckTestNowModel.build(
                peopleStatus = DeliveryCheckPeopleStatus(hasPeople = true, people = status.people),
                contactNamesById = namesById,
                nowMs = nowMs,
                timeZone = TimeZone.getDefault(),
                texts = testNowTexts,
                testNowInFlight = testingRequest,
                activeRunStartedMs = activeRunStartedMs,
                nextPressMs = nextPressMs,
            )
            // Clear activeRunStartedMs once the model says the run is over (all arrived or 60s elapsed).
            if (!screen.isTesting && activeRunStartedMs != null) {
                activeRunStartedMs = null
            }
            lastPollIntervalMs = screen.pollIntervalMs
            handler.removeCallbacks(cooldownRunnable)
            val cooldownEnd = nextPressMs
            if (cooldownEnd != null) {
                val remaining = cooldownEnd - nowMs
                if (remaining in 1L..DeliveryCheckTestNowModel.COOLDOWN_MAX_MS) {
                    if (active) handler.postDelayed(cooldownRunnable, remaining)
                } else {
                    nextPressMs = null
                }
            }
            testSection.visibility = View.VISIBLE
            resultsDivider.visibility = View.VISIBLE
            resultsHeading.visibility = View.VISIBLE
            legacyParticipantsDivider.visibility = View.GONE
            participantsView.visibility = View.GONE

            if (testNowButton.text.toString() != screen.buttonText) {
                testNowButton.text = screen.buttonText
            }
            if (testNowButton.isEnabled != screen.buttonEnabled) {
                setTestNowButtonEnabled(screen.buttonEnabled)
            }
            val feedback = testFeedback?.takeIf { it.isNotEmpty() }
            if (feedback != lastFeedbackText) {
                lastFeedbackText = feedback
                if (feedback == null) {
                    testFeedbackView.text = ""
                    testFeedbackView.visibility = View.GONE
                } else {
                    // Make visible before setting text so TalkBack announces the first change.
                    testFeedbackView.visibility = View.VISIBLE
                    testFeedbackView.text = feedback
                }
            }
            if (screen.summary != lastSummaryText) {
                lastSummaryText = screen.summary
                if (screen.summary == null) {
                    testSummaryView.text = ""
                    testSummaryView.visibility = View.GONE
                } else {
                    testSummaryView.visibility = View.VISIBLE
                    testSummaryView.text = screen.summary
                }
            }
            if (screen.emptyNotice == null) {
                testEmptyView.visibility = View.GONE
            } else {
                if (testEmptyView.text.toString() != screen.emptyNotice) {
                    testEmptyView.text = screen.emptyNotice
                }
                testEmptyView.visibility = View.VISIBLE
            }
            val topMargin = if (screen.summary == null && screen.emptyNotice == null) look.px(14f) else 0
            (peopleList.layoutParams as? LinearLayout.LayoutParams)?.let { lp ->
                if (lp.topMargin != topMargin) {
                    lp.topMargin = topMargin
                    peopleList.layoutParams = lp
                }
            }
            val horizontal = isHorizontalStepper()
            updatePeopleRows(screen.rows, horizontal)
            lastStepperHorizontal = horizontal
        } else {
            lastPollIntervalMs = DeliveryCheckTestNowModel.SLOW_POLL_MS
            testSection.visibility = View.GONE
            resultsDivider.visibility = View.GONE
            resultsHeading.visibility = View.GONE
            legacyParticipantsDivider.visibility = View.VISIBLE
            participantsView.visibility = View.VISIBLE
        }

        val reportView = DeliveryCheckFormat.formatReport(
            status = status,
            contactNamesById = namesById,
            appVersion = BuildConfig.VERSION_NAME,
            phoneModel = DeliveryCheck.devicePhoneModel(),
            androidVersion = Build.VERSION.RELEASE.orEmpty(),
            nowMs = nowMs,
            timeZone = TimeZone.getDefault(),
            texts = texts,
        )
        renderReport(reportView)
    }

    private fun renderReport(view: DeliveryCheckReportView) {
        if (view != lastReportView) {
            lastReportView = view
            if (view.header.isEmpty()) {
                reportHeaderView.visibility = View.GONE
            } else {
                reportHeaderView.text = view.header
                reportHeaderView.visibility = View.VISIBLE
            }
            if (view.lastSentLine.isNullOrEmpty()) {
                lastSentView.visibility = View.GONE
            } else {
                lastSentView.text = view.lastSentLine
                lastSentView.visibility = View.VISIBLE
            }
            val bodyParagraphs = mutableListOf(view.sentParagraph)
            view.receivedParagraph?.let { bodyParagraphs += it }
            bodyParagraphs += view.notes
            reportBodyView.text = bodyParagraphs.joinToString("\n\n")
            participantsView.text = view.participantsParagraph
        }
        val desiredSendLabel = getString(if (sending) R.string.delivery_check_sending else R.string.delivery_check_send_now)
        if (sendButton.text.toString() != desiredSendLabel) sendButton.text = desiredSendLabel
        if (sendButton.isEnabled != !sending) sendButton.isEnabled = !sending
        val line = sendStatusText
        if (line.isNullOrEmpty()) {
            if (sendStatusView.text.isNotEmpty()) sendStatusView.text = ""
            sendStatusView.setPadding(0, 0, 0, 0)
        } else {
            if (sendStatusView.text.toString() != line) sendStatusView.text = line
            sendStatusView.setPadding(look.px(20f), look.px(12f), look.px(20f), look.px(16f))
        }
    }

    private fun isHorizontalStepper(): Boolean {
        val cfg = resources.configuration
        return cfg.fontScale < 1.5f && cfg.screenWidthDp >= 340
    }

    private fun updatePeopleRows(rows: List<DeliveryCheckRowUi>, horizontal: Boolean) {
        val idsChanged = rowHolders.size != rows.size || rowHolders.keys.zip(rows).any { (id, row) -> id != row.id }
        if (idsChanged || horizontal != lastStepperHorizontal) {
            peopleList.removeAllViews()
            rowHolders.clear()
            if (rows.isEmpty()) return
            val ruleHeight = 1.coerceAtLeast(look.px(1f))
            for (row in rows) {
                peopleList.addView(
                    look.internetRule(this).apply { importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO },
                    LinearLayout.LayoutParams(MATCH_PARENT, ruleHeight),
                )
                val holder = buildPersonRow(row, horizontal)
                rowHolders[row.id] = holder
                peopleList.addView(holder.root, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
            }
            return
        }
        for (row in rows) {
            val holder = rowHolders.getValue(row.id)
            if (holder.row == row) continue
            if (holder.badgeView != null && holder.row.differsOnlyInBadge(row)) {
                // Only the ticking elapsed badge changed: update it in place so focus stays put.
                holder.badgeView.text = (row as DeliveryCheckRowUi.Progress).badge
                holder.row = row
                continue
            }
            val index = peopleList.indexOfChild(holder.root)
            if (index >= 0) {
                val replacement = buildPersonRow(row, horizontal)
                peopleList.removeViewAt(index)
                peopleList.addView(replacement.root, index, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
                rowHolders[row.id] = replacement
            }
        }
    }

    private fun buildPersonRow(row: DeliveryCheckRowUi, horizontal: Boolean): PersonRowHolder {
        val hPad = look.px(20f)
        val vPad = look.px(14f)
        val isActive = row is DeliveryCheckRowUi.Progress ||
            (row is DeliveryCheckRowUi.State && row.state == TestNowPersonState.TAKING_PART)
        val initial = row.name.trim().firstOrNull()?.uppercaseChar()?.toString() ?: "?"
        val avatarScale = resources.configuration.fontScale.coerceIn(1f, 1.2f)
        val avatarSize = look.px(40f * avatarScale)
        val avatar = TextView(this).apply {
            text = initial
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 16f)
            typeface = look.bold
            includeFontPadding = false
            gravity = Gravity.CENTER
            setTextColor(if (isActive) look.onLive else look.ink)
            background = GradientDrawable().apply {
                shape = GradientDrawable.OVAL
                setColor(if (isActive) look.live else look.line)
            }
            importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
        }

        val right = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO_HIDE_DESCENDANTS
        }
        val topLine = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
        }
        val nameView = look.label(16.5f, look.ink, look.semibold).apply {
            text = row.name
            letterSpacing = -0.014f
            maxLines = 2
            ellipsize = TextUtils.TruncateAt.END
        }
        topLine.addView(nameView, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f))
        var badgeView: TextView? = null

        when (row) {
            is DeliveryCheckRowUi.Progress -> {
                if (row.badge != null) {
                    val badgeColor = when (row.stage) {
                        TestNowStage.ARRIVED -> look.live
                        TestNowStage.AT_RELAY -> look.sky
                        TestNowStage.LEFT -> if (row.isInternet) look.sky else look.ink
                        TestNowStage.NOT_ARRIVED -> look.wait
                        else -> look.soft
                    }
                    badgeView = look.label(
                        size = if (row.stage == TestNowStage.NOT_SENT) 14.5f else 15f,
                        color = badgeColor,
                        font = if (row.stage == TestNowStage.NOT_SENT) look.medium else look.semibold,
                    ).apply {
                        text = row.badge
                        maxLines = 1
                    }
                    topLine.addView(
                        badgeView,
                        LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { marginStart = look.px(8f) },
                    )
                }
                right.addView(topLine, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
                right.addView(
                    if (horizontal) buildHorizontalStepper(row.steps) else buildVerticalStepper(row.steps),
                    LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = look.px(10f) },
                )
                row.note?.let { note ->
                    right.addView(
                        look.internetRunning(look.soft, size = 14f).apply { text = note },
                        LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = look.px(8f) },
                    )
                }
            }
            is DeliveryCheckRowUi.State -> {
                if (row.badge != null) {
                    topLine.addView(
                        look.label(13.5f, look.soft, look.medium).apply {
                            text = row.badge
                            maxLines = 1
                        },
                        LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { marginStart = look.px(8f) },
                    )
                }
                right.addView(topLine, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))

                val titleColor = when (row.state) {
                    TestNowPersonState.TAKING_PART -> look.live
                    TestNowPersonState.NO_WAY -> look.wait
                    else -> look.ink
                }
                val titleRow = LinearLayout(this).apply {
                    orientation = LinearLayout.HORIZONTAL
                    gravity = Gravity.CENTER_VERTICAL
                    addView(
                        TestNowStatusIcon(this@DeliveryCheckSentActivity, look).apply { show(row.state) },
                        LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { marginEnd = look.px(8f) },
                    )
                    addView(
                        look.label(15f, titleColor, look.semibold).apply {
                            text = row.title
                            letterSpacing = -0.01f
                        },
                        LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f),
                    )
                }
                right.addView(
                    titleRow,
                    LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = look.px(5f) },
                )
                row.subtitle?.let { subtitle ->
                    right.addView(
                        look.internetRunning(look.soft, size = 14.5f).apply { text = subtitle },
                        LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = look.px(4f) },
                    )
                }
            }
        }

        val root = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.TOP
            setPadding(hPad, vPad, hPad, vPad)
            addView(avatar, LinearLayout.LayoutParams(avatarSize, avatarSize).apply { marginEnd = look.px(14f) })
            addView(right, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f))
            isFocusable = true
            contentDescription = row.description
        }
        return PersonRowHolder(row, root, badgeView)
    }

    private fun buildHorizontalStepper(steps: List<TestNowStepUi>): View {
        val box = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO_HIDE_DESCENDANTS
        }
        val track = TestNowHorizontalTrack(this, look).apply { show(steps) }
        box.addView(track, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))

        val labels = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
        }
        for (i in 0 until minOf(3, steps.size)) {
            val step = steps[i]
            val align = when (i) {
                0 -> Gravity.START
                1 -> Gravity.CENTER_HORIZONTAL
                else -> Gravity.END
            }
            val color = stepLabelColor(i, step, look)
            val font = when {
                step.state == TestNowStepState.DONE || step.state == TestNowStepState.FAILED || i == 0 -> look.semibold
                else -> look.medium
            }
            val label = look.label(12.5f, color, font).apply {
                text = step.label
                gravity = align
                maxLines = 2
                ellipsize = TextUtils.TruncateAt.END
                setPadding(if (i == 0) 0 else look.px(2f), 0, if (i == 2) 0 else look.px(2f), 0)
            }
            labels.addView(label, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f))
        }
        box.addView(labels, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = look.px(5f) })
        return box
    }

    private fun buildVerticalStepper(steps: List<TestNowStepUi>): View {
        val box = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO_HIDE_DESCENDANTS
        }
        for (i in steps.indices) {
            val step = steps[i]
            val line = LinearLayout(this).apply {
                orientation = LinearLayout.HORIZONTAL
                gravity = Gravity.CENTER_VERTICAL
                addView(
                    TestNowStepNodeView(this@DeliveryCheckSentActivity, look).apply { show(step) },
                    LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { marginEnd = look.px(10f) },
                )
                addView(
                    look.label(
                        size = 15f,
                        color = stepLabelColor(i, step, look),
                        font = if (step.state == TestNowStepState.DONE || step.state == TestNowStepState.FAILED || i == 0) look.semibold else look.medium,
                    ).apply { text = step.label },
                    LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f),
                )
            }
            box.addView(
                line,
                LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply {
                    if (i > 0) topMargin = look.px(7f)
                },
            )
        }
        return box
    }

    private fun testNowCallback(token: Int): (DeliveryCheckTestNowReply) -> Unit {
        val page = WeakReference(this)
        return { reply ->
            val activity = page.get()
            if (activity != null) {
                activity.runOnUiThread {
                    if (activity.isFinishing || activity.isDestroyed || activity.testNowToken != token) return@runOnUiThread
                    activity.handleTestNowFinished(reply)
                }
            }
        }
    }

    private fun registerTestNowListener(token: Int): Boolean =
        DeliveryCheck.addTestNowListener(testNowCallback(token))

    private fun handleTestNowFinished(reply: DeliveryCheckTestNowReply) {
        testingRequest = false
        if (reply.nextPressMs != null) nextPressMs = reply.nextPressMs
        testFeedback = DeliveryCheckTestNowModel.feedbackForReply(reply, testNowTexts)
        if (!reply.ok || (reply.sent.isEmpty() && reply.later.isEmpty())) {
            activeRunStartedMs = null
        }
        if (reply.errorKind == TestNowErrorKind.NOT_ON) keptForNotOn = true
        lastStatus?.let { renderStatus(it) }
        requestReload()
    }

    private fun onTestNowClicked() {
        // keptForNotOn stays through a press: a "stopped" poll already on its way must not take the page.
        if (testingRequest || !testNowButton.isEnabled) return
        testingRequest = true
        val token = ++testNowToken
        activeRunStartedMs = currentNowMs()
        testFeedback = null
        lastFeedbackText = null
        testFeedbackView.text = ""
        testFeedbackView.visibility = View.GONE
        setTestNowButtonEnabled(false)
        testNowButton.text = getString(R.string.delivery_check_testing)
        lastPollIntervalMs = DeliveryCheckTestNowModel.FAST_POLL_MS

        val accepted = DeliveryCheck.testNow(testNowCallback(token))
        if (!accepted) {
            if (DeliveryCheck.isTestNowInFlight() && registerTestNowListener(token)) {
                return
            }
            testingRequest = false
            activeRunStartedMs = null
            lastStatus?.let { renderStatus(it) }
        }
    }

    /** The worker callback for one press/token: weak reference only, so a page that is gone
     * (left, rotated, recreated) is never leaked; the recreated page registers its own. */
    private fun sendNowCallback(token: Int): (DeliveryCheckSendNowOutcome) -> Unit {
        val page = WeakReference(this)
        return { outcome ->
            val activity = page.get()
            if (activity != null) {
                activity.runOnUiThread {
                    if (activity.isFinishing || activity.isDestroyed || activity.sendToken != token) return@runOnUiThread
                    activity.handleSendNowFinished(outcome)
                }
            }
        }
    }

    private fun registerSendNowListener(token: Int): Boolean =
        DeliveryCheck.addSendNowListener(sendNowCallback(token))

    /** On the UI thread: show the outcome line (or the normal off state) and refresh. */
    private fun handleSendNowFinished(outcome: DeliveryCheckSendNowOutcome) {
        sending = false
        when (outcome) {
            DeliveryCheckSendNowOutcome.CHECK_OFF -> {
                sendStatusText = null
                lastReportView = null
                requestReload()
            }
            DeliveryCheckSendNowOutcome.NOT_ON -> {
                keptForNotOn = true
                showSendStatus(texts.text(DeliveryCheckMsg.SEND_NOT_ON))
                requestReload()
            }
            else -> {
                val line = texts.text(
                    when (outcome) {
                        DeliveryCheckSendNowOutcome.SENT -> DeliveryCheckMsg.SEND_SENT
                        DeliveryCheckSendNowOutcome.NOTHING_NEW -> DeliveryCheckMsg.SEND_NOTHING_NEW
                        DeliveryCheckSendNowOutcome.LIMIT -> DeliveryCheckMsg.SEND_LIMIT
                        DeliveryCheckSendNowOutcome.NO_NETWORK -> DeliveryCheckMsg.SEND_NO_NETWORK
                        else -> DeliveryCheckMsg.SEND_FAILED
                    },
                )
                showSendStatus(line)
                requestReload()
            }
        }
    }

    private fun showSendStatus(line: String) {
        sendStatusText = line
        sendButton.isEnabled = true
        sendButton.text = getString(R.string.delivery_check_send_now)
        sendStatusView.text = line
        sendStatusView.setPadding(look.px(20f), look.px(12f), look.px(20f), look.px(16f))
    }

    private fun onSendNowClicked() {
        if (sending) return
        sending = true
        val token = ++sendToken
        sendStatusText = null
        sendButton.isEnabled = false
        sendButton.text = getString(R.string.delivery_check_sending)
        sendStatusView.text = ""
        sendStatusView.setPadding(0, 0, 0, 0)
        val accepted = DeliveryCheck.sendNow(sendNowCallback(token))
        if (!accepted) {
            if (!DeliveryCheck.isSendNowInFlight() || !registerSendNowListener(token)) {
                sending = false
                sendButton.isEnabled = true
                sendButton.text = getString(R.string.delivery_check_send_now)
            }
        }
    }

    companion object {
        private const val STATE_ACTIVE_RUN_MS = "active_run_started_ms"
        private const val STATE_NEXT_PRESS_MS = "next_press_ms"

        /** Debug-only screenshot clock hook; guarded by BuildConfig.DEBUG at every read. */
        @Volatile internal var debugNowMs: Long? = null
    }
}
