@file:android.annotation.SuppressLint("ViewConstructor")

package org.estudely.pathweft

import android.app.Activity
import android.content.res.Resources
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.view.Gravity
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.view.accessibility.AccessibilityNodeInfo
import android.widget.LinearLayout
import android.widget.TextView
import org.json.JSONArray
import org.json.JSONObject
import java.text.SimpleDateFormat
import java.util.Calendar
import java.util.Date
import java.util.Locale
import java.util.TimeZone
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicReference

/*
 * iroh trial (D-97), step 4: "Test direct connections" (docs/iroh-trial-design.md section 9,
 * docs/connections-design.md section 3). Everything on screen is here and in
 * res/values/direct_check.xml, with marked hooks elsewhere, so that the trial can be deleted in one
 * change.
 */

/**
 * The one constant of the trial. `false` hides the switch, every text and the page part, and the app
 * asks the core for nothing but turning off a switch an earlier build left on; so no test can start.
 */
internal object DirectTrial {
    const val SHOWN = true

    /** Test-only: tries both values of [SHOWN]. */
    @Volatile var shownForTest: Boolean? = null

    /** Test-only: the phone's API level. */
    @Volatile var apiForTest: Int? = null

    /** Below API 31 the app has no network facts to give, so no test could ever run. */
    val shown: Boolean get() = (shownForTest ?: SHOWN) && (apiForTest ?: Build.VERSION.SDK_INT) >= 31
}

internal data class DirectRun(
    val peer: String,
    val answering: Boolean,
    /** asking, connecting, trying or direct_now. */
    val stage: String,
    val stageSinceMs: Long,
    val readyMs: Long?,
    val connectMs: Long?,
)

internal data class DirectLast(
    val peer: String,
    val answering: Boolean,
    val result: String,
    val atMs: Long,
    val readyMs: Long?,
    val connectMs: Long?,
    val directMs: Long?,
    val rttRelayMs: Long?,
    val rttDirectMs: Long?,
    val droppedBack: Boolean,
)

internal data class DirectSummary(
    val day: String,
    val total: Int,
    val direct: Int,
    val medianDirectMs: Long?,
    val relay: Int,
    val failed: Int,
    val notCounted: Int,
    val noAnswer: Int,
    /** Days before today, counted by the core with the offset it wrote the day with. */
    val ageDays: Long? = null,
)

/** Why "Test now" would start nothing now: `gap`, `peer`, `pair_day` or `phone_day`, about [peers]. */
internal data class DirectLimit(val kind: String, val peers: List<String> = emptyList(), val seconds: Int = 0)

