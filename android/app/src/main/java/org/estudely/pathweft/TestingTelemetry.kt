package org.estudely.pathweft

import android.app.ActivityManager
import android.app.ApplicationExitInfo
import android.app.usage.UsageStatsManager
import android.content.Context
import android.content.pm.PackageManager
import android.net.TrafficStats
import android.os.Build
import android.os.Debug
import android.os.PowerManager
import android.os.Process
import android.os.StatFs
import android.os.SystemClock
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong

/*
 * testing telemetry (D-118, E-105): required internal-test diagnostics sent through the existing
 * sealed DeliveryCheck pipeline (`check_telemetry` -> `checks.pathweft.com`).
 * Kept in this single removable file so the entire feature can be deleted before public beta.
 *
 * Privacy hard lines:
 * - Never reads or stores Throwable.message or cause.message.
 * - Never collects message text, names, IDs, keys, invites, custom relay URLs, SSIDs, MACs,
 *   phone numbers, emails, battery %, or location.
 */
internal object TestingTelemetry {
    const val REQUIRED = true

    /** Test-only override for [required]. */
    @Volatile var requiredForTest: Boolean? = null

    val required: Boolean
        get() = (requiredForTest ?: REQUIRED) && DeliveryCheckKey.isValid(DeliveryCheckKey.current())

    const val PREFS_NAME = "testing_telemetry"
    const val CRASH_FILE_NAME = "testing_telemetry_crashes.json"
    const val MARK_COOLDOWN_MS = 15_000L
    const val MAX_EVENTS_PER_BATCH = 16
    const val MAX_MAP_KEYS = 16
    const val MAX_KEY_LEN = 32
    const val MAX_DEVICE_STR_LEN = 40
    const val MAX_CRASH_NAME_LEN = 80
    const val MAX_CRASH_WHERE_LEN = 100
    const val MAX_CRASH_FRAMES = 8
    const val MAX_CRASH_FRAME_LEN = 120
    const val MAX_RAM_SAMPLES = 24
    const val FLUSH_INTERVAL_MS = 15L * 60_000L

    private val SAFE_KEY_CHARS = Regex("[^a-zA-Z0-9_.:-]")
    private val ALLOWED_FRAME_PREFIXES = listOf(
        "org.estudely.pathweft.",
        "android.",
        "java.",
        "kotlin.",
    )

    val ALLOWED_CRASH_KINDS = setOf(
        "kotlin_crash",
        "native_panic",
        "node_start_failed",
        "fgs_refused",
    )

    val ALLOWED_MARK_TAGS = listOf(
        "message_stuck",
        "bluetooth_dropped",
        "wifi_internet_issue",
        "app_froze_slow",
        "battery_killed",
    )

    private val ALLOWED_MARK_TAG_SET = ALLOWED_MARK_TAGS.toSet()

    val ALLOWED_FREE_STORAGE = setOf("lt500mb", "lt2gb", "ok", "unknown")
    val ALLOWED_STANDBY_BUCKETS = setOf(
        "active", "working_set", "frequent", "rare", "restricted", "exempt", "unknown",
    )
    val ALLOWED_KEEP_RUNNING = setOf(
        "allowed", "may_pause", "background_restricted", "unknown",
    )
    val ALLOWED_GUIDE_STATES = setOf("unseen", "done", "skipped")
    val ALLOWED_EXIT_REASONS = setOf(
        "anr", "crash", "crash_native", "excessive_resource_usage", "freezer",
        "initialization_failure", "low_memory", "other", "permission_change",
        "self_exit", "signaled", "user_requested", "user_stopped", "unknown",
    )
    val ALLOWED_EXIT_IMPORTANCES = setOf(
        "foreground", "foreground_service", "visible", "perceptible",
        "cached", "gone", "other", "unknown",
    )

    private val crashHandlerInstalled = AtomicBoolean(false)
    private val stateLock = Any()
    private var appContext: Context? = null
    private var lastFlushElapsedMs = 0L
    private var lastUptimeMs = 0L
    private var lastCpuMs = 0L
    private var lastTxBytes = -1L
    private var lastRxBytes = -1L
    private var deviceSentThisProcess = false
    private val ramSamplesMb = ArrayList<Int>(MAX_RAM_SAMPLES)
    private var ramPeakMb = 0
    private val pendingDozeEntries = AtomicInteger(0)
    private val pendingBootRestores = AtomicInteger(0)
    private val pendingBootRefusals = AtomicInteger(0)
    private val pendingInviteLinkApp = AtomicInteger(0)
    private val pendingCrashes = ArrayList<JSONObject>()
    private val pendingExits = ArrayList<JSONObject>()
    private var pendingExitHighWaterMs = 0L
    private val pendingMarks = ArrayList<JSONObject>()
    internal val radios = RadioCounters()
    internal val marks = ProblemMarks()

    /** Safe printable ASCII sanitizer with clamping. */
    fun sanitizeAscii(raw: String?, maxLen: Int): String {
        if (raw.isNullOrEmpty() || maxLen <= 0) return ""
        val sb = StringBuilder(minOf(raw.length, maxLen))
        for (ch in raw) {
            if (sb.length >= maxLen) break
            if (ch in '\u0020'..'\u007e') sb.append(ch) else sb.append('_')
        }
        return sb.toString().trim()
    }

