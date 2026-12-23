@file:android.annotation.SuppressLint("ViewConstructor")

package org.estudely.pathweft

import android.app.Activity
import android.app.Dialog
import android.content.res.ColorStateList
import android.content.res.Resources
import android.graphics.drawable.ColorDrawable
import android.graphics.drawable.GradientDrawable
import android.os.Build
import android.os.Bundle
import android.util.TypedValue
import android.view.Gravity
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.view.Window
import android.view.WindowManager
import android.widget.CheckBox
import android.widget.LinearLayout
import android.widget.ScrollView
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
) {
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
    DeliveryCheckPlural.RECEIVED_TOTAL to R.plurals.delivery_check_received_total,
    DeliveryCheckPlural.PHONE_EVENTS to R.plurals.delivery_check_phone_events,
)

internal class ResourceDeliveryCheckTexts(private val resources: Resources) : DeliveryCheckTexts {
    override fun text(id: DeliveryCheckMsg, vararg args: Any): String =
        resources.getString(DELIVERY_CHECK_STRINGS.getValue(id), *args)

    override fun plural(id: DeliveryCheckPlural, count: Int, vararg args: Any): String =
        resources.getQuantityString(DELIVERY_CHECK_PLURALS.getValue(id), count, *args)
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
        fallbackApp: String,
        fallbackPhone: String,
        fallbackAndroid: String,
        nowMs: Long,
        timeZone: TimeZone,
        texts: DeliveryCheckTexts,
    ): DeliveryCheckReportView {
        val report = status.lastReport
        val testerDisplay = report?.optString("tester", "")?.takeIf { it.isNotEmpty() }
            ?.let { DeliveryCheckStatus.formatTester(it) }
            ?: status.testerDisplay
        val appRaw = report?.optString("app", "")?.takeIf { it.isNotEmpty() } ?: fallbackApp
        val appDisplay = appRaw.replace(APP_CODE_SUFFIX, "")
        val phone = report?.optString("phone", "")?.takeIf { it.isNotEmpty() } ?: fallbackPhone
        val android = report?.optString("android", "")?.takeIf { it.isNotEmpty() } ?: fallbackAndroid

        val headerParts = mutableListOf<String>()
        if (testerDisplay.isNotEmpty()) headerParts += texts.text(DeliveryCheckMsg.SENT_HEADER_NUMBER, testerDisplay)
        if (appDisplay.isNotEmpty()) headerParts += texts.text(DeliveryCheckMsg.SENT_HEADER_APP, appDisplay)
        if (phone.isNotEmpty()) headerParts += phone
        if (android.isNotEmpty()) headerParts += texts.text(DeliveryCheckMsg.SENT_HEADER_ANDROID, android)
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
        val dayLabel = reportDayLabel(report, sentRows, nowMs, timeZone, texts)

        val sentParagraph = formatSent(sentRows, dayLabel, texts)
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

    private fun formatSent(rows: List<JSONObject>, dayLabel: String, texts: DeliveryCheckTexts): String {
        if (rows.isEmpty()) return texts.text(DeliveryCheckMsg.SENT_NONE, dayLabel)
        val sentences = mutableListOf<String>()
        sentences += texts.plural(DeliveryCheckPlural.SENT_TOTAL, rows.size, rows.size, dayLabel)

        var arrived = 0
        var nearby = 0
        val nearbyDelays = mutableListOf<Long>()
        var internet = 0
        val internetDelays = mutableListOf<Long>()
        var other = 0
        val otherDelays = mutableListOf<Long>()
        var expired = 0
        val expiredReasons = mutableListOf<String>()
        var skipped = 0

        for (row in rows) {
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
                "skipped" -> skipped++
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

        if (skipped > 0) {
            sentences += texts.text(DeliveryCheckMsg.SKIPPED, skipped)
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

    private fun failureText(code: String, texts: DeliveryCheckTexts): String = when (code) {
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
    ): String {
        val dayFormat = SimpleDateFormat("yyyy-MM-dd", Locale.US).apply { this.timeZone = timeZone }
        val today = dayFormat.format(Date(nowMs))
        val yesterday = dayFormat.format(Calendar.getInstance(timeZone).apply {
            timeInMillis = nowMs
            add(Calendar.DAY_OF_YEAR, -1)
        }.time)
        val sentDays = sentRows.mapNotNull { it.optString("day", "").takeIf { d -> d.isNotEmpty() } }.toSet()
        val chosen = if (sentDays.size == 1) sentDays.single() else report.optString("day", "")
        return when {
            chosen.isEmpty() -> texts.text(DeliveryCheckMsg.SENT_DAY_LATEST)
            chosen == today -> texts.text(DeliveryCheckMsg.SENT_DAY_TODAY)
            chosen == yesterday -> texts.text(DeliveryCheckMsg.SENT_DAY_YESTERDAY)
            else -> texts.text(DeliveryCheckMsg.SENT_DAY_ON, chosen)
        }
    }

    private fun formatParticipants(
        takingPart: List<String>,
        notTakingPart: List<String>,
        contactNamesById: Map<String, String>,
        texts: DeliveryCheckTexts,
    ): String {
        fun displayName(id: String): String =
            contactNamesById[id]?.takeIf { it.isNotBlank() } ?: if (id.length > 12) "${id.take(12)}…" else id

        val parts = mutableListOf<String>()
        parts += if (takingPart.isEmpty()) {
            texts.text(DeliveryCheckMsg.TAKING_PART_NONE)
        } else {
            texts.text(DeliveryCheckMsg.TAKING_PART, takingPart.joinToString(", ", transform = ::displayName))
        }
        if (notTakingPart.isNotEmpty()) {
            parts += texts.text(DeliveryCheckMsg.NOT_TAKING_PART, notTakingPart.joinToString(", ", transform = ::displayName))
        }
        return parts.joinToString(" ")
    }

    private fun objects(array: JSONArray?): List<JSONObject> {
        if (array == null) return emptyList()
        return (0 until array.length()).mapNotNull { index ->
            if (array.isNull(index)) null else array.optJSONObject(index)
        }
    }

    private fun sameDay(a: Calendar, b: Calendar): Boolean =
        a.get(Calendar.ERA) == b.get(Calendar.ERA) &&
            a.get(Calendar.YEAR) == b.get(Calendar.YEAR) &&
            a.get(Calendar.DAY_OF_YEAR) == b.get(Calendar.DAY_OF_YEAR)
}

/**
 * Reuses the bridge's `internet_status` network eligibility decision (`NetworkFacts::reason(mobile_data)`
 * in `crates/pathweft-android/src/internet.rs`): validated, not blocked, not captive, not suspended,
 * not roaming, and mobile data or metered Wi-Fi only when "Use mobile data" is on.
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

    fun switchOn(payload: JSONObject, onDone: (DeliveryCheckStatus) -> Unit) {
        try {
            executor.execute {
                val status = try {
                    val reply = bridgeProvider().checkSet(payload)
                    DeliveryCheckStatus.parse(reply, appKeyProvider())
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
     */
    fun switchOff(payload: JSONObject, deleteResults: Boolean, onDone: (DeliveryCheckStatus) -> Unit) {
        val targetGen = generation.incrementAndGet()
        pendingSwitchOff.incrementAndGet()
        // Run socket disconnect off the calling (UI) thread to avoid NetworkOnMainThreadException.
        Thread({ runCatching { transport.cancelActive() } }, "pathweft-check-cancel")
            .apply { isDaemon = true }
            .start()
        try {
            executor.execute {
                val status = try {
                    val reply = bridgeProvider().checkSet(payload)
                    DeliveryCheckStatus.parse(reply, appKeyProvider())
                } catch (_: Throwable) {
                    DeliveryCheckStatus.UNAVAILABLE
                } finally {
                    pendingSwitchOff.decrementAndGet()
                }
                runCatching { onDone(status) }
                if (deleteResults && generation.get() == targetGen) {
                    backoff.reset()
                    runRoundLocked(targetGen, forceFreshDelete = true)
                }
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

    fun activeBridge(): DeliveryCheckBridge = bridgeForTest ?: NodeDeliveryCheckBridge

    fun serviceStarted() = worker.serviceStarted()

    fun serviceStopped() = worker.serviceStopped()

    fun readStatus(onDone: (DeliveryCheckStatus) -> Unit) {
        val appKey = DeliveryCheckKey.current()
        if (!DeliveryCheckKey.isValid(appKey)) {
            onDone(DeliveryCheckStatus.UNAVAILABLE)
            return
        }
        val testBridge = bridgeForTest
        if (testBridge != null) {
            val status = if (testBridge.isRunning()) {
                runCatching { DeliveryCheckStatus.parse(testBridge.checkStatus(), appKey) }
                    .getOrDefault(DeliveryCheckStatus.UNAVAILABLE)
            } else {
                DeliveryCheckStatus.UNAVAILABLE
            }
            onDone(status)
            return
        }
        if (!NodeController.running) {
            onDone(DeliveryCheckStatus.UNAVAILABLE)
            return
        }
        NodeController.checkAsk("check_status") { reply ->
            onDone(DeliveryCheckStatus.parse(reply, appKey))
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
        worker.switchOff(buildSetPayload(on = false, deleteResults = deleteResults), deleteResults, onDone)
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

    private fun openBottomSheet(activity: Activity, windowTitle: String, buildInner: (Dialog, Look, LinearLayout) -> Unit, onDismiss: () -> Unit) {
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

/**
 * delivery check (D-94): "What is sent" page showing the last report in plain words,
 * with contact names resolved locally on this phone only.
 */
internal class DeliveryCheckSentActivity : InternetPage() {
    private val texts by lazy { ResourceDeliveryCheckTexts(resources) }
    private var generation = 0
    private var lastRendered: DeliveryCheckReportView? = null
    private var sending = false
    private var sendToken = 0
    private var sendStatusText: String? = null

    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        setHeadTitle(R.string.delivery_check_what_is_sent)
    }

    override fun onResume() {
        super.onResume()
        generation++
        // A recreated page (rotation, dark mode, font size) rejoins a press still running:
        // it shows Sending… and gets that press's result, without starting a second send.
        if (DeliveryCheck.isSendNowInFlight()) {
            sending = true
            // Raise the token only when registration succeeded: if it failed (the press just
            // finished), a result already posted for the old token must not be dropped, and
            // lastRendered is cleared so load() redraws the (enabled) button.
            val candidate = sendToken + 1
            if (registerSendNowListener(candidate)) {
                sendToken = candidate
            } else {
                sending = false
                lastRendered = null
            }
        }
        load()
    }

    override fun onPause() {
        generation++
        super.onPause()
    }

    private fun load() {
        val seq = generation
        DeliveryCheck.readStatus { status ->
            if (!status.available || !status.on) {
                runOnUiThread {
                    if (seq != generation || isFinishing || isDestroyed) return@runOnUiThread
                    renderUnavailable()
                }
                return@readStatus
            }
            resolveLocalContactNames { namesById ->
                val view = DeliveryCheckFormat.formatReport(
                    status = status,
                    contactNamesById = namesById,
                    fallbackApp = BuildConfig.VERSION_NAME,
                    fallbackPhone = DeliveryCheck.devicePhoneModel(),
                    fallbackAndroid = Build.VERSION.RELEASE.orEmpty(),
                    nowMs = System.currentTimeMillis(),
                    timeZone = TimeZone.getDefault(),
                    texts = texts,
                )
                runOnUiThread {
                    if (seq != generation || isFinishing || isDestroyed) return@runOnUiThread
                    render(view)
                }
            }
        }
    }

    private fun resolveLocalContactNames(done: (Map<String, String>) -> Unit) {
        DeliveryCheck.contactNamesForTest?.let { done(it); return }
        val namesByKey = runCatching { ContactNames.read(this) }.getOrDefault(emptyMap())
        val keys = runCatching {
            JSONObject(NodeController.contactSettings()).optJSONArray("contacts")
        }.getOrNull() ?: JSONArray()
        if (keys.length() == 0) {
            done(emptyMap())
            return
        }
        try {
            NodeController.submit("contact_ids", JSONObject().put("keys", keys)) { reply ->
                val result = HashMap<String, String>()
                if (reply.optBoolean("ok")) {
                    val contacts = reply.optJSONObject("result")?.optJSONArray("contacts") ?: JSONArray()
                    for (i in 0 until contacts.length()) {
                        val entry = contacts.optJSONObject(i) ?: continue
                        val key = entry.optString("key", "")
                        val id = entry.optString("id", "")
                        val name = namesByKey[key]
                        if (id.isNotEmpty() && !name.isNullOrBlank()) {
                            result[id] = name
                        }
                    }
                }
                done(result)
            }
        } catch (_: Exception) {
            done(emptyMap())
        }
    }

    private fun renderUnavailable() {
        lastRendered = null
        sending = false
        sendStatusText = null
        column.removeAllViews()
        column.addView(look.internetRunning(look.soft).apply {
            id = R.id.delivery_check_sent_body
            setText(R.string.delivery_check_sent_unavailable)
            setPadding(look.px(20f), look.px(16f), look.px(20f), look.px(16f))
        })
    }

    private fun render(view: DeliveryCheckReportView) {
        if (view == lastRendered) return
        lastRendered = view
        column.removeAllViews()
        val hPad = look.px(20f)
        if (view.header.isNotEmpty()) {
            column.addView(look.internetRunning(look.soft, size = 14.5f, font = look.medium).apply {
                id = R.id.delivery_check_sent_header
                text = view.header
                setPadding(hPad, look.px(12f), hPad, look.px(10f))
            })
        }
        view.lastSentLine?.let { line ->
            column.addView(look.internetRunning(look.soft, size = 14.5f).apply {
                text = line
                setPadding(hPad, 0, hPad, look.px(12f))
            })
        }
        column.addView(look.internetRule(this), LinearLayout.LayoutParams(MATCH_PARENT, 1.coerceAtLeast(look.px(1f))))
        val bodyParagraphs = mutableListOf(view.sentParagraph)
        view.receivedParagraph?.let { bodyParagraphs += it }
        bodyParagraphs += view.notes
        column.addView(look.internetRunning(look.ink).apply {
            id = R.id.delivery_check_sent_body
            text = bodyParagraphs.joinToString("\n\n")
            setPadding(hPad, look.px(16f), hPad, look.px(16f))
        })
        column.addView(look.internetRule(this), LinearLayout.LayoutParams(MATCH_PARENT, 1.coerceAtLeast(look.px(1f))))
        column.addView(look.internetRunning(look.soft).apply {
            id = R.id.delivery_check_sent_participants
            text = view.participantsParagraph
            setPadding(hPad, look.px(16f), hPad, look.px(16f))
        })
        // "Send now" (D-94): only on this page, which loads only while the switch is on.
        val sendButton = look.internetFilledButton(this, getString(if (sending) R.string.delivery_check_sending else R.string.delivery_check_send_now)) {
            onSendNowClicked()
        }.apply {
            id = R.id.delivery_check_send_now
            isEnabled = !sending
        }
        column.addView(
            sendButton,
            LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply {
                setMargins(hPad, look.px(4f), hPad, 0)
            },
        )
        column.addView(look.internetRunning(look.ink).apply {
            id = R.id.delivery_check_send_status
            accessibilityLiveRegion = android.view.View.ACCESSIBILITY_LIVE_REGION_POLITE
            sendStatusText?.let { line ->
                text = line
                setPadding(hPad, look.px(12f), hPad, look.px(16f))
            }
        })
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
            // The delivery check itself was switched off meanwhile: no line, just the page's
            // normal off state.
            DeliveryCheckSendNowOutcome.CHECK_OFF -> {
                sendStatusText = null
                // Force the redraw: with the view unchanged render() would return early and
                // leave the disabled "Sending…" button standing with no press running.
                lastRendered = null
                load()
            }
            // Pathweft is not on: the line must stay readable, so do not reload the page to
            // its off-or-unavailable state over it.
            DeliveryCheckSendNowOutcome.NOT_ON -> showSendStatus(texts.text(DeliveryCheckMsg.SEND_NOT_ON))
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
                // Refresh the page (new report, last-sent line); the status line survives a
                // rebuild through sendStatusText.
                load()
            }
        }
    }

    private fun showSendStatus(line: String) {
        sendStatusText = line
        findViewById<android.widget.TextView>(R.id.delivery_check_send_now)?.apply {
            isEnabled = true
            text = getString(R.string.delivery_check_send_now)
        }
        findViewById<android.widget.TextView>(R.id.delivery_check_send_status)?.apply {
            text = line
            setPadding(look.px(20f), look.px(12f), look.px(20f), look.px(16f))
        }
    }

    private fun onSendNowClicked() {
        if (sending) return
        sending = true
        val token = ++sendToken
        sendStatusText = null
        findViewById<android.widget.TextView>(R.id.delivery_check_send_now)?.apply {
            isEnabled = false
            text = getString(R.string.delivery_check_sending)
        }
        findViewById<android.widget.TextView>(R.id.delivery_check_send_status)?.apply {
            text = ""
            setPadding(0, 0, 0, 0)
        }
        val accepted = DeliveryCheck.sendNow(sendNowCallback(token))
        if (!accepted) {
            // Another press (from a recreated page) is already running: keep showing Sending…
            // until its result reaches the listener registered in onResume.
            if (!DeliveryCheck.isSendNowInFlight()) {
                sending = false
                findViewById<android.widget.TextView>(R.id.delivery_check_send_now)?.apply {
                    isEnabled = true
                    text = getString(R.string.delivery_check_send_now)
                }
            } else if (!registerSendNowListener(token)) {
                sending = false
                findViewById<android.widget.TextView>(R.id.delivery_check_send_now)?.apply {
                    isEnabled = true
                    text = getString(R.string.delivery_check_send_now)
                }
            }
        }
    }
}