internal data class DirectStatus(
    val available: Boolean = false,
    val on: Boolean = false,
    val state: String = "",
    val reason: String? = null,
    val takingPart: List<String> = emptyList(),
    val run: DirectRun? = null,
    val next: List<String> = emptyList(),
    val last: DirectLast? = null,
    val summary: DirectSummary? = null,
    val limit: DirectLimit? = null,
    /** The contact whose phone last answered that it wants a break from tests. */
    val refusedBy: String? = null,
    val refusedSeconds: Int = 0,
) {
    val running: Boolean get() = run != null || next.isNotEmpty()

    /** The line under the button counts seconds down. */
    val countingDown: Boolean get() = limit?.kind == "gap" || limit?.kind == "peer" || refusedBy != null

    /** Three errors in a row: nothing runs again until Pathweft restarts. */
    val stopped: Boolean get() = state == "error_disabled"

    fun contactIds(): Set<String> =
        (takingPart + next + listOfNotNull(run?.peer, last?.peer, refusedBy) + limit?.peers.orEmpty()).toSet()

    companion object {
        val UNAVAILABLE = DirectStatus()

        /** A bridge reply of `direct_status` or `direct_set`; anything unexpected is not available. */
        fun parse(response: JSONObject?): DirectStatus {
            if (response == null || !response.optBoolean("ok", false)) return UNAVAILABLE
            val result = response.optJSONObject("result") ?: return UNAVAILABLE
            return DirectStatus(
                available = result.optBoolean("available", false),
                on = result.optBoolean("on", false),
                state = result.optString("state", ""),
                reason = result.stringOrNull("reason"),
                limit = result.optJSONObject("limit")?.let { limit ->
                    DirectLimit(limit.optString("kind"), strings(limit.optJSONArray("peers")), limit.optInt("seconds"))
                },
                refusedBy = result.stringOrNull("refused_by"),
                refusedSeconds = result.optInt("refused_seconds"),
                takingPart = strings(result.optJSONArray("taking_part")),
                run = result.optJSONObject("run")?.let { run ->
                    DirectRun(
                        peer = run.optString("peer"),
                        answering = run.optString("role") == "answer",
                        stage = run.optString("stage"),
                        stageSinceMs = run.optLong("stage_since_ms"),
                        readyMs = run.longOrNull("ready_ms"),
                        connectMs = run.longOrNull("connect_ms"),
                    )
                },
                next = strings(result.optJSONArray("next")),
                last = result.optJSONObject("last")?.let { last ->
                    DirectLast(
                        peer = last.optString("peer"),
                        answering = last.optString("role") == "answer",
                        result = last.optString("result"),
                        atMs = last.optLong("at_ms"),
                        readyMs = last.longOrNull("ready_ms"),
                        connectMs = last.longOrNull("connect_ms"),
                        directMs = last.longOrNull("direct_ms"),
                        rttRelayMs = last.longOrNull("rtt_relay_ms"),
                        rttDirectMs = last.longOrNull("rtt_direct_ms"),
                        droppedBack = last.optBoolean("dropped_back"),
                    )
                },
                summary = result.optJSONObject("summary")?.let { day ->
                    DirectSummary(
                        day = day.optString("day"),
                        total = day.optInt("total"),
                        direct = day.optInt("direct"),
                        medianDirectMs = day.longOrNull("direct_median_ms"),
                        relay = day.optInt("relay"),
                        failed = day.optInt("failed"),
                        notCounted = day.optInt("not_counted"),
                        noAnswer = day.optInt("no_answer"),
                        ageDays = day.longOrNull("age_days"),
                    )
                },
            )
        }

        private fun JSONObject.longOrNull(name: String): Long? =
            if (has(name) && !isNull(name)) optLong(name) else null

        private fun JSONObject.stringOrNull(name: String): String? =
            if (has(name) && !isNull(name)) optString(name) else null

        private fun strings(array: JSONArray?): List<String> {
            if (array == null) return emptyList()
            return (0 until array.length()).map { array.optString(it) }.filter { it.isNotEmpty() }
        }
    }
}

internal interface DirectTexts {
    fun text(id: Int, vararg args: Any): String
    fun plural(id: Int, count: Int, vararg args: Any): String
}

internal class ResourceDirectTexts(private val resources: Resources) : DirectTexts {
    override fun text(id: Int, vararg args: Any): String = resources.getString(id, *args)
    override fun plural(id: Int, count: Int, vararg args: Any): String =
        resources.getQuantityString(id, count, *args)
}

internal enum class DirectStepState { DONE, FAILED, NOW, NEXT }

internal data class DirectStep(val text: String, val time: String, val state: DirectStepState)

/** What the picture above the steps shows. */
internal enum class DirectPicture { ASKING, CONNECTING, TRYING, DIRECT_NOW, DIRECT, RELAY, FAILED }

internal data class DirectCard(
    val title: String,
    val person: String,
    val picture: DirectPicture,
    val steps: List<DirectStep>,
)

internal data class DirectPage(
    /** Taking part, or that nobody has turned it on. */
    val taking: String,
    val summary: String?,
    val card: DirectCard?,
    /** "There and back: …" under a finished test. */
    val detail: String?,
    val then: String?,
    /** Why a press would do nothing now, or what the last one ran into. */
    val feedback: String?,
    val buttonEnabled: Boolean,
)

internal object DirectModel {
    /** A finished test stays on the page this long; older ones show in the row and the day's line. */
    const val CARD_MS = 60 * 60 * 1000L

    fun ending(result: String, texts: DirectTexts): String = texts.text(
        when (result) {
            "direct" -> R.string.direct_check_end_direct
            "relay" -> R.string.direct_check_end_relay
            else -> R.string.direct_check_end_failed
        },
    )

    private fun waitingText(status: DirectStatus, texts: DirectTexts): String? {
        if (!status.on || status.state != "waiting") return null
        return texts.text(
            when (status.reason) {
                "internet_chat" -> R.string.direct_check_wait_internet
                "vpn" -> R.string.direct_check_wait_vpn
                "network_off" -> R.string.direct_check_wait_network_off
                else -> R.string.direct_check_wait_connection
            },
        )
    }

    /** The line under "Test direct connections". [lastTime] words a time as "today at 18:20". */
    fun rowText(status: DirectStatus, texts: DirectTexts, lastTime: (Long) -> String): String {
        if (status.stopped) return texts.text(R.string.direct_check_stopped)
        if (!status.on) return texts.text(R.string.direct_check_off)
        waitingText(status, texts)?.let { return it }
        val last = status.last ?: return texts.text(R.string.direct_check_on_none)
        return texts.text(R.string.direct_check_on_last, lastTime(last.atMs), ending(last.result, texts))
    }