    /** Classifies a raw Bluetooth dial failure string into a fixed safe code without leaking exception text or MACs. */
    fun classifyBleDialError(raw: String?): String {
        val text = raw?.lowercase().orEmpty()
        return when {
            text.isBlank() -> "dial_failed"
            "attach_refused" in text -> "attach_refused"
            // Only our own dial timer (review F1): Android's quick failures also say "timeout".
            "timed out after" in text -> "timeout"
            "read failed" in text -> "read_failed"
            "133" in text -> "gatt_133"
            "refused" in text -> "conn_refused"
            "closed" in text -> "closed"
            "reset" in text -> "reset"
            "disabled" in text || "off" in text -> "bt_off"
            "permission" in text || "security" in text -> "permission"
            else -> "dial_failed"
        }
    }

    /** Classifies a raw node start error string into a fixed safe code without leaking paths or secrets. */
    fun classifyStartError(raw: String?): String {
        val text = raw?.lowercase().orEmpty()
        return when {
            "already running" in text -> "already_running"
            "invalid" in text || "settings" in text -> "invalid_settings"
            "lock" in text -> "locked"
            "permission" in text -> "permission"
            "socket" in text || "address" in text || "bind" in text -> "bind_failed"
            "io" in text || "disk" in text || "space" in text -> "io_error"
            "panic" in text -> "native_panic"
            else -> "start_failed"
        }
    }

    /** Sanitizes a map key strictly to `[a-zA-Z0-9_.:-]` and <= [MAX_KEY_LEN] chars. */
    fun sanitizeKey(raw: String?): String {
        if (raw.isNullOrBlank()) return ""
        return raw.trim().replace(SAFE_KEY_CHARS, "_").take(MAX_KEY_LEN)
    }

    /** Scrubs a Throwable without ever reading `message` or `cause.message`. */
    fun scrubCrash(
        throwable: Throwable,
        atMs: Long = System.currentTimeMillis(),
        kind: String = "kotlin_crash",
    ): JSONObject {
        val safeKind = if (kind in ALLOWED_CRASH_KINDS) kind else "kotlin_crash"
        val className = sanitizeAscii(throwable.javaClass.name, MAX_CRASH_NAME_LEN)
            .ifEmpty { "java.lang.Throwable" }
        val frames = ArrayList<String>(MAX_CRASH_FRAMES)
        var current: Throwable? = throwable
        var depth = 0
        while (current != null && frames.size < MAX_CRASH_FRAMES && depth < 4) {
            val stack = runCatching { current.stackTrace }.getOrNull() ?: emptyArray()
            for (frame in stack) {
                if (frames.size >= MAX_CRASH_FRAMES) break
                val cls = frame.className ?: continue
                if (ALLOWED_FRAME_PREFIXES.none { cls.startsWith(it) }) continue
                val method = frame.methodName ?: "unknown"
                val line = if (frame.lineNumber >= 0) ":${frame.lineNumber}" else ""
                val formatted = sanitizeAscii("$cls.$method$line", MAX_CRASH_FRAME_LEN)
                if (formatted.isNotEmpty()) frames.add(formatted)
            }
            current = current.cause?.takeIf { it !== current }
            depth++
        }
        val where = frames.firstOrNull()?.take(MAX_CRASH_WHERE_LEN).orEmpty()
        return JSONObject()
            .put("at_ms", atMs)
            .put("kind", safeKind)
            .put("name", className)
            .put("where", where)
            .put("frames", JSONArray(frames))
    }

    fun makeEventCrash(
        kind: String,
        name: String,
        where: String = "",
        atMs: Long = System.currentTimeMillis(),
    ): JSONObject {
        val safeKind = if (kind in ALLOWED_CRASH_KINDS) kind else "node_start_failed"
        val safeName = sanitizeAscii(name, MAX_CRASH_NAME_LEN).ifEmpty { safeKind }
        val safeWhere = sanitizeAscii(where, MAX_CRASH_WHERE_LEN)
        return JSONObject()
            .put("at_ms", atMs)
            .put("kind", safeKind)
            .put("name", safeName)
            .put("where", safeWhere)
            .put("frames", JSONArray())
    }

    fun freeStorageBucket(freeBytes: Long): String = when {
        freeBytes < 0L -> "unknown"
        freeBytes < 500L * 1024L * 1024L -> "lt500mb"
        freeBytes < 2L * 1024L * 1024L * 1024L -> "lt2gb"
        else -> "ok"
    }

    fun standbyBucketName(bucket: Int): String = when (bucket) {
        5 -> "exempt" // STANDBY_BUCKET_EXEMPTED (API 28+)
        10 -> "active" // STANDBY_BUCKET_ACTIVE
        20 -> "working_set" // STANDBY_BUCKET_WORKING_SET
        30 -> "frequent" // STANDBY_BUCKET_FREQUENT
        40 -> "rare" // STANDBY_BUCKET_RARE
        45 -> "restricted" // STANDBY_BUCKET_RESTRICTED (API 30+)
        else -> "unknown"
    }

    fun keepRunningName(state: KeepRunningState): String = when (state) {
        KeepRunningState.ALLOWED -> "allowed"
        KeepRunningState.MAY_PAUSE -> "may_pause"
        KeepRunningState.BACKGROUND_RESTRICTED -> "background_restricted"
        KeepRunningState.UNKNOWN -> "unknown"
    }

    fun mapExitReason(reason: Int): String = when (reason) {
        ApplicationExitInfo.REASON_ANR -> "anr"
        ApplicationExitInfo.REASON_CRASH -> "crash"
        ApplicationExitInfo.REASON_CRASH_NATIVE -> "crash_native"
        ApplicationExitInfo.REASON_EXCESSIVE_RESOURCE_USAGE -> "excessive_resource_usage"
        ApplicationExitInfo.REASON_FREEZER -> "freezer"
        ApplicationExitInfo.REASON_INITIALIZATION_FAILURE -> "initialization_failure"
        ApplicationExitInfo.REASON_LOW_MEMORY -> "low_memory"
        ApplicationExitInfo.REASON_OTHER -> "other"
        ApplicationExitInfo.REASON_PERMISSION_CHANGE -> "permission_change"
        ApplicationExitInfo.REASON_EXIT_SELF -> "self_exit"
        ApplicationExitInfo.REASON_SIGNALED -> "signaled"
        ApplicationExitInfo.REASON_USER_REQUESTED -> "user_requested"
        ApplicationExitInfo.REASON_USER_STOPPED -> "user_stopped"
        else -> "unknown"
    }

