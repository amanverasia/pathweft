package org.estudely.pathweft

import java.io.Closeable
import java.util.concurrent.Executors
import java.util.concurrent.ScheduledExecutorService
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean

/** Timer abstraction for the central; JVM tests drive a fake scheduler with a fake clock. */
internal interface BleScheduler {
    /** Runs [task] once after [delayMs] milliseconds. The returned handle cancels it. */
    fun schedule(delayMs: Long, task: () -> Unit): Closeable
}

/** One daemon timer thread: the transport keeps one for retries (E-129); the central gets one per Bluetooth start. */
internal class BleThreadScheduler : BleScheduler {
    private val closed = AtomicBoolean(false)
    private val executor: ScheduledExecutorService = Executors.newSingleThreadScheduledExecutor { task ->
        Thread(task, "pathweft-ble-timer").apply { isDaemon = true }
    }

    override fun schedule(delayMs: Long, task: () -> Unit): Closeable {
        if (closed.get()) return Closeable { }
        val future = try {
            executor.schedule({ if (!closed.get()) task() }, maxOf(0L, delayMs), TimeUnit.MILLISECONDS)
        } catch (_: Exception) {
            return Closeable { }
        }
        return Closeable { future.cancel(false) }
    }

    fun close() {
        if (closed.compareAndSet(false, true)) executor.shutdownNow()
    }
}

internal data class BleCentralStatus(
    val running: Boolean,
    val scanning: Boolean,
    val mode: BleScanMode?,
    val dialled: Int,
    val dialling: Boolean,
    val pausedAdvertisers: Int,
    val backoffRemainingMs: Long,
    val error: String?,
    /** The most links the phone's own Bluetooth seemed to take, while dialling is held back for that. */
    val stackCeiling: Int? = null,
)

/**
 * The Android BLE central's testable core: drives [BleScanPlan] and [BleDialPolicy], starts and
 * cancels [BleDialer] attempts, attaches connected sockets to [BleLinkTable] with
 * [BleLinkBudgets.Origin.DIALLED], and reports link events back to the policy. The clock, scanner,
 * dialler, scheduler and lock are passed in.
 */