    /** "0.6 s", "3 s", "30 s". */
    fun seconds(ms: Long, texts: DirectTexts): String {
        val tenths = (ms + 50) / 100
        val number = when {
            ms >= 10_000 -> ((ms + 500) / 1000).toString()
            tenths % 10 == 0L -> (tenths / 10).toString()
            else -> "${tenths / 10}.${tenths % 10}"
        }
        return texts.text(R.string.direct_check_seconds, number)
    }

    fun summary(day: DirectSummary, nowMs: Long, timeZone: TimeZone, texts: DirectTexts): String {
        val format = SimpleDateFormat("yyyy-MM-dd", Locale.US).apply { this.timeZone = timeZone }
        val today = format.format(Date(nowMs))
        val yesterday = Calendar.getInstance(timeZone).run {
            timeInMillis = nowMs
            add(Calendar.DAY_OF_YEAR, -1)
            format.format(time)
        }
        val word = when {
            day.ageDays == 0L || day.ageDays == null && day.day == today -> texts.text(R.string.direct_check_day_today)
            day.ageDays == 1L || day.ageDays == null && day.day == yesterday ->
                texts.text(R.string.direct_check_day_yesterday)
            else -> {
                val shown = SimpleDateFormat("d MMM", Locale.ENGLISH).apply { this.timeZone = timeZone }
                val date = runCatching { format.parse(day.day) }.getOrNull()
                texts.text(R.string.direct_check_day_on, date?.let { shown.format(it) } ?: day.day)
            }
        }
        val parts = mutableListOf<String>()
        if (day.direct > 0) {
            parts += day.medianDirectMs
                ?.let { texts.text(R.string.direct_check_n_direct_median, day.direct, seconds(it, texts)) }
                ?: texts.text(R.string.direct_check_n_direct, day.direct)
        }
        if (day.relay > 0) parts += texts.text(R.string.direct_check_n_relay, day.relay)
        if (day.failed > 0) parts += texts.text(R.string.direct_check_n_failed, day.failed)
        if (day.notCounted > 0) {
            val reason = if (day.noAnswer == day.notCounted) R.string.direct_check_n_not_counted_answer
            else R.string.direct_check_n_not_counted
            parts += texts.text(reason, day.notCounted)
        }
        val tests = texts.plural(R.plurals.direct_check_tests, day.total, day.total, word)
        return if (parts.isEmpty()) tests else tests + " " + parts.joinToString(", ") + "."
    }

    fun page(
        status: DirectStatus,
        name: (String) -> String,
        nowMs: Long,
        timeZone: TimeZone,
        texts: DirectTexts,
        testing: Boolean,
    ): DirectPage {
        val taking = if (status.takingPart.isEmpty()) {
            texts.text(R.string.direct_check_nobody)
        } else {
            texts.text(R.string.direct_check_taking_part, status.takingPart.joinToString(", ") { name(it) })
        }
        val run = status.run
        val last = status.last?.takeIf { run == null && nowMs - it.atMs in 0..CARD_MS }
        val card = when {
            run != null -> running(run, name(run.peer), nowMs, texts)
            last != null -> finished(last, name(last.peer), texts)
            else -> null
        }
        val then = status.next.takeIf { run != null && it.isNotEmpty() }
            ?.let { ids -> texts.text(R.string.direct_check_then, ids.joinToString(", ") { name(it) }) }
        val waiting = waitingText(status, texts)
        val feedback = if (status.stopped) {
            texts.text(R.string.direct_check_stopped)
        } else {
            waiting ?: if (status.running) null else limitText(status, name, texts)
        }
        return DirectPage(
            taking = taking,
            summary = status.summary?.takeIf { it.total > 0 }?.let { summary(it, nowMs, timeZone, texts) },
            card = card,
            detail = last?.let { detail(it, texts) },
            then = then,
            feedback = feedback,
            buttonEnabled = !testing && !status.stopped && !status.running && waiting == null &&
                status.limit == null && status.takingPart.isNotEmpty(),
        )
    }