    fun mapExitImportance(importance: Int): String = when (importance) {
        ActivityManager.RunningAppProcessInfo.IMPORTANCE_FOREGROUND -> "foreground"
        ActivityManager.RunningAppProcessInfo.IMPORTANCE_FOREGROUND_SERVICE -> "foreground_service"
        ActivityManager.RunningAppProcessInfo.IMPORTANCE_VISIBLE -> "visible"
        ActivityManager.RunningAppProcessInfo.IMPORTANCE_PERCEPTIBLE,
        ActivityManager.RunningAppProcessInfo.IMPORTANCE_PERCEPTIBLE_PRE_26,
        -> "perceptible"
        ActivityManager.RunningAppProcessInfo.IMPORTANCE_CACHED -> "cached"
        ActivityManager.RunningAppProcessInfo.IMPORTANCE_GONE -> "gone"
        else -> "other"
    }

    /** Atomic radio counters; deltas are subtracted ONLY when `check_telemetry` returns `ok: true`. */
    internal class RadioCounters {
        private val lock = Any()
        var bleAccepted = 0
        var bleDialled = 0
        var bleDialFail = 0
        var bleShortDrop = 0
        var blePeakLinks = 0
        /** Links open at the last observation; a report's peak resets to this (review F5). */
        private var bleOpenNow = 0
        /** Highest open-link count seen since the last [snapshot], so mid-flush peaks below the sent peak survive [commit]. */
        private var blePeakAfterSnapshot = 0
        private var lanNow = 0
        private var lanPeakAfterSnapshot = 0
        val bleErrors = LinkedHashMap<String, Int>()
        var lanPeers = 0
        var awareOk = 0
        var awareFail = 0
        var p2pOk = 0
        var p2pFail = 0
        val wifiErrors = LinkedHashMap<String, Int>()
        var relayConnects = 0
        var relayDisconnects = 0
        var relay429 = 0
        var relayPubFail = 0
        val relayQualify = LinkedHashMap<String, Int>()

        private fun incMap(map: LinkedHashMap<String, Int>, rawKey: String, delta: Int = 1) {
            val key = sanitizeKey(rawKey).ifEmpty { return }
            val current = map[key]
            if (current != null) {
                map[key] = current + delta
            } else if (map.size < MAX_MAP_KEYS) {
                map[key] = delta
            } else if ("other" in map) {
                map["other"] = map.getValue("other") + delta
            }
        }

        fun recordBleAccepted(openLinks: Int = 0) = synchronized(lock) {
            bleAccepted++
            bleOpenNow = openLinks
            if (openLinks > blePeakLinks) blePeakLinks = openLinks
            if (openLinks > blePeakAfterSnapshot) blePeakAfterSnapshot = openLinks
        }

        fun recordBleDialled(openLinks: Int = 0) = synchronized(lock) {
            bleDialled++
            bleOpenNow = openLinks
            if (openLinks > blePeakLinks) blePeakLinks = openLinks
            if (openLinks > blePeakAfterSnapshot) blePeakAfterSnapshot = openLinks
        }

        fun recordBleDialFail(reason: String? = null) = synchronized(lock) {
            bleDialFail++
            if (!reason.isNullOrBlank()) incMap(bleErrors, reason)
        }

        fun recordBleShortDrop() = synchronized(lock) {
            bleShortDrop++
        }

        fun recordBleError(code: String) = synchronized(lock) {
            incMap(bleErrors, code)
        }

        fun recordBlePeakLinks(openLinks: Int) = synchronized(lock) {
            bleOpenNow = openLinks
            if (openLinks > blePeakLinks) blePeakLinks = openLinks
            if (openLinks > blePeakAfterSnapshot) blePeakAfterSnapshot = openLinks
        }

        /** Links open now fell (a seat was released): the next report's peak starts here (review N2). */
        fun recordBleOpenNow(openLinks: Int) = synchronized(lock) {
            bleOpenNow = openLinks
        }

        fun recordLanPeers(count: Int) = synchronized(lock) {
            lanNow = count
            if (count > lanPeers) lanPeers = count
            if (count > lanPeakAfterSnapshot) lanPeakAfterSnapshot = count
        }

        fun recordAwareOk() = synchronized(lock) { awareOk++ }

        fun recordAwareFail(code: String? = null) = synchronized(lock) {
            awareFail++
            if (!code.isNullOrBlank()) incMap(wifiErrors, code)
        }

        fun recordP2pOk() = synchronized(lock) { p2pOk++ }

        fun recordP2pFail(code: String? = null) = synchronized(lock) {
            p2pFail++
            if (!code.isNullOrBlank()) incMap(wifiErrors, code)
        }

        fun recordWifiError(code: String) = synchronized(lock) {
            incMap(wifiErrors, code)
        }

        fun recordRelayConnect() = synchronized(lock) { relayConnects++ }
        fun recordRelayDisconnect() = synchronized(lock) { relayDisconnects++ }
        fun recordRelay429() = synchronized(lock) { relay429++ }
        fun recordRelayPubFail() = synchronized(lock) { relayPubFail++ }
        fun recordRelayQualify(code: String) = synchronized(lock) { incMap(relayQualify, code) }

