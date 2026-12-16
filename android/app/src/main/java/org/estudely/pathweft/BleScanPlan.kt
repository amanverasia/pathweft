package org.estudely.pathweft

/** The two scan modes the plan uses. The scanner maps them to `ScanSettings` constants. */
internal enum class BleScanMode { BALANCED, LOW_POWER }

/**
 * The Bluetooth calls the plan makes, passed in so tests can fake them. The plan calls these with
 * its own lock held, so an implementation must not call back into the plan before returning.
 * Changing the mode of a running scan is a `stop()` followed by a `start()`.
 */
internal interface BleScanControl {
    fun start(mode: BleScanMode)
    fun stop()
}

/**
 * Rolling scan-start timestamps shared by all [BleScanPlan] instances using the same Bluetooth
 * transport (and its JVM tests). A transport restart builds a new plan; keeping the history here
 * preserves the 3-starts-in-30-s rule across quick stop/start cycles (design E-40 section 3).
 */
internal class BleScanStartHistory {
    private val times = ArrayList<Long>()

    @Synchronized fun record(nowMs: Long) {
        prune(nowMs)
        times.add(nowMs)
    }

    @Synchronized fun recentStarts(nowMs: Long): Int {
        prune(nowMs)
        return times.size
    }

    /** When the oldest start that still blocks a start leaves the 30 s window, or null. */
    @Synchronized fun nextAllowedMs(nowMs: Long): Long? {
        prune(nowMs)
        return if (times.size >= BleScanPlan.MAX_STARTS_IN_WINDOW) {
            times[0] + BleScanPlan.START_WINDOW_MS
        } else {
            null
        }
    }

    private fun prune(nowMs: Long) {
        times.removeAll { nowMs - it >= BleScanPlan.START_WINDOW_MS }
    }
}

/**
 * Decides when the one long-lived scan runs and in which mode (design E-40 section 3). Pure Kotlin:
 * the clock (milliseconds, monotonic) and the Bluetooth calls are passed in, and it never sleeps.
 * The caller calls [begin] when Bluetooth starts, [tick] whenever a link opens or closes and at the
 * time [tick] returned, and [end] when Bluetooth stops.
 *
 *  - Hunting (the first 2 minutes after [begin] or after any link is lost) scans in BALANCED mode;
 *    after that in LOW_POWER mode.
 *  - The scan is stopped while both dial seats are taken, and started when one is free again.
 *  - At most 1 mode change per minute, and at most 3 scan starts in any 30 s. A mode change and
 *    the planned restart each count as a start, since Android needs stop then start.
 *  - A planned restart every 20 minutes, in case Android demotes a long-running scan.
 *
 * If a limit blocks what the plan wants, it keeps the scan as it is (or, when starting, uses the
 * previous mode) and says in [tick]'s result when to look again.
 */
internal class BleScanPlan(
    private val budgets: BleLinkBudgets,
    private val control: BleScanControl,
    private val startHistory: BleScanStartHistory = BleScanStartHistory(),
    private val clock: () -> Long,
) {
    companion object {
        const val HUNT_MS = 120_000L
        const val MODE_CHANGE_GAP_MS = 60_000L
        const val START_WINDOW_MS = 30_000L
        const val MAX_STARTS_IN_WINDOW = 3
        const val RESTART_MS = 20 * 60_000L
    }

    private var active = false
    private var huntStartedMs = 0L
    private var linksSeen = 0
    private var scanning = false
    private var scanMode: BleScanMode? = null
    private var scanStartedMs = 0L
    private var lastStartMode: BleScanMode? = null
    private var lastModeChangeMs = Long.MIN_VALUE

    /** True while the plan has a scan running. */
    @Synchronized fun isScanning(): Boolean = scanning

    /** The mode of the running scan, or null. */
    @Synchronized fun currentMode(): BleScanMode? = if (scanning) scanMode else null

    /** How many scan starts happened in the last 30 s, including earlier plan instances. */
    @Synchronized fun recentStarts(): Int = startHistory.recentStarts(clock())

    /** Bluetooth started: begin hunting. Returns when to call [tick] next, or null. */
    @Synchronized fun begin(): Long? {
        active = true
        huntStartedMs = clock()
        linksSeen = budgets.total()
        return evaluate()
    }

    /** Bluetooth stopped or switched off: stop the scan. */
    @Synchronized fun end() {
        active = false
        stopScan()
    }

    /** Re-evaluate. Returns the clock time to call this again, or null if only an event can change it. */
    @Synchronized fun tick(): Long? = evaluate()

    private fun evaluate(): Long? {
        val now = clock()
        if (!active) {
            stopScan()
            return null
        }
        val links = budgets.total()
        if (links < linksSeen) huntStartedMs = now // A link was lost: hunt again.
        linksSeen = links
        if (budgets.free(BleLinkBudgets.Origin.DIALLED) <= 0) {
            stopScan() // Nothing to dial while both dial seats are taken.
            return null
        }
        val hunting = now - huntStartedMs < HUNT_MS
        val wanted = if (hunting) BleScanMode.BALANCED else BleScanMode.LOW_POWER
        var wake = Long.MAX_VALUE
        if (hunting) wake = minOf(wake, huntStartedMs + HUNT_MS)
        val mode = scanMode
        if (!scanning || mode == null) {
            val last = lastStartMode
            val changeBlocked = last != null && last != wanted && now - lastModeChangeMs < MODE_CHANGE_GAP_MS
            if (changeBlocked) wake = minOf(wake, lastModeChangeMs + MODE_CHANGE_GAP_MS)
            if (startsExhausted(now)) {
                wake = minOf(wake, nextStartAllowedMs(now))
            } else {
                startScan(if (changeBlocked && last != null) last else wanted, now)
                wake = minOf(wake, scanStartedMs + RESTART_MS)
            }
        } else {
            val modeWrong = mode != wanted
            val changeAllowed = now - lastModeChangeMs >= MODE_CHANGE_GAP_MS
            val restartDue = now - scanStartedMs >= RESTART_MS
            val change = modeWrong && changeAllowed
            if (change || restartDue) {
                if (startsExhausted(now)) {
                    wake = minOf(wake, nextStartAllowedMs(now))
                } else {
                    control.stop()
                    scanning = false
                    startScan(if (change) wanted else mode, now)
                    wake = minOf(wake, scanStartedMs + RESTART_MS)
                }
            } else {
                if (modeWrong) wake = minOf(wake, lastModeChangeMs + MODE_CHANGE_GAP_MS)
                wake = minOf(wake, scanStartedMs + RESTART_MS)
            }
        }
        return if (wake == Long.MAX_VALUE || wake <= now) null else wake
    }

    private fun startsExhausted(now: Long): Boolean =
        startHistory.recentStarts(now) >= MAX_STARTS_IN_WINDOW

    private fun nextStartAllowedMs(now: Long): Long =
        startHistory.nextAllowedMs(now) ?: (now + START_WINDOW_MS)

    private fun startScan(mode: BleScanMode, now: Long) {
        startHistory.record(now) // An attempt counts even if it fails.
        if (lastStartMode != mode) lastModeChangeMs = now
        lastStartMode = mode
        try {
            control.start(mode)
        } catch (failure: Exception) {
            scanning = false
            scanMode = null
            throw failure
        }
        scanning = true
        scanMode = mode
        scanStartedMs = now
    }

    private fun stopScan() {
        if (!scanning) return
        scanning = false
        scanMode = null
        control.stop()
    }
}