    /** Why the button is off; with it on, a contact whose phone asked for a break. */
    private fun limitText(status: DirectStatus, name: (String) -> String, texts: DirectTexts): String? {
        val limit = status.limit
        val people = limit?.peers.orEmpty().joinToString(", ") { name(it) }
        fun pause(person: String, seconds: Int) =
            texts.plural(R.plurals.direct_check_limit_peer, seconds, person, seconds)
        return when {
            limit?.kind == "phone_day" -> texts.text(R.string.direct_check_limit_phone)
            limit?.kind == "pair_day" -> texts.text(R.string.direct_check_limit_pair, people)
            limit?.kind == "peer" -> pause(people, limit.seconds)
            limit?.kind == "gap" -> texts.plural(R.plurals.direct_check_limit_gap, limit.seconds, people, limit.seconds)
            status.refusedBy != null -> pause(name(status.refusedBy), status.refusedSeconds)
            else -> null
        }
    }

    private fun running(run: DirectRun, person: String, nowMs: Long, texts: DirectTexts): DirectCard {
        val since = texts.text(
            R.string.direct_check_seconds_running,
            ((nowMs - run.stageSinceMs).coerceAtLeast(0) / 1000).toInt(),
        )
        fun step(id: Int, state: DirectStepState, time: String = "", vararg args: Any) =
            DirectStep(texts.text(id, *args), time, state)
        val connected = run.stage == "trying" || run.stage == "direct_now"
        val first = when {
            run.stage == "asking" -> step(
                if (run.answering) R.string.direct_check_getting_ready else R.string.direct_check_asking,
                DirectStepState.NOW, since, person,
            )
            else -> step(
                if (run.answering) R.string.direct_check_getting_ready else R.string.direct_check_is_ready,
                DirectStepState.DONE, run.readyMs?.let { seconds(it, texts) }.orEmpty(), person,
            )
        }
        val finding = when {
            connected -> step(R.string.direct_check_found, DirectStepState.DONE, run.connectMs?.let { seconds(it, texts) }.orEmpty())
            run.stage == "connecting" -> step(R.string.direct_check_finding, DirectStepState.NOW, since)
            else -> step(R.string.direct_check_finding, DirectStepState.NEXT)
        }
        val trying = if (connected) step(R.string.direct_check_trying, DirectStepState.NOW, since)
        else step(R.string.direct_check_try, DirectStepState.NEXT)
        val picture = when (run.stage) {
            "asking" -> DirectPicture.ASKING
            "trying" -> DirectPicture.TRYING
            "direct_now" -> DirectPicture.DIRECT_NOW
            else -> DirectPicture.CONNECTING
        }
        return DirectCard(
            texts.text(R.string.direct_check_testing, person), person, picture,
            listOf(first, finding, trying, step(R.string.direct_check_result, DirectStepState.NEXT)),
        )
    }

    private fun finished(last: DirectLast, person: String, texts: DirectTexts): DirectCard {
        fun done(id: Int, ms: Long?, vararg args: Any) =
            DirectStep(texts.text(id, *args), ms?.let { seconds(it, texts) }.orEmpty(), DirectStepState.DONE)
        fun failed(id: Int, time: String = "", vararg args: Any) =
            DirectStep(texts.text(id, *args), time, DirectStepState.FAILED)
        val steps = mutableListOf<DirectStep>()
        if (last.result == "no_answer") {
            steps += failed(R.string.direct_check_no_answer, "", person)
        } else {
            if (last.answering) {
                if (last.readyMs != null) steps += done(R.string.direct_check_getting_ready, last.readyMs, person)
            } else if (last.readyMs != null) {
                steps += done(R.string.direct_check_was_ready, last.readyMs, person)
            }
            if (last.connectMs != null) steps += done(R.string.direct_check_found, last.connectMs)
            when {
                last.result == "direct" -> steps += done(R.string.direct_check_still_direct, last.directMs)
                // What ended the run comes before what happened during it.
                last.result == "slept" -> steps += failed(R.string.direct_check_slept)
                last.result == "network_changed" -> steps += failed(R.string.direct_check_network_changed)
                last.result == "relay_down" -> steps += failed(R.string.direct_check_relay_down)
                last.result == "declined" -> steps += failed(R.string.direct_check_declined, "", person)
                last.result == "stopped" -> steps += failed(R.string.direct_check_test_stopped)
                last.droppedBack -> steps += failed(R.string.direct_check_dropped_back)
                // Only when this phone saw no direct way either.
                last.result == "relay" && last.directMs == null ->
                    steps += failed(R.string.direct_check_no_direct, seconds(30_000, texts))
            }
        }
        val (title, word, picture) = when (last.result) {
            "direct" -> Triple(R.string.direct_check_title_direct, R.string.direct_check_result_direct, DirectPicture.DIRECT)
            "relay" -> Triple(R.string.direct_check_title_relay, R.string.direct_check_result_relay, DirectPicture.RELAY)
            else -> Triple(R.string.direct_check_title_failed, R.string.direct_check_result_failed, DirectPicture.FAILED)
        }
        steps += DirectStep(
            texts.text(R.string.direct_check_result), texts.text(word),
            if (picture == DirectPicture.FAILED) DirectStepState.FAILED else DirectStepState.DONE,
        )
        return DirectCard(texts.text(title, person), person, picture, steps)
    }

