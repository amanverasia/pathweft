package org.estudely.pathweft

import android.annotation.SuppressLint
import android.bluetooth.BluetoothAdapter
import android.bluetooth.BluetoothSocket
import android.os.Build
import java.io.Closeable
import java.io.InputStream
import java.io.OutputStream
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicReference
import kotlin.concurrent.thread

/** One Bluetooth LE L2CAP radio socket; [AndroidBleRadioSocket] wraps Android's BluetoothSocket. */
internal interface BleRadioSocket : Closeable {
    val address: String
    val inputStream: InputStream
    val outputStream: OutputStream
    /** Blocking connect, like BluetoothSocket.connect(); closing the socket aborts it. */
    fun connect()
}

/** Creates an unconnected L2CAP channel; the dialler calls [BleRadioSocket.connect]. */
internal interface BleL2capConnector {
    fun open(address: String, psm: Int): BleRadioSocket
}

@SuppressLint("MissingPermission") // BleTransport checks BLUETOOTH_CONNECT before the central starts.
internal class AndroidBleL2capConnector(private val adapter: BluetoothAdapter) : BleL2capConnector {
    override fun open(address: String, psm: Int): BleRadioSocket {
        if (Build.VERSION.SDK_INT < 29) error("Bluetooth links need Android 10 or later")
        val device = adapter.getRemoteDevice(address)
        val socket = device.createInsecureL2capChannel(psm)
        return AndroidBleRadioSocket(socket)
    }
}

@SuppressLint("MissingPermission")
internal class AndroidBleRadioSocket(private val socket: BluetoothSocket) : BleRadioSocket {
    override val address: String get() = socket.remoteDevice.address
    override val inputStream: InputStream get() = socket.inputStream
    override val outputStream: OutputStream get() = socket.outputStream
    override fun connect() { socket.connect() }
    override fun close() { runCatching { socket.close() } }
}

internal sealed class BleDialResult {
    class Connected(val socket: BleRadioSocket) : BleDialResult()
    /** `timedOut` is true only when the dialler's own timer fired (review F1); never guess it from `reason`. */
    data class Failed(val reason: String, val timedOut: Boolean = false) : BleDialResult()
}

/** The central's one-dial-at-a-time interface; [BleL2capDialer] is the production implementation. */
internal interface BleDialer {
    /** Starts one dial; [callback] receives exactly one result unless [cancel] stops it first. */
    fun dial(address: String, psm: Int, callback: (BleDialResult) -> Unit)
    /** Cancels a dial in progress and closes its socket; a later connect success is closed, not delivered. */
    fun cancel()
}

/** Wraps a blocking L2CAP connect with the 20 s limit (design E-40 section 4). Pure JDK. */
internal class BleL2capDialer(
    private val connector: BleL2capConnector,
    private val scheduler: BleScheduler,
    private val timeoutMs: Long = DIAL_TIMEOUT_MS,
) : BleDialer {
    companion object {
        const val DIAL_TIMEOUT_MS = 20_000L
    }

    private class Attempt(
        val id: Long,
        val address: String,
        val psm: Int,
        val callback: (BleDialResult) -> Unit,
    ) {
        val finished = AtomicBoolean(false)
        val socket = AtomicReference<BleRadioSocket?>(null)
        @Volatile var timeoutHandle: Closeable? = null
        @Volatile var worker: Thread? = null
        @Volatile var cancelled = false
    }

    private val lock = Any()
    private var nextId = 0L
    private var current: Attempt? = null

    init {
        require(timeoutMs > 0) { "dial timeout must be positive" }
    }

    override fun dial(address: String, psm: Int, callback: (BleDialResult) -> Unit) {
        val attempt = synchronized(lock) {
            current?.let { cancelAttempt(it) }
            val created = Attempt(++nextId, address, psm, callback)
            current = created
            created
        }
        val worker = thread(start = false, isDaemon = true, name = "pathweft-ble-dial") {
            runAttempt(attempt)
        }
        attempt.worker = worker
        synchronized(lock) {
            if (current !== attempt || attempt.cancelled) return
            attempt.timeoutHandle = try {
                scheduler.schedule(timeoutMs) { onTimeout(attempt) }
            } catch (_: Exception) {
                null
            }
            worker.start()
        }
    }

    override fun cancel() {
        val attempt = synchronized(lock) {
            val active = current
            current = null
            active
        }
        if (attempt != null) cancelAttempt(attempt)
    }

    private fun cancelAttempt(attempt: Attempt) {
        synchronized(lock) {
            attempt.cancelled = true
            if (current === attempt) current = null
            attempt.timeoutHandle?.let { runCatching { it.close() } }
            attempt.timeoutHandle = null
        }
        if (attempt.finished.compareAndSet(false, true)) {
            attempt.worker?.interrupt()
        }
        val socket = attempt.socket.getAndSet(null)
        if (socket != null) runCatching { socket.close() }
    }

    private fun runAttempt(attempt: Attempt) {
        var opened: BleRadioSocket? = null
        try {
            if (attempt.cancelled) return
            val socket = connector.open(attempt.address, attempt.psm)
            opened = socket
            attempt.socket.set(socket)
            if (attempt.cancelled || attempt.finished.get()) {
                attempt.socket.compareAndSet(socket, null)
                runCatching { socket.close() }
                return
            }
            socket.connect()
            if (attempt.cancelled || attempt.finished.get()) {
                attempt.socket.compareAndSet(socket, null)
                runCatching { socket.close() }
                return
            }
            finish(attempt, BleDialResult.Connected(socket))
        } catch (failure: Exception) {
            val socket = opened
            if (socket != null) {
                attempt.socket.compareAndSet(socket, null)
                runCatching { socket.close() }
            }
            if (!attempt.cancelled && !attempt.finished.get()) {
                finish(attempt, BleDialResult.Failed(failure.message ?: "Bluetooth dial failed"))
            }
        }
    }

    private fun onTimeout(attempt: Attempt) {
        if (attempt.cancelled) return
        if (!attempt.finished.compareAndSet(false, true)) return
        var deliver = true
        synchronized(lock) {
            if (attempt.cancelled) deliver = false
            if (current === attempt) current = null
            attempt.timeoutHandle = null
        }
        attempt.worker?.interrupt()
        val socket = attempt.socket.getAndSet(null)
        if (socket != null) runCatching { socket.close() }
        if (!deliver) return
        try {
            attempt.callback(BleDialResult.Failed("Timed out after $timeoutMs ms", timedOut = true))
        } catch (_: Exception) {
        }
    }

    private fun finish(attempt: Attempt, result: BleDialResult) {
        if (!attempt.finished.compareAndSet(false, true)) {
            (result as? BleDialResult.Connected)?.let { connected -> runCatching { connected.socket.close() } }
            return
        }
        var deliver: BleDialResult? = result
        synchronized(lock) {
            if (current === attempt) current = null
            if (attempt.cancelled) deliver = null
            attempt.timeoutHandle?.let { runCatching { it.close() } }
            attempt.timeoutHandle = null
        }
        val connected = deliver as? BleDialResult.Connected
        if (connected != null) attempt.socket.compareAndSet(connected.socket, null)
        val outcome = deliver
        if (outcome == null) {
            (result as? BleDialResult.Connected)?.let { connected -> runCatching { connected.socket.close() } }
            return
        }
        if (outcome is BleDialResult.Connected && attempt.cancelled) {
            runCatching { outcome.socket.close() }
            return
        }
        try {
            attempt.callback(outcome)
        } catch (_: Exception) {
            if (outcome is BleDialResult.Connected) runCatching { outcome.socket.close() }
        }
    }
}