        data class Snapshot(
            val bleAccepted: Int,
            val bleDialled: Int,
            val bleDialFail: Int,
            val bleShortDrop: Int,
            val blePeakLinks: Int,
            val bleErrors: Map<String, Int>,
            val lanPeers: Int,
            val awareOk: Int,
            val awareFail: Int,
            val p2pOk: Int,
            val p2pFail: Int,
            val wifiErrors: Map<String, Int>,
            val relayConnects: Int,
            val relayDisconnects: Int,
            val relay429: Int,
            val relayPubFail: Int,
            val relayQualify: Map<String, Int>,
        ) {
            fun isEmpty(): Boolean =
                bleAccepted == 0 && bleDialled == 0 && bleDialFail == 0 && bleShortDrop == 0 &&
                    blePeakLinks == 0 && bleErrors.isEmpty() && lanPeers == 0 &&
                    awareOk == 0 && awareFail == 0 && p2pOk == 0 && p2pFail == 0 &&
                    wifiErrors.isEmpty() && relayConnects == 0 && relayDisconnects == 0 &&
                    relay429 == 0 && relayPubFail == 0 && relayQualify.isEmpty()

            fun toJson(): JSONObject = JSONObject()
                .put("ble_accepted", bleAccepted)
                .put("ble_dialled", bleDialled)
                .put("ble_dial_fail", bleDialFail)
                .put("ble_short_drop", bleShortDrop)
                .put("ble_peak_links", blePeakLinks)
                .put("ble_errors", JSONObject().apply { bleErrors.forEach { (k, v) -> put(k, v) } })
                .put("lan_peers", lanPeers)
                .put("aware_ok", awareOk)
                .put("aware_fail", awareFail)
                .put("p2p_ok", p2pOk)
                .put("p2p_fail", p2pFail)
                .put("wifi_errors", JSONObject().apply { wifiErrors.forEach { (k, v) -> put(k, v) } })
                .put("relay_connects", relayConnects)
                .put("relay_disconnects", relayDisconnects)
                .put("relay_429", relay429)
                .put("relay_pub_fail", relayPubFail)
                .put("relay_qualify", JSONObject().apply { relayQualify.forEach { (k, v) -> put(k, v) } })
        }

        fun snapshot(): Snapshot = synchronized(lock) {
            blePeakAfterSnapshot = 0
            lanPeakAfterSnapshot = 0
            Snapshot(
                bleAccepted = bleAccepted,
                bleDialled = bleDialled,
                bleDialFail = bleDialFail,
                bleShortDrop = bleShortDrop,
                blePeakLinks = blePeakLinks,
                bleErrors = HashMap(bleErrors),
                lanPeers = lanPeers,
                awareOk = awareOk,
                awareFail = awareFail,
                p2pOk = p2pOk,
                p2pFail = p2pFail,
                wifiErrors = HashMap(wifiErrors),
                relayConnects = relayConnects,
                relayDisconnects = relayDisconnects,
                relay429 = relay429,
                relayPubFail = relayPubFail,
                relayQualify = HashMap(relayQualify),
            )
        }

        private fun subMap(target: LinkedHashMap<String, Int>, sent: Map<String, Int>) {
            for ((k, v) in sent) {
                val left = (target[k] ?: 0) - v
                if (left <= 0) target.remove(k) else target[k] = left
            }
        }

        /**
         * Subtract only what was confirmed accepted by `check_telemetry`. The peak fields are
         * per-report highs: once their report is accepted they fall back to what is open now
         * (review F5), unless a higher peak arrived after the snapshot, which is not lost.
         */
        fun commit(sent: Snapshot) = synchronized(lock) {
            bleAccepted = (bleAccepted - sent.bleAccepted).coerceAtLeast(0)
            bleDialled = (bleDialled - sent.bleDialled).coerceAtLeast(0)
            bleDialFail = (bleDialFail - sent.bleDialFail).coerceAtLeast(0)
            bleShortDrop = (bleShortDrop - sent.bleShortDrop).coerceAtLeast(0)
            val carriedBlePeak = if (blePeakLinks > sent.blePeakLinks) blePeakLinks else blePeakAfterSnapshot
            blePeakLinks = maxOf(carriedBlePeak, bleOpenNow)
            blePeakAfterSnapshot = 0
            val carriedLanPeak = if (lanPeers > sent.lanPeers) lanPeers else lanPeakAfterSnapshot
            lanPeers = maxOf(carriedLanPeak, lanNow)
            lanPeakAfterSnapshot = 0
            subMap(bleErrors, sent.bleErrors)
            awareOk = (awareOk - sent.awareOk).coerceAtLeast(0)
            awareFail = (awareFail - sent.awareFail).coerceAtLeast(0)
            p2pOk = (p2pOk - sent.p2pOk).coerceAtLeast(0)
            p2pFail = (p2pFail - sent.p2pFail).coerceAtLeast(0)
            subMap(wifiErrors, sent.wifiErrors)
            relayConnects = (relayConnects - sent.relayConnects).coerceAtLeast(0)
            relayDisconnects = (relayDisconnects - sent.relayDisconnects).coerceAtLeast(0)
            relay429 = (relay429 - sent.relay429).coerceAtLeast(0)
            relayPubFail = (relayPubFail - sent.relayPubFail).coerceAtLeast(0)
            subMap(relayQualify, sent.relayQualify)
        }