    private fun detail(last: DirectLast, texts: DirectTexts): String? {
        val relay = last.rttRelayMs
        return when (last.result) {
            "direct" -> last.rttDirectMs?.let { direct ->
                relay?.let { texts.text(R.string.direct_check_there_both, direct.toInt(), it.toInt()) }
            }
            "relay" -> listOfNotNull(
                texts.text(R.string.direct_check_useful),
                relay?.let { texts.text(R.string.direct_check_there_relay, it.toInt()) },
            ).joinToString(" ")
            else -> null
        }
    }
}

/**
 * How often the owner has changed one of the two switches on a screen. A read that began before
 * the latest change can still hold the old state and must not be shown.
 */
internal class OwnerChanges {
    @Volatile private var count = 0
    fun changed() {
        count++
    }

    /** True once the owner has changed something after this call. */
    fun watch(): () -> Boolean {
        val began = count
        return { count != began }
    }
}

/** What the switch and the page ask of the core; replaced in tests. */
internal interface DirectBridge {
    fun isRunning(): Boolean
    fun status(): JSONObject
    fun set(on: Boolean): JSONObject
    fun testNow(): JSONObject
    /** D-122: turns the switch on for a person who never chose. */
    fun defaultOn(): JSONObject = JSONObject().put("ok", false)
}

private object NodeDirectBridge : DirectBridge {
    private fun ask(command: String, payload: JSONObject = JSONObject()): JSONObject {
        val latch = CountDownLatch(1)
        val out = AtomicReference<JSONObject>()
        NodeController.checkAsk(command, payload) { reply ->
            out.set(reply)
            latch.countDown()
        }
        latch.await(30, TimeUnit.SECONDS)
        return out.get() ?: JSONObject().put("ok", false)
    }

    override fun isRunning(): Boolean = NodeController.running
    override fun status(): JSONObject = ask("direct_status")
    override fun set(on: Boolean): JSONObject = ask("direct_set", JSONObject().put("on", on))
    override fun testNow(): JSONObject = ask("direct_test_now")
    override fun defaultOn(): JSONObject = ask("direct_default_on")
}

internal object DirectCheck {
    @Volatile var bridgeForTest: DirectBridge? = null

    /** Debug-only screenshot clock; read only when [BuildConfig.DEBUG]. */
    @Volatile var debugNowMs: Long? = null

    fun now(): Long = (if (BuildConfig.DEBUG) debugNowMs else null) ?: System.currentTimeMillis()

    fun bridge(): DirectBridge = bridgeForTest ?: NodeDirectBridge

    /** Blocking; call off the main thread. Asks nothing while the trial is hidden or Pathweft is off. */
    fun statusNow(): DirectStatus {
        if (!DirectTrial.shown) return DirectStatus.UNAVAILABLE
        val bridge = bridge()
        if (!bridge.isRunning()) return CheckPrefs.directOfflineStatus(deliveryOn = true)
        if (CheckPrefs.isDirectPending()) {
            CheckPrefs.applyPending(DeliveryCheck.activeBridge(), bridge)
        }
        return runCatching {
            val parsed = DirectStatus.parse(bridge.status())
            CheckPrefs.recordDirect(parsed)
            parsed
        }.getOrDefault(DirectStatus.UNAVAILABLE)
    }

    /**
     * The first switch's status, then the trial's while that switch is on. The first is answered on
     * the node's only worker, which the second asks and waits for, so it is read on another thread.
     */
    fun readBoth(
        changes: OwnerChanges,
        readDelivery: ((DeliveryCheckStatus) -> Unit) -> Unit,
        /** `outdated` is asked when the answer is applied: true means drop it. */
        onDone: (DeliveryCheckStatus, DirectStatus, outdated: () -> Boolean) -> Unit,
    ) {
        val outdated = changes.watch()
        readDelivery { delivery ->
            DeliveryCheck.runOnIo {
                onDone(delivery, if (delivery.on) statusNow() else DirectStatus.UNAVAILABLE, outdated)
            }
        }
    }

