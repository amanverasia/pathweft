package org.estudely.pathweft

import org.json.JSONObject
import java.io.Closeable

/** A radio start that failed. A passing (retryable) problem is tried again while Pathweft is wanted and Bluetooth is on. */
internal open class BleStartProblem(message: String, val retryable: Boolean) : IllegalStateException(message) {
    class Retryable(message: String) : BleStartProblem(message, true)
    class Permanent(message: String) : BleStartProblem(message, false)
}

/** Asynchronous results from the phone's radio. Every callback carries the generation it belongs to. */
internal interface BleRadioEvents {
    fun onAdvertisingStarted(generation: Long)
    fun onAdvertisingFailed(generation: Long, errorCode: Int)
    fun onServiceRegistrationFailed(generation: Long, status: Int)
    fun onListenerStopped(generation: Long, message: String?)
}

/** One open radio session: listener, GATT server, advertisement, and in protected mode the central. */
internal interface BleRadioSession {
    val psm: Int
    val protectedMode: Boolean

    /** Tries the advertisement again on this open session, keeping listener, GATT server and dialling. */
    fun startAdvertising()

    /** Closes everything this session opened. Safe to call again. */
    fun stop()
}

/** The Android radio behind [BleStartCore]; faked with a fake clock in JVM tests. */
internal interface BleRadio {
    fun isEnabled(): Boolean
    fun open(request: BleStart, generation: Long, events: BleRadioEvents): BleRadioSession
    fun links(): List<BleLinkTable.LinkStatus>
    fun centralStatus(): BleCentralStatus?
    fun dialled(): Int
    fun limits(): BleLinkLimits
}

/**
 * E-129 start/retry state machine. A start that fails for a passing reason (advertising except
 * "feature unsupported", GATT service registration, a stopped listener, failing to open the GATT
 * server or another exception at start) is tried again while Pathweft is wanted and Bluetooth is
 * on: after about 2, 5, 15, 30 s and then every 60 s, with a little randomness. A stable success
 * (one minute of running) puts the waiting time back to the start. When only advertising fails,
 * the listener, scanner and dialling stay up and only the advertisement is tried again.
 *
 * The caller holds [lock] during every public call and during timer callbacks. One scheduler
 * handle is kept for the retry timer; cancelling it ends the wait.
 */