        fun resetAll() = synchronized(lock) {
            bleAccepted = 0
            bleDialled = 0
            bleDialFail = 0
            bleShortDrop = 0
            blePeakLinks = 0
            bleOpenNow = 0
            blePeakAfterSnapshot = 0
            lanNow = 0
            lanPeakAfterSnapshot = 0
            bleErrors.clear()
            lanPeers = 0
            awareOk = 0
            awareFail = 0
            p2pOk = 0
            p2pFail = 0
            wifiErrors.clear()
            relayConnects = 0
            relayDisconnects = 0
            relay429 = 0
            relayPubFail = 0
            relayQualify.clear()
        }
    }

    /** 5 fixed problem-mark tags with a 15 s cooldown (no free text). */
    internal class ProblemMarks(private val nowMs: () -> Long = { System.currentTimeMillis() }) {
        private val lastSentAtMs = AtomicLong(0L)

        fun tryMark(tag: String): JSONObject? {
            if (tag !in ALLOWED_MARK_TAG_SET) return null
            val now = nowMs()
            while (true) {
                val prev = lastSentAtMs.get()
                if (prev > 0L && now >= prev && now - prev < MARK_COOLDOWN_MS) return null
                if (lastSentAtMs.compareAndSet(prev, now)) {
                    return JSONObject().put("at_ms", now).put("tag", tag)
                }
            }
        }

        fun resetCooldown() = lastSentAtMs.set(0L)
    }

    /** Install the uncaught Kotlin crash handler early (chaining to the previous handler). */
    fun installCrashHandler(context: Context) {
        val app = context.applicationContext
        synchronized(stateLock) {
            appContext = app
            if (lastUptimeMs == 0L) lastUptimeMs = SystemClock.elapsedRealtime()
            if (lastCpuMs == 0L) lastCpuMs = runCatching { Process.getElapsedCpuTime() }.getOrDefault(0L)
            if (lastTxBytes < 0L) {
                val uid = Process.myUid()
                lastTxBytes = runCatching { TrafficStats.getUidTxBytes(uid) }.getOrDefault(-1L)
                lastRxBytes = runCatching { TrafficStats.getUidRxBytes(uid) }.getOrDefault(-1L)
            }
        }
        if (!crashHandlerInstalled.compareAndSet(false, true)) return
        val previous = Thread.getDefaultUncaughtExceptionHandler()
        Thread.setDefaultUncaughtExceptionHandler { thread, throwable ->
            try {
                // Persist synchronously with zero network calls on the crashing thread.
                if (required && Terms.agreed(app)) {
                    persistCrashSync(app, scrubCrash(throwable, kind = "kotlin_crash"))
                }
            } catch (_: Throwable) {
                // Never mask the original crash.
            } finally {
                previous?.uncaughtException(thread, throwable)
            }
        }
    }

    private fun crashFile(context: Context): File = File(context.filesDir, CRASH_FILE_NAME)

    private fun persistCrashSync(context: Context, crash: JSONObject) {
        val file = crashFile(context)
        val arr = try {
            if (file.exists()) JSONArray(file.readText()) else JSONArray()
        } catch (_: Throwable) {
            JSONArray()
        }
        arr.put(crash)
        val trimmed = JSONArray()
        val start = (arr.length() - MAX_EVENTS_PER_BATCH).coerceAtLeast(0)
        for (i in start until arr.length()) trimmed.put(arr.get(i))
        file.writeText(trimmed.toString())
    }

    private fun loadPersistedCrashes(context: Context): List<JSONObject> {
        val file = crashFile(context)
        if (!file.exists()) return emptyList()
        return try {
            val arr = JSONArray(file.readText())
            (0 until arr.length()).mapNotNull { arr.optJSONObject(it) }
        } catch (_: Throwable) {
            emptyList()
        }
    }

    private fun clearPersistedCrashes(context: Context) {
        runCatching { crashFile(context).delete() }
    }