    /** The new status, or what it still is when the core refused. Saved locally when Pathweft is off. */
    fun set(on: Boolean, onDone: (DirectStatus) -> Unit) = DeliveryCheck.runOnIo {
        if (!DirectTrial.shown) {
            onDone(DirectStatus.UNAVAILABLE)
        } else {
            val bridge = bridge()
            if (!bridge.isRunning()) {
                CheckPrefs.saveDirectChoice(on)
                onDone(CheckPrefs.directOfflineStatus(deliveryOn = true))
            } else {
                val reply = runCatching { bridge.set(on) }.getOrNull()
                if (reply?.optBoolean("ok") == true) {
                    val parsed = DirectStatus.parse(reply)
                    CheckPrefs.clearDirectPending(parsed.on)
                    onDone(parsed)
                } else if (!bridge.isRunning()) {
                    CheckPrefs.saveDirectChoice(on)
                    onDone(CheckPrefs.directOfflineStatus(deliveryOn = true))
                } else {
                    onDone(statusNow())
                }
            }
        }
    }

    /** The outcome word of `direct_test_now`, empty when it could not be asked. */
    fun testNow(onDone: (String) -> Unit) = DeliveryCheck.runOnIo {
        val reply = if (DirectTrial.shown) runCatching { bridge().testNow() }.getOrNull() else null
        onDone(reply?.optJSONObject("result")?.optString("outcome").orEmpty())
    }

    /** D-122: on by itself, once. The core keeps an off that the person chose. Blocking; call off the main thread. */
    fun defaultOn() {
        if (!DirectTrial.shown || CheckPrefs.isDirectPending()) return
        val bridge = bridge()
        if (bridge.isRunning()) {
            val reply = runCatching { bridge.defaultOn() }.getOrNull()
            if (reply?.optBoolean("ok") == true) {
                CheckPrefs.recordDirect(DirectStatus.parse(reply))
            }
        }
    }

    /** A build that hides the trial turns off what an earlier one left on. */
    fun serviceStarted(waitMs: Long = 2_000) {
        if (DirectTrial.shown) return
        Thread({
            // The core may refuse while many requests wait: asked again, a few times.
            for (attempt in 1..5) {
                val off = runCatching { bridge().set(false) }.getOrNull()?.optBoolean("ok") == true
                if (off) break
                Thread.sleep(waitMs)
            }
        }, "pathweft-direct-off").apply { isDaemon = true }.start()
    }

    /** The settings row, directly under "Help test delivery" and only while that is on. */
    fun settingsItems(
        delivery: DeliveryCheckStatus,
        status: DirectStatus,
        texts: DirectTexts?,
        deliveryTexts: DeliveryCheckTexts?,
        nowMs: Long,
        timeZone: TimeZone,
        /** The last try to turn it on did not take. */
        turnOnFailed: Boolean = false,
    ): List<SettingsItem> {
        if (!DirectTrial.shown || texts == null || deliveryTexts == null) return emptyList()
        if (!delivery.available || !delivery.on || !(status.available || status.on || status.stopped)) return emptyList()
        val text = if (turnOnFailed && !status.on && !status.stopped) {
            texts.text(R.string.direct_check_on_failed)
        } else {
            DirectModel.rowText(status, texts) {
                DeliveryCheckFormat.formatLastSent(it, nowMs, timeZone, deliveryTexts)
            }
        }
        return listOf(
            SettingsItem.DirectToggle("switch:direct_check", texts.text(R.string.direct_check_title), text, status.on),
        )
    }


}

/** The "Direct connections" part of the "Help test delivery" page. */
internal class DirectPageSection(private val activity: Activity, private val look: Look) {
    private val texts = ResourceDirectTexts(activity.resources)
    private val handler = Handler(Looper.getMainLooper())
    private val poll = Runnable { load() }

    private var active = false
    private var generation = 0
    private var testing = false
    /** The kind of limit last drawn, so a countdown is read out once and not every second. */
    private var shownLimit: String? = null
    private var names = TestNowNames()
    private var status = DirectStatus.UNAVAILABLE
    private var shownSteps: List<DirectStep>? = null