internal class BleStartCore(
    private val radio: BleRadio,
    private val scheduler: BleScheduler,
    private val clock: () -> Long,
    /** Inclusive range, like [BleCentral]'s random delay: returns a value in [minMs]..[maxMs]. */
    private val random: (Long, Long) -> Long,
    private val lock: Any = Any(),
) {
    companion object {
        val RETRY_DELAYS_MS = longArrayOf(2_000L, 5_000L, 15_000L, 30_000L, 60_000L)
        /** How much randomness around each delay: a fifth either way. */
        const val RETRY_JITTER_DIVISOR = 5L
        /** A success that lasts this long counts as stable and resets the waiting time. */
        const val STABLE_MS = 60_000L
        /** Android's AdvertiseCallback.ADVERTISE_FAILED_FEATURE_UNSUPPORTED. */
        const val ADVERTISE_FAILED_FEATURE_UNSUPPORTED = 4
        /** A synchronous exception while starting the advertisement; only for the debug/testing record. */
        const val ADVERTISE_UNKNOWN_CODE = -1
        const val ADVERTISING_UNAVAILABLE = "Bluetooth advertising is unavailable"
        /** Android may stay silent this long after opening the session or asking it to advertise before we retry. */
        const val SILENT_START_MS = 30_000L

        /** A missing advertiser is a passing problem while Bluetooth is on, not a permanent refusal. */
        fun advertiserUnavailable(): BleStartProblem = BleStartProblem.Retryable(ADVERTISING_UNAVAILABLE)
    }

    private enum class RetryKind { FULL, ADVERTISEMENT }

    /** Increments on every start and stop; late callbacks from an old generation are ignored. */
    private var epoch = 0L
    private var session: BleRadioSession? = null
    private var advertising = false
    private var error: String? = null
    /** True while one retry timer waits, for people to see "Bluetooth is busy. Trying again." */
    private var retrying = false
    private var retryHandle: Closeable? = null
    /** One timer for an unanswered start (onServiceAdded or the advertising start). */
    private var watchdogHandle: Closeable? = null
    /** Failures since the last stable success; capped so a long failure cannot grow it. */
    private var failures = 0
    /** When the current success began, to tell a stable success from a passing one. */
    private var successSinceMs: Long? = null

    private val wish = BleWish(::startRadio, ::stopRadio) { session != null }
    private val events = object : BleRadioEvents {
        override fun onAdvertisingStarted(generation: Long) = synchronized(lock) {
            if (generation != epoch || session == null) return@synchronized
            advertising = true
            retrying = false
            error = null
            successSinceMs = clock()
            cancelWatchdog()
            cancelRetry()
        }

        override fun onAdvertisingFailed(generation: Long, errorCode: Int) = synchronized(lock) {
            if (generation != epoch || session == null) return@synchronized
            advertising = false
            cancelWatchdog()
            if (errorCode == ADVERTISE_FAILED_FEATURE_UNSUPPORTED) {
                // Not a passing problem: no retry. Keep listening and dialling so the phone can still reach others.
                cancelRetry()
                retrying = false
                successSinceMs = null
                error = ADVERTISING_UNAVAILABLE
                return@synchronized
            }
            if (retrying) return@synchronized // already waiting for the one timer
            error = null
            scheduleRetry(RetryKind.ADVERTISEMENT, generation)
        }

        override fun onServiceRegistrationFailed(generation: Long, status: Int) = synchronized(lock) {
            if (generation != epoch || session == null) return@synchronized
            failCurrent(generation)
        }

        override fun onListenerStopped(generation: Long, message: String?) = synchronized(lock) {
            if (generation != epoch || session == null) return@synchronized
            failCurrent(generation)
        }
    }

    fun listen(request: BleStart, again: Boolean = false): JSONObject = synchronized(lock) {
        when (val mode = request.mode) {
            is BleLinkMode.Legacy -> require(mode.nodePort in 1..65535)
            is BleLinkMode.Protected -> {
                require(mode.adapterSocketPath.isNotBlank()) { "adapter_socket path must not be blank" }
                mode.expectedPeer?.let { BleRawPipeBridge.validateExpectedPeer(it) }
            }
        }
        val current = session
        if (current != null) {
            check(current.protectedMode == (request.mode is BleLinkMode.Protected)) {
                "Stop Bluetooth before changing link protection mode"
            }
            return@synchronized status()
        }
        if (again) wish.renew(request)?.let { error = it } else wish.begin(request)
        status()
    }

    fun stop() = synchronized(lock) {
        wish.end()
        cancelWatchdog()
        error = null
        retrying = false
        failures = 0
        successSinceMs = null
    }

    fun wanted(): Boolean = synchronized(lock) { wish.wanted != null }

    /** Android reported Bluetooth turning off or off. Stops the timer and radio; keeps the owner's wish. */
    fun bluetoothOff(): String? = synchronized(lock) {
        val off = wish.switchedOff()
        cancelWatchdog()
        cancelRetry()
        retrying = false
        if (off != null) {
            stopCurrentSession()
            error = off
            failures = 0
            successSinceMs = null
        }
        off
    }

    /** Android reported Bluetooth on. Starts again if Pathweft is wanted, as [BleWish.resume] did. */
    fun bluetoothOn(): String? = synchronized(lock) {
        val problem = wish.resume()
        if (problem != null) error = problem
        problem
    }

    fun status(): JSONObject = synchronized(lock) {
        val current = session
        val centralStatus = radio.centralStatus()
        bleStatusJson(
            listening = current != null,
            advertising = current != null && advertising,
            psm = current?.psm ?: 0,
            protectedMode = current?.protectedMode ?: false,
            error = error,
            links = radio.links(),
            central = centralStatus,
            dialled = centralStatus?.dialled ?: radio.dialled(),
            limits = radio.limits(),
            retrying = retrying,
        )
    }

    /** A late accepted socket is attached only if its session is still current. */
    fun isCurrent(generation: Long): Boolean = synchronized(lock) { generation == epoch && session != null }

    fun noteError(message: String?) = synchronized(lock) {
        if (!message.isNullOrEmpty()) error = message
    }

    private fun startRadio(request: BleStart) {
        cancelWatchdog()
        cancelRetry()
        retrying = false
        val generation = ++epoch
        val opened = try {
            radio.open(request, generation, events)
        } catch (off: BluetoothOff) {
            throw off
        } catch (problem: BleStartProblem) {
            advertising = false
            if (problem.retryable) {
                error = null
                scheduleRetry(RetryKind.FULL, generation)
                return
            }
            throw problem
        } catch (failure: Exception) {
            advertising = false
            error = null
            scheduleRetry(RetryKind.FULL, generation)
            return
        }
        session = opened
        advertising = false
        error = null
        retrying = false
        successSinceMs = null
        scheduleWatchdog(generation)
    }

    private fun stopRadio() {
        cancelRetry()
        retrying = false
        stopCurrentSession()
        successSinceMs = null
    }

    /** Ends the current session and invalidates its callbacks. Safe when no session is open. */
    private fun stopCurrentSession() {
        val current = session
        session = null
        ++epoch
        advertising = false
        cancelWatchdog()
        if (current != null) runCatching { current.stop() }
    }

    /** A full-start failure (GATT registration or the listener): close everything and wait to start again. */
    private fun failCurrent(generation: Long) {
        if (generation != epoch || session == null) return
        stopCurrentSession()
        error = null
        scheduleRetry(RetryKind.FULL, epoch)
    }

    private fun scheduleRetry(kind: RetryKind, generation: Long) {
        val now = clock()
        val stable = successSinceMs?.let { now - it >= STABLE_MS } == true
        if (stable) failures = 0
        successSinceMs = null
        val index = failures.coerceIn(0, RETRY_DELAYS_MS.lastIndex)
        val base = RETRY_DELAYS_MS[index]
        failures = (failures + 1).coerceAtMost(RETRY_DELAYS_MS.size)
        val jitter = base / RETRY_JITTER_DIVISOR
        val delay = try {
            random(base - jitter, base + jitter).coerceAtLeast(0L)
        } catch (_: Exception) {
            base
        }
        cancelRetry()
        retrying = true
        retryHandle = try {
            scheduler.schedule(delay) { onRetry(kind, generation) }
        } catch (_: Exception) {
            null
        }
        if (retryHandle == null) retrying = false
    }

    private fun cancelRetry() {
        runCatching { retryHandle?.close() }
        retryHandle = null
    }

    private fun scheduleWatchdog(generation: Long) {
        cancelWatchdog()
        watchdogHandle = try {
            scheduler.schedule(SILENT_START_MS) { onSilentStart(generation) }
        } catch (_: Exception) {
            null
        }
    }

    private fun cancelWatchdog() {
        runCatching { watchdogHandle?.close() }
        watchdogHandle = null
    }

    /** Android never answered onServiceAdded or the advertising start: put that start away and try again now. */
    private fun onSilentStart(generation: Long) = synchronized(lock) {
        watchdogHandle = null
        if (generation != epoch || session == null || advertising) return@synchronized
        val request = wish.wanted
        if (request == null) return@synchronized
        stopCurrentSession()
        if (!radio.isEnabled()) {
            error = BleWish.OFF
            failures = 0
            successSinceMs = null
            return@synchronized
        }
        try {
            startRadio(request)
        } catch (_: BluetoothOff) {
            stopCurrentSession()
            error = BleWish.OFF
            failures = 0
            successSinceMs = null
        } catch (failure: Exception) {
            error = failure.message ?: "Bluetooth did not start again"
        }
    }

    private fun onRetry(kind: RetryKind, generation: Long) = synchronized(lock) {
        retryHandle = null
        if (generation != epoch) return@synchronized
        val request = wish.wanted
        if (request == null) {
            retrying = false
            return@synchronized
        }
        if (!radio.isEnabled()) {
            retrying = false
            stopCurrentSession()
            error = BleWish.OFF
            failures = 0
            successSinceMs = null
            return@synchronized
        }
        retrying = false
        when (kind) {
            RetryKind.FULL -> {
                if (session != null) return@synchronized // never a second start beside a running session
                try {
                    startRadio(request)
                } catch (_: BluetoothOff) {
                    stopCurrentSession()
                    error = BleWish.OFF
                    failures = 0
                    successSinceMs = null
                } catch (failure: Exception) {
                    error = failure.message ?: "Bluetooth did not start again"
                }
            }
            RetryKind.ADVERTISEMENT -> {
                val current = session
                if (current == null) {
                    try {
                        startRadio(request)
                    } catch (_: BluetoothOff) {
                        stopCurrentSession()
                        error = BleWish.OFF
                        failures = 0
                        successSinceMs = null
                    } catch (failure: Exception) {
                        error = failure.message ?: "Bluetooth did not start again"
                    }
                } else {
                    scheduleWatchdog(generation)
                    try {
                        current.startAdvertising()
                    } catch (_: Exception) {
                        // A synchronous exception counts as an advertising failure.
                        events.onAdvertisingFailed(generation, ADVERTISE_UNKNOWN_CODE)
                    }
                }
            }
        }
    }
}