    private fun prefs(context: Context) = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)

    // --- Minimal 1-line hook entry points (safe even without init/Android) ---

    fun recordBleAccepted(openLinks: Int = 0) = radios.recordBleAccepted(openLinks)
    fun recordBleDialled(openLinks: Int = 0) = radios.recordBleDialled(openLinks)
    fun recordBleDialFail(reason: String? = null) = radios.recordBleDialFail(reason)
    fun recordBleShortDrop() = radios.recordBleShortDrop()
    fun recordBleError(code: String) = radios.recordBleError(code)
    fun recordBlePeakLinks(openLinks: Int) = radios.recordBlePeakLinks(openLinks)
    fun recordBleOpenNow(openLinks: Int) = radios.recordBleOpenNow(openLinks)
    fun recordLanPeers(count: Int) = radios.recordLanPeers(count)
    fun recordAwareOk() = radios.recordAwareOk()
    fun recordAwareFail(code: String? = null) = radios.recordAwareFail(code)
    fun recordP2pOk() = radios.recordP2pOk()
    fun recordP2pFail(code: String? = null) = radios.recordP2pFail(code)
    fun recordWifiError(code: String) = radios.recordWifiError(code)
    fun recordRelayConnect() = radios.recordRelayConnect()
    fun recordRelayDisconnect() = radios.recordRelayDisconnect()
    fun recordRelay429() = radios.recordRelay429()
    fun recordRelayPubFail() = radios.recordRelayPubFail()
    fun recordRelayQualify(code: String) = radios.recordRelayQualify(code)

    fun recordDozeEntry() { pendingDozeEntries.incrementAndGet() }
    fun recordBootRestore() { pendingBootRestores.incrementAndGet() }
    fun recordBootRefusal() { pendingBootRefusals.incrementAndGet() }
    fun recordInviteLinkApp() { pendingInviteLinkApp.incrementAndGet() }

    fun recordGuideState(context: Context, state: String) {
        if (state !in ALLOWED_GUIDE_STATES) return
        runCatching { prefs(context).edit().putString("guide_state", state).apply() }
    }

    fun recordNodeStartFailed(context: Context, reason: String) {
        val crash = makeEventCrash("node_start_failed", sanitizeAscii(reason, MAX_CRASH_NAME_LEN))
        synchronized(stateLock) {
            if (pendingCrashes.size < MAX_EVENTS_PER_BATCH) pendingCrashes.add(crash)
        }
        flushAsync(context, urgent = true)
    }

    fun recordFgsRefused(context: Context, reason: String = "fgs_start_not_allowed") {
        val crash = makeEventCrash("fgs_refused", sanitizeAscii(reason, MAX_CRASH_NAME_LEN))
        synchronized(stateLock) {
            if (pendingCrashes.size < MAX_EVENTS_PER_BATCH) pendingCrashes.add(crash)
        }
        flushAsync(context, urgent = true)
    }

    /** Records one of the 5 fixed problem-mark tags (15 s cooldown). Returns true if accepted. */
    fun markProblem(context: Context, tag: String): Boolean {
        val entry = marks.tryMark(tag) ?: return false
        synchronized(stateLock) {
            if (pendingMarks.size < MAX_EVENTS_PER_BATCH) pendingMarks.add(entry)
        }
        flushAsync(context, urgent = true)
        return true
    }

    /** Collect Android 11+ ApplicationExitInfo records since the stored high-water mark. */
    fun collectExitInfo(context: Context) {
        if (Build.VERSION.SDK_INT < 30) return
        if (!required || !Terms.agreed(context)) return
        val am = context.getSystemService(ActivityManager::class.java) ?: return
        val store = prefs(context)
        val highWater = maxOf(
            store.getLong("exit_high_water_ms", 0L),
            synchronized(stateLock) { pendingExitHighWaterMs },
        )
        val infos = runCatching { am.getHistoricalProcessExitReasons(context.packageName, 0, MAX_EVENTS_PER_BATCH) }
            .getOrNull() ?: return
        var newest = highWater
        val collected = ArrayList<JSONObject>()
        for (info in infos) {
            val ts = info.timestamp
            if (ts <= highWater) continue
            if (ts > newest) newest = ts
            collected.add(
                JSONObject()
                    .put("at_ms", ts)
                    .put("reason", mapExitReason(info.reason))
                    .put("importance", mapExitImportance(info.importance)),
            )
        }
        if (collected.isNotEmpty()) {
            synchronized(stateLock) {
                if (newest > pendingExitHighWaterMs) pendingExitHighWaterMs = newest
                for (item in collected) {
                    if (pendingExits.size < MAX_EVENTS_PER_BATCH) pendingExits.add(item)
                }
            }
        }
    }

    private fun hasPlayServices(context: Context): Boolean = try {
        context.packageManager.getPackageInfo("com.google.android.gms", 0)
        true
    } catch (_: PackageManager.NameNotFoundException) {
        false
    } catch (_: Throwable) {
        false
    }

    private fun buildDeviceJson(context: Context): JSONObject {
        val pm = context.packageManager
        val bleCentral = Build.VERSION.SDK_INT >= 31 &&
            runCatching { pm.hasSystemFeature(PackageManager.FEATURE_BLUETOOTH_LE) }.getOrDefault(false)
        val wifiAware = Build.VERSION.SDK_INT >= 33 &&
            runCatching { pm.hasSystemFeature(PackageManager.FEATURE_WIFI_AWARE) }.getOrDefault(false)
        val wifiDirect = Build.VERSION.SDK_INT >= 33 &&
            runCatching { pm.hasSystemFeature(PackageManager.FEATURE_WIFI_DIRECT) }.getOrDefault(false)
        val patch = if (Build.VERSION.SDK_INT >= 23) Build.VERSION.SECURITY_PATCH.orEmpty() else ""
        return JSONObject()
            .put("brand", sanitizeAscii(Build.BRAND, MAX_DEVICE_STR_LEN))
            .put("manufacturer", sanitizeAscii(Build.MANUFACTURER, MAX_DEVICE_STR_LEN))
            .put("api", Build.VERSION.SDK_INT)
            .put("patch", sanitizeAscii(patch, MAX_DEVICE_STR_LEN))
            .put("play_services", hasPlayServices(context))
            .put("ble_central", bleCentral)
            .put("wifi_aware", wifiAware)
            .put("wifi_direct", wifiDirect)
    }

    private fun granted(context: Context, permission: String): Boolean =
        runCatching { context.checkSelfPermission(permission) == PackageManager.PERMISSION_GRANTED }
            .getOrDefault(false)

    private fun sampleRamMb(): Pair<Int, Int> {
        val pssKb = runCatching {
            val mem = Debug.MemoryInfo()
            Debug.getMemoryInfo(mem)
            mem.totalPss
        }.getOrDefault(0)
        val mb = (pssKb / 1024).coerceAtLeast(0)
        synchronized(stateLock) {
            if (mb > 0) {
                if (ramSamplesMb.size >= MAX_RAM_SAMPLES) ramSamplesMb.removeAt(0)
                ramSamplesMb.add(mb)
                if (mb > ramPeakMb) ramPeakMb = mb
            }
            val sorted = ramSamplesMb.sorted()
            val median = if (sorted.isEmpty()) 0 else sorted[sorted.size / 2]
            return median to ramPeakMb
        }
    }

    private fun appDataKb(context: Context): Long = runCatching {
        fun dirBytes(dir: File?): Long {
            if (dir == null || !dir.exists()) return 0L
            return dir.walkTopDown().filter { it.isFile }.sumOf { it.length() }
        }
        (dirBytes(context.filesDir) + dirBytes(context.cacheDir)) / 1024L
    }.getOrDefault(0L)

    private fun freeStorageState(context: Context): String = runCatching {
        freeStorageBucket(StatFs(context.filesDir.absolutePath).availableBytes)
    }.getOrDefault("unknown")

    private fun standbyBucket(context: Context): String {
        if (Build.VERSION.SDK_INT < 28) return "unknown"
        return runCatching {
            val usm = context.getSystemService(UsageStatsManager::class.java) ?: return "unknown"
            standbyBucketName(usm.appStandbyBucket)
        }.getOrDefault("unknown")
    }

    private fun buildHealthJson(context: Context): Triple<JSONObject, HealthDeltas, LongArray> {
        val pm = context.getSystemService(PowerManager::class.java)
        val powerSave = runCatching { pm?.isPowerSaveMode == true }.getOrDefault(false)
        val keepRunning = keepRunningName(KeepRunning.read(context))
        val (ramMedian, ramPeak) = sampleRamMb()
        val settings = runCatching { JSONObject(NodeController.settings()) }.getOrDefault(JSONObject())
        val internet = NodeController.internet
        val contactCount = settings.optJSONArray("contacts")?.length() ?: 0
        val hasGroup = runCatching {
            NodeController.snapshot
                .optJSONObject("group_state")
                ?.optJSONObject("keys")
                ?.optInt("groups_checked", 0) ?: 0
        }.getOrDefault(0) > 0
        val guideRaw = prefs(context).getString("guide_state", null)
        val guideState = when {
            guideRaw in ALLOWED_GUIDE_STATES -> guideRaw!!
            Guide.seen(context) -> "done"
            else -> "unseen"
        }

        val nowElapsed = SystemClock.elapsedRealtime()
        val nowCpu = runCatching { Process.getElapsedCpuTime() }.getOrDefault(0L)
        val uid = Process.myUid()
        val nowTx = runCatching { TrafficStats.getUidTxBytes(uid) }.getOrDefault(-1L)
        val nowRx = runCatching { TrafficStats.getUidRxBytes(uid) }.getOrDefault(-1L)

        val uptimeDeltaMin: Long
        val cpuDeltaMs: Long
        val txDeltaKb: Long
        val rxDeltaKb: Long
        synchronized(stateLock) {
            uptimeDeltaMin = if (lastUptimeMs in 1 until nowElapsed) (nowElapsed - lastUptimeMs) / 60_000L else 0L
            cpuDeltaMs = if (lastCpuMs in 1 until nowCpu) nowCpu - lastCpuMs else 0L
            txDeltaKb = if (lastTxBytes >= 0L && nowTx > lastTxBytes) (nowTx - lastTxBytes) / 1024L else 0L
            rxDeltaKb = if (lastRxBytes >= 0L && nowRx > lastRxBytes) (nowRx - lastRxBytes) / 1024L else 0L
        }

        val deltas = HealthDeltas(
            dozeEntries = pendingDozeEntries.get(),
            bootRestores = pendingBootRestores.get(),
            bootRefusals = pendingBootRefusals.get(),
            inviteLinkApp = pendingInviteLinkApp.get(),
        )
        val marks = longArrayOf(nowElapsed, nowCpu, nowTx, nowRx)

        val perms = JSONObject()
            .put("ble_connect", Build.VERSION.SDK_INT < 31 || granted(context, BlePermissions.CONNECT))
            .put("ble_advertise", Build.VERSION.SDK_INT < 31 || granted(context, BlePermissions.ADVERTISE))
            .put("ble_scan", Build.VERSION.SDK_INT < 31 || granted(context, BlePermissions.SCAN))
            .put("nearby_wifi", Build.VERSION.SDK_INT >= 33 && granted(context, "android.permission.NEARBY_WIFI_DEVICES"))
            .put("notifications", Build.VERSION.SDK_INT < 33 || granted(context, "android.permission.POST_NOTIFICATIONS"))
            .put("local_network", Build.VERSION.SDK_INT >= 37 && granted(context, StartFlow.LOCAL_NETWORK))

        val switches = JSONObject()
            .put("network", NodeController.running || PathweftService.active)
            .put("internet", internet.enabled)
            .put("protected_links", NodeSwitches.protectedLinks(settings))
            .put("forward_secrecy", NodeSwitches.forwardSecrecy(settings))
            .put("start_by_itself", StartByItself.on(context))
            .put("direct_trial", DirectTrial.shown && DirectCheck.statusNow().on)

        val milestones = JSONObject()
            .put("guide", guideState)
            .put("has_contact", contactCount > 0)
            .put("has_group", hasGroup)
            .put("invite_link_app", deltas.inviteLinkApp)

        val health = JSONObject()
            .put("standby_bucket", standbyBucket(context))
            .put("keep_running", keepRunning)
            .put("power_save", powerSave)
            .put("ram_median_mb", ramMedian)
            .put("ram_peak_mb", ramPeak)
            .put("data_kb", appDataKb(context))
            .put("free_storage", freeStorageState(context))
            .put("perms", perms)
            .put("switches", switches)
            .put("milestones", milestones)
            .put("doze_entries_delta", deltas.dozeEntries)
            .put("uptime_min_delta", uptimeDeltaMin)
            .put("boot_restores_delta", deltas.bootRestores)
            .put("boot_refusals_delta", deltas.bootRefusals)
            .put("cpu_ms_delta", cpuDeltaMs)
            .put("tx_kb_delta", txDeltaKb)
            .put("rx_kb_delta", rxDeltaKb)

        return Triple(health, deltas, marks)
    }

    private data class HealthDeltas(
        val dozeEntries: Int,
        val bootRestores: Int,
        val bootRefusals: Int,
        val inviteLinkApp: Int,
    )

    fun flushIfDue(context: Context) {
        if (!required || !Terms.agreed(context)) return
        val now = SystemClock.elapsedRealtime()
        val due = synchronized(stateLock) {
            lastFlushElapsedMs == 0L || now - lastFlushElapsedMs >= FLUSH_INTERVAL_MS
        }
        if (due) flushAsync(context, urgent = false)
    }

    fun flushAsync(context: Context, urgent: Boolean = false) {
        val app = context.applicationContext
        if (!required || !Terms.agreed(app)) return
        DeliveryCheck.runOnIo {
            runCatching { flushSync(app, urgent = urgent) }
        }
    }

    /** Synchronously flushes pending telemetry into `check_telemetry`. Must not be called on main thread. */
    internal fun flushSync(context: Context, urgent: Boolean = false): Boolean {
        if (!required || !Terms.agreed(context)) return false
        val bridge = DeliveryCheck.activeBridge()
        if (!bridge.isRunning()) return false

        val persisted = loadPersistedCrashes(context)
        val memCrashes: List<JSONObject>
        val exits: List<JSONObject>
        val markList: List<JSONObject>
        val includeDevice: Boolean
        synchronized(stateLock) {
            memCrashes = pendingCrashes.toList()
            exits = pendingExits.toList()
            markList = pendingMarks.toList()
            includeDevice = !deviceSentThisProcess
        }
        val allCrashes = (persisted + memCrashes).take(MAX_EVENTS_PER_BATCH)
        val memCrashesSent = (allCrashes.size - persisted.size).coerceAtLeast(0).coerceAtMost(memCrashes.size)
        val radioSnap = radios.snapshot()
        val (healthJson, healthDeltas, marksArr) = buildHealthJson(context)

        val payload = JSONObject()
        if (includeDevice) payload.put("device", buildDeviceJson(context))
        payload.put("health", healthJson)
        if (!radioSnap.isEmpty()) payload.put("radios", radioSnap.toJson())
        if (allCrashes.isNotEmpty()) payload.put("crashes", JSONArray(allCrashes))
        if (exits.isNotEmpty()) payload.put("exits", JSONArray(exits))
        if (markList.isNotEmpty()) payload.put("marks", JSONArray(markList))
        val shouldUrgent = urgent || allCrashes.isNotEmpty() || exits.isNotEmpty() || markList.isNotEmpty()
        payload.put("urgent", shouldUrgent)

        val response = runCatching { bridge.checkTelemetry(payload) }.getOrNull()
        val ok = response?.optBoolean("ok", false) == true
        val accepted = response?.optJSONObject("result")?.optBoolean("accepted", true) ?: false
        if (!ok || !accepted) {
            synchronized(stateLock) {
                lastFlushElapsedMs = SystemClock.elapsedRealtime()
            }
            return false
        }

        // Commit resets ONLY after ok: true and accepted: true.
        radios.commit(radioSnap)
        if (persisted.isNotEmpty() && persisted.size <= allCrashes.size) {
            clearPersistedCrashes(context)
        }
        val commitExitHighWater: Long
        pendingDozeEntries.addAndGet(-healthDeltas.dozeEntries)
        pendingBootRestores.addAndGet(-healthDeltas.bootRestores)
        pendingBootRefusals.addAndGet(-healthDeltas.bootRefusals)
        pendingInviteLinkApp.addAndGet(-healthDeltas.inviteLinkApp)
        synchronized(stateLock) {
            if (includeDevice) deviceSentThisProcess = true
            lastFlushElapsedMs = SystemClock.elapsedRealtime()
            lastUptimeMs = marksArr[0]
            lastCpuMs = marksArr[1]
            if (marksArr[2] >= 0L) lastTxBytes = marksArr[2]
            if (marksArr[3] >= 0L) lastRxBytes = marksArr[3]
            commitExitHighWater = if (exits.isNotEmpty()) pendingExitHighWaterMs else 0L
            if (memCrashesSent > 0) {
                val n = minOf(memCrashesSent, pendingCrashes.size)
                repeat(n) { pendingCrashes.removeAt(0) }
            }
            if (exits.isNotEmpty()) {
                val n = minOf(exits.size, pendingExits.size)
                repeat(n) { pendingExits.removeAt(0) }
            }
            if (markList.isNotEmpty()) {
                val n = minOf(markList.size, pendingMarks.size)
                repeat(n) { pendingMarks.removeAt(0) }
            }
        }
        if (commitExitHighWater > 0L) {
            val saved = prefs(context).getLong("exit_high_water_ms", 0L)
            if (commitExitHighWater > saved) {
                prefs(context).edit().putLong("exit_high_water_ms", commitExitHighWater).apply()
            }
        }

        val urgentReady = response.optJSONObject("result")?.optBoolean("urgent_ready", false) == true
        if (shouldUrgent && urgentReady) {
            DeliveryCheck.triggerUrgentUpload()
        }
        return true
    }

    /** Test-only reset of in-memory telemetry state. */
    internal fun resetForTest() {
        radios.resetAll()
        marks.resetCooldown()
        pendingDozeEntries.set(0)
        pendingBootRestores.set(0)
        pendingBootRefusals.set(0)
        pendingInviteLinkApp.set(0)
        synchronized(stateLock) {
            pendingCrashes.clear()
            pendingExits.clear()
            pendingExitHighWaterMs = 0L
            pendingMarks.clear()
            ramSamplesMb.clear()
            ramPeakMb = 0
            lastFlushElapsedMs = 0L
            lastUptimeMs = 0L
            lastCpuMs = 0L
            lastTxBytes = -1L
            lastRxBytes = -1L
            deviceSentThisProcess = false
        }
    }
}