    private val edge = look.px(20f)
    private val heading = look.label(20f, look.ink, look.bold).apply {
        id = R.id.direct_check_heading
        letterSpacing = -0.018f
        setText(R.string.direct_check_heading)
        look.heading(this)
        setPadding(edge, look.px(18f), edge, look.px(6f))
    }
    private val taking = line(R.id.direct_check_taking, look.soft, 15f)
    private val summary = line(R.id.direct_check_summary, look.ink, 15f)
    private val title = look.label(17.5f, look.ink, look.semibold).apply {
        id = R.id.direct_check_card_title
        accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
        setPadding(look.px(10f), 0, look.px(10f), 0)
        look.heading(this)
    }
    private val picture = DirectPictureView(activity, look).apply { id = R.id.direct_check_picture }
    private val steps = LinearLayout(activity).apply {
        id = R.id.direct_check_steps
        orientation = LinearLayout.VERTICAL
    }
    private val card = LinearLayout(activity).apply {
        id = R.id.direct_check_card
        orientation = LinearLayout.VERTICAL
        background = look.internetRounded(look.bar, 16f)
        setPadding(look.px(8f), look.px(14f), look.px(8f), look.px(10f))
        addView(title)
        addView(picture, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        addView(steps)
    }
    private val detail = line(R.id.direct_check_detail, look.soft, 15f)
    private val then = line(R.id.direct_check_then, look.soft, 15f)
    private val feedback = line(0, look.soft, 14.5f).apply {
        accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
    }
    private val enabledBackground = look.internetPressed(look.internetRounded(look.live))
    private val disabledBackground = look.internetRounded(look.bar)
    private val button = look.internetFilledButton(activity, activity.getString(R.string.direct_check_test_now)) {
        press()
    }.apply {
        id = R.id.direct_check_test_now
        maxLines = Int.MAX_VALUE
        ellipsize = null
    }
    private val note = line(R.id.direct_check_note, look.soft, 14f).apply {
        setText(R.string.direct_check_note_mobile)
        visibility = View.VISIBLE
    }

    val view = LinearLayout(activity).apply {
        id = R.id.direct_check_section
        orientation = LinearLayout.VERTICAL
        visibility = View.GONE
        addView(look.internetRule(activity), LinearLayout.LayoutParams(MATCH_PARENT, 1.coerceAtLeast(look.px(1f))))
        addView(heading)
        addView(taking)
        addView(summary)
        addView(card, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply {
            setMargins(look.px(12f), look.px(6f), look.px(12f), look.px(10f))
        })
        addView(detail)
        addView(then)
        addView(feedback)
        addView(button, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply {
            setMargins(edge, look.px(4f), edge, look.px(8f))
        })
        addView(note)
    }

    private fun line(viewId: Int, color: Int, size: Float): TextView = look.internetRunning(color, size = size).apply {
        if (viewId != 0) id = viewId
        setPadding(look.px(20f), 0, look.px(20f), look.px(8f))
        visibility = View.GONE
    }

    fun start() {
        active = true
        generation++
        testing = false
        names = names.forNewVisit()
        load()
    }

    fun stop() {
        active = false
        generation++
        handler.removeCallbacks(poll)
    }

    private fun load() {
        if (!active) return
        handler.removeCallbacks(poll)
        val seq = generation
        DeliveryCheck.runOnIo {
            val read = DirectCheck.statusNow()
            val needed = read.contactIds()
            if (!names.needsLookup(needed)) {
                deliver(seq, read, names)
            } else {
                lookUpNames { found -> deliver(seq, read, names.after(found, needed)) }
            }
        }
    }

    private fun deliver(seq: Int, read: DirectStatus, found: TestNowNames) {
        handler.post {
            if (seq != generation || !active || activity.isFinishing || activity.isDestroyed) return@post
            status = read
            names = found
            render()
            handler.removeCallbacks(poll)
            val fast = read.running || testing || read.countingDown
            handler.postDelayed(poll, if (fast) FAST_POLL_MS else SLOW_POLL_MS)
        }
    }

    /** The local names of contacts; they never leave the phone. */
    private fun lookUpNames(done: (Map<String, String>?) -> Unit) {
        DeliveryCheck.contactNamesForTest?.let { return done(it) }
        try {
            val saved = ContactNames.read(activity.applicationContext)
            val keys = JSONObject(NodeController.contactSettings()).optJSONArray("contacts") ?: JSONArray()
            if (keys.length() == 0) return done(null)
            NodeController.submit("contact_ids", JSONObject().put("keys", keys)) { reply ->
                val contacts = reply.takeIf { it.optBoolean("ok") }?.optJSONObject("result")?.optJSONArray("contacts")
                done(contacts?.let {
                    (0 until it.length()).mapNotNull(it::optJSONObject).mapNotNull { entry ->
                        val name = saved[entry.optString("key")]
                        val id = entry.optString("id")
                        if (id.isEmpty() || name.isNullOrBlank()) null else id to name
                    }.toMap()
                })
            }
        } catch (_: Exception) {
            done(null)
        }
    }

    private fun press() {
        if (testing || !button.isEnabled) return
        testing = true
        setButton(false)
        val seq = generation
        // What ran into a limit is in the status that is read next.
        DirectCheck.testNow {
            handler.post {
                if (seq != generation) return@post
                testing = false
                load()
            }
        }
    }

    private fun setButton(enabled: Boolean) {
        button.isEnabled = enabled
        button.isClickable = enabled
        button.setTextColor(if (enabled) look.onLive else look.soft)
        button.background = if (enabled) enabledBackground else disabledBackground
    }

    private fun render() {
        if (!DirectTrial.shown || !status.on) {
            view.visibility = View.GONE
            return
        }
        view.visibility = View.VISIBLE
        val fallback = activity.getString(R.string.network_internet_contact)
        val shown = names.shown(status.contactIds(), fallback)
        val page = DirectModel.page(
            status, { shown[it] ?: fallback }, DirectCheck.now(), TimeZone.getDefault(), texts, testing,
        )
        taking.internetPut(page.taking)
        summary.internetPut(page.summary)
        detail.internetPut(page.detail)
        then.internetPut(page.then)
        val limit = if (status.countingDown) "countdown" else status.limit?.kind
        feedback.accessibilityLiveRegion = if (limit == "countdown" && shownLimit == "countdown") {
            View.ACCESSIBILITY_LIVE_REGION_NONE
        } else {
            View.ACCESSIBILITY_LIVE_REGION_POLITE
        }
        shownLimit = limit
        feedback.internetPut(page.feedback)
        setButton(page.buttonEnabled)
        val next = page.card
        card.visibility = if (next == null) View.GONE else View.VISIBLE
        if (next == null) {
            shownSteps = null
            return
        }
        title.internetPut(next.title)
        picture.show(next.picture, next.person)
        if (next.steps != shownSteps) {
            shownSteps = next.steps
            showSteps(next.steps)
        }
    }

    private fun showSteps(list: List<DirectStep>) {
        // Rows are kept while their number stays, so TalkBack keeps its place.
        if (steps.childCount != list.size) {
            steps.removeAllViews()
            repeat(list.size) { steps.addView(DirectStepRow(activity, look)) }
        }
        list.forEachIndexed { index, step -> (steps.getChildAt(index) as DirectStepRow).show(step) }
    }

    private companion object {
        const val FAST_POLL_MS = 1_000L
        const val SLOW_POLL_MS = 3_000L
    }
}

/** One step: a mark, the words and the time; read by TalkBack as one. */
internal class DirectStepRow(activity: Activity, private val look: Look) : LinearLayout(activity) {
    private val stacked = activity.resources.configuration.let { it.fontScale >= 1.5f || it.screenWidthDp < 340 }
    private val mark = DirectMarkView(activity, look)
    private val words = look.label(15f, look.ink)
    private val time = look.label(15f, look.ink, look.semibold)