internal class BleCentral(
    ownPsm: Int,
    private val linkTable: BleLinkTable,
    private val budgets: BleLinkBudgets,
    private val adapterSocketPath: String,
    private val scanner: BleScanner,
    private val dialer: BleDialer,
    private val scheduler: BleScheduler,
    private val clock: () -> Long,
    randomDelayMs: (Long, Long) -> Long,
    scanStartHistory: BleScanStartHistory = BleScanStartHistory(),
    private val lock: Any = Any(),
    private val trace: BleTrace = BleTrace(),
) {
    companion object {
        const val SCAN_RETRY_MS = 1_000L
    }

    private class DialAttempt(val id: Long, val generation: Long, val key: BleAdvertiserKey)

    private val policy = BleDialPolicy(ownPsm, budgets, clock, linkTable::isOpen, randomDelayMs)
    private val scanPlan = BleScanPlan(budgets, scanner, scanStartHistory, clock)
    private val stack = BleStackCeiling(clock)
    /** Open dialled links and when each opened, to tell one that was gone at once. */
    private val dialledSince = HashMap<BleAdvertiserKey, Long>()
    private var active = false
    private var generation = 0L
    private var scanWakeMs: Long? = null
    private var dialWakeMs: Long? = null
    private var stackWakeMs: Long? = null
    private var wakeAtMs: Long? = null
    private var wakeHandle: Closeable? = null
    private var scanNeedsBegin = false
    private var scanError: String? = null
    private var nextDialId = 0L
    private var currentDial: DialAttempt? = null

    fun start() {
        synchronized(lock) {
            if (active) return
            active = true
            generation++
            scanError = null
            scanNeedsBegin = false
            currentDial = null
            policy.reset()
            forgetStack()
            cancelWake()
            val gen = generation
            scanner.onSighting = { sighting -> onSighting(gen, sighting) }
            scanner.onFailure = { code -> onScanFailed(gen, code) }
            refreshScan(first = true)
            refreshDial()
            scheduleNext()
        }
    }

    fun stop() {
        synchronized(lock) {
            if (!active) {
                cancelWake()
                return
            }
            active = false
            generation++
            currentDial = null
            cancelWake()
            scanner.onSighting = null
            scanner.onFailure = null
            runCatching { scanPlan.end() }
            runCatching { dialer.cancel() }
            policy.reset()
            forgetStack()
            scanWakeMs = null
            dialWakeMs = null
            scanNeedsBegin = false
        }
    }

    /** Bluetooth was switched off in Android's settings: stop scanning, cancel the dial and reset the policy. */
    fun onBluetoothOff() = stop()

    /** Number of accepted links currently tracked by the dial policy (open and 15 s hint entries). */
    internal fun trackedAcceptedLinks(): Int = synchronized(lock) { policy.trackedAcceptedLinks() }

    /** A neighbour accepted a link: report it to the policy and return its id for [acceptedLinkClosed]. */
    fun linkAccepted(address: String?): Long? = synchronized(lock) {
        if (!active) return@synchronized null
        val id = policy.linkAccepted(address)
        stack.worked(budgets.total())
        applyStack()
        refreshDial()
        scheduleNext()
        id
    }

    fun acceptedLinkClosed(id: Long) {
        synchronized(lock) {
            if (!active) return
            policy.acceptedLinkClosed(id)
            refreshScan(false)
            refreshDial()
            scheduleNext()
        }
    }

    /** The link table's total seat count changed (an accepted or dialled link opened or closed). */
    fun onLinkChanged() {
        synchronized(lock) {
            if (!active) return
            refreshScan(false)
            refreshDial()
            scheduleNext()
        }
    }

    fun status(): BleCentralStatus = synchronized(lock) {
        val policyStatus = policy.status()
        BleCentralStatus(
            running = active,
            scanning = active && scanPlan.isScanning(),
            mode = if (active) scanPlan.currentMode() else null,
            dialled = budgets.used(BleLinkBudgets.Origin.DIALLED),
            dialling = active && policyStatus.dialling,
            pausedAdvertisers = if (active) policyStatus.pausedAdvertisers else 0,
            backoffRemainingMs = if (active) policyStatus.backoffRemainingMs else 0L,
            error = scanError,
            stackCeiling = stack.links,
        )
    }

    private fun onSighting(gen: Long, sighting: BleSighting) {
        synchronized(lock) {
            if (!active || gen != generation) return
            try {
                policy.sighted(sighting)
            } catch (_: Exception) {
                return
            }
            refreshDial()
            scheduleNext()
        }
    }

    private fun onScanFailed(gen: Long, errorCode: Int) {
        synchronized(lock) {
            if (!active || gen != generation) return
            scanError = "Bluetooth scan failed ($errorCode)"
            runCatching { scanPlan.end() }
            scanNeedsBegin = true
            scanWakeMs = clock() + SCAN_RETRY_MS
            scheduleNext()
        }
    }

    private fun stackFailed(key: BleAdvertiserKey, held: Int = budgets.total(), timedOut: Boolean = false) {
        val before = stack.links
        stack.failed(key, held, timedOut)
        applyStack()
        val now = stack.links
        if (now != null && now != before) runCatching { trace.add("stack_ceiling") { put("links", now) } }
    }

    private fun applyStack() {
        val until = stack.until()
        val applies = budgets.limits.appliesStackCeiling
        stackWakeMs = until.takeIf { applies }
        budgets.setDialCeiling(stack.links.takeIf { applies })
    }

    private fun forgetStack() {
        stack.reset()
        dialledSince.clear()
        applyStack()
    }

    private fun refreshScan(first: Boolean) {
        val now = clock()
        try {
            val wake = when {
                scanNeedsBegin -> {
                    scanNeedsBegin = false
                    scanPlan.begin()
                }
                first -> scanPlan.begin()
                else -> scanPlan.tick()
            }
            scanError = null
            scanWakeMs = wake
        } catch (failure: Exception) {
            scanError = failure.message ?: "Bluetooth scan failed"
            scanWakeMs = if (budgets.free(BleLinkBudgets.Origin.DIALLED) > 0) now + SCAN_RETRY_MS else null
        }
    }

    private fun refreshDial() {
        if (!active) {
            dialWakeMs = null
            return
        }
        try {
            when (val decision = policy.poll()) {
                is BleDialPolicy.Decision.Dial -> {
                    dialWakeMs = null
                    beginDial(decision.sighting)
                }
                is BleDialPolicy.Decision.WaitUntil -> dialWakeMs = decision.atMs
                is BleDialPolicy.Decision.Idle -> dialWakeMs = null
            }
        } catch (_: Exception) {
            dialWakeMs = null
        }
    }

    private fun beginDial(sighting: BleSighting) {
        val attempt = DialAttempt(++nextDialId, generation, sighting.key)
        currentDial = attempt
        try {
            dialer.dial(sighting.address, sighting.psm) { result ->
                onDialResult(attempt.generation, attempt.id, result)
            }
        } catch (_: Exception) {
            if (currentDial?.id == attempt.id) {
                currentDial = null
                policy.dialFailed(sighting.key)
            }
        }
    }

    private fun onDialResult(gen: Long, dialId: Long, result: BleDialResult) {
        synchronized(lock) {
            val attempt = currentDial
            if (!active || gen != generation || attempt == null || attempt.id != dialId) {
                if (result is BleDialResult.Connected) runCatching { result.socket.close() }
                return
            }
            currentDial = null
            when (result) {
                is BleDialResult.Connected -> {
                    val socket = result.socket
                    val mode = BleLinkMode.Protected(adapterSocketPath, null)
                    val attached = linkTable.attach(socket, mode, BleLinkBudgets.Origin.DIALLED) { _, stays ->
                        onDialledLinkClosed(gen, attempt.key, stays)
                    }
                    if (attached is BleLinkTable.AttachResult.Opened) {
                        TestingTelemetry.recordBleDialled(budgets.total()) // testing telemetry (D-118)
                        policy.dialSucceeded(attempt.key)
                        dialledSince[attempt.key] = clock()
                        // A dial that connected breaks any run of failures (review N1).
                        stack.worked(budgets.total())
                        applyStack()
                    } else {
                        TestingTelemetry.recordBleDialFail("attach_refused") // testing telemetry (D-118)
                        runCatching { socket.close() }
                        policy.dialFailed(attempt.key)
                    }
                }
                is BleDialResult.Failed -> {
                    // Typed, never from the message text (review F1): Android's quick failures say "timeout" too.
                    val dialCode = if (result.timedOut) "timeout"
                        else TestingTelemetry.classifyBleDialError(result.reason) // testing telemetry (D-118)
                    TestingTelemetry.recordBleDialFail(dialCode)
                    // A note must never keep the failed dial from being counted.
                    runCatching {
                        trace.add("dial_failed") {
                            put("held", budgets.total()).put("reason", BleTrace.clean(result.reason))
                        }
                    }
                    // A dial that timed out pauses its advertiser ever longer (E-106).
                    policy.dialFailed(attempt.key, timedOut = result.timedOut)
                    stackFailed(attempt.key, timedOut = result.timedOut)
                }
            }
            refreshScan(false)
            refreshDial()
            scheduleNext()
        }
    }

    private fun onDialledLinkClosed(gen: Long, key: BleAdvertiserKey, stays: Long?) {
        synchronized(lock) {
            if (!active || gen != generation) return
            policy.linkClosed(key, sameAs = stays)
            val opened = dialledSince.remove(key)
            if (opened != null && stays == null) {
                // The closing link's seat is still held here.
                if (clock() - opened >= BleDialPolicy.GOOD_LINK_MS) stack.worked(budgets.total() - 1)
                else {
                    TestingTelemetry.recordBleShortDrop() // testing telemetry (D-118)
                    // F3: a link that opened and was then closed at once was refused by the
                    // neighbour (its places were full), not by this phone's stack, whose
                    // refusal shows as a dial that never connects. So it never counts
                    // toward the stack ceiling.
                }
            }
            refreshScan(false)
            refreshDial()
            scheduleNext()
        }
    }

    private fun scheduleNext() {
        val next = listOfNotNull(scanWakeMs, dialWakeMs, stackWakeMs).minOrNull()
        if (!active || next == null) {
            cancelWake()
            return
        }
        if (next == wakeAtMs && wakeHandle != null) return
        cancelWake()
        val delay = maxOf(0L, next - clock())
        val gen = generation
        wakeHandle = try {
            scheduler.schedule(delay) { onWake(gen) }
        } catch (_: Exception) {
            null
        }
        wakeAtMs = if (wakeHandle != null) next else null
    }

    private fun cancelWake() {
        wakeHandle?.let { runCatching { it.close() } }
        wakeHandle = null
        wakeAtMs = null
    }

    private fun onWake(gen: Long) {
        synchronized(lock) {
            if (!active || gen != generation) return
            wakeHandle = null
            wakeAtMs = null
            applyStack()
            refreshScan(false)
            refreshDial()
            scheduleNext()
        }
    }
}