    init {
        orientation = HORIZONTAL
        gravity = Gravity.CENTER_VERTICAL
        isFocusable = true
        setPadding(look.px(10f), look.px(7f), look.px(10f), look.px(7f))
        addView(mark, LayoutParams(look.px(20f), look.px(20f)).apply { marginEnd = look.px(11f) })
        val column = LinearLayout(activity).apply { orientation = if (stacked) VERTICAL else HORIZONTAL }
        column.addView(words, if (stacked) LayoutParams(MATCH_PARENT, WRAP_CONTENT) else LayoutParams(0, WRAP_CONTENT, 1f))
        column.addView(time, LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { if (!stacked) marginStart = look.px(11f) })
        addView(column, LayoutParams(0, WRAP_CONTENT, 1f))
        for (child in listOf<View>(mark, column)) child.importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO_HIDE_DESCENDANTS
    }

    fun show(step: DirectStep) {
        mark.state = step.state
        // A number and its "s" stay on one line.
        val shown = step.text.replace(Regex("(\\d) s\\b"), "$1\u00A0s")
        if (words.text.toString() != shown) words.text = shown
        words.setTextColor(if (step.state == DirectStepState.NEXT) look.soft else look.ink)
        words.typeface = if (step.state == DirectStepState.NOW) look.semibold else look.text
        if (time.text.toString() != step.time) time.text = step.time
        time.visibility = if (step.time.isEmpty()) GONE else VISIBLE
        contentDescription = if (step.time.isEmpty()) step.text else step.text + ", " + step.time
    }

    override fun onInitializeAccessibilityNodeInfo(info: AccessibilityNodeInfo) {
        super.onInitializeAccessibilityNodeInfo(info)
        info.className = "android.widget.TextView"
    }
}
