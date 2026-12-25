package org.estudely.pathweft

import android.net.LocalSocket
import android.net.LocalSocketAddress
import org.json.JSONObject
import java.io.Closeable
import java.io.DataInputStream
import java.io.InputStream
import java.io.OutputStream
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicReference
import kotlin.concurrent.thread

/** Bidirectional local byte stream connected to `pathweft-node`'s private `adapter_socket`. */
internal interface RawPipeStream : Closeable {
    val inputStream: InputStream
    val outputStream: OutputStream
    fun shutdownOutput() {}
}

/** Connect to `pathweft-node`'s `0600` filesystem Unix domain socket with zero idle read timeout. */
internal fun connectLocalSocketPipe(socketPath: String): RawPipeStream {
    require(socketPath.isNotBlank()) { "adapter_socket path must not be blank" }
    val socket = LocalSocket(LocalSocket.SOCKET_STREAM)
    try {
        socket.connect(LocalSocketAddress(socketPath, LocalSocketAddress.Namespace.FILESYSTEM))
    } catch (failure: Exception) {
        runCatching { socket.close() }
        throw failure
    }
    return object : RawPipeStream {
        override val inputStream: InputStream = socket.inputStream
        override val outputStream: OutputStream = socket.outputStream
        override fun shutdownOutput() {
            runCatching { socket.shutdownOutput() }
        }
        override fun close() {
            runCatching { socket.shutdownInput() }
            runCatching { socket.shutdownOutput() }
            runCatching { socket.close() }
        }
    }
}

/**
 * Pure raw-pipe adapter for `protected_links: true`: connects to `adapter_socket`, sends one
 * strict `AdapterAttach` v1 JSON header (`u32-BE` length + JSON), then copies raw stream bytes
 * bidirectionally with zero cryptographic code or frame parsing.
 *
 * When a link that this phone dialled is over, it asks the node once, on a connection of its own,
 * whether the neighbour is still connected through another link (E-40). [closed] gets the slot of
 * that link, or null.
 */
internal class BleRawPipeBridge(
    private val radioInput: InputStream,
    private val radioOutput: OutputStream,
    private val radio: Closeable,
    private val connectLocal: () -> RawPipeStream,
    val slot: String,
    private val role: String = "responder",
    private val expectedPeer: String? = null,
    private val event: (String) -> Unit,
    private val closed: (alsoOn: String?) -> Unit,
    private val localTimeoutMs: Long = LOCAL_TIMEOUT_MS,
    private val radioWriteTimeoutMs: Long = RADIO_WRITE_TIMEOUT_MS,
    private val kind: String = "ble",
    private val transport: String? = null,
    /** Bytes that crossed the radio: true for received ones. */
    private val moved: (inbound: Boolean, count: Int) -> Unit = { _, _ -> },
) : Closeable {
    companion object {
        const val ADAPTER_PROTOCOL_VERSION = 1
        const val MAX_ATTACH_HEADER_BYTES = 1024
        const val CHUNK_BYTES = 8192
        const val LOCAL_TIMEOUT_MS = 2_000L
        const val RADIO_WRITE_TIMEOUT_MS = 10_000L

        fun validateSlot(slot: String) {
            require(slot.length in 1..64 && slot.all { it.code in 0x21..0x7e }) {
                "adapter slot must be 1..64 printable ASCII non-whitespace characters"
            }
        }

        fun validateExpectedPeer(peer: String) {
            require(
                peer.length == 128 &&
                    peer.all { it in '0'..'9' || it in 'a'..'f' },
            ) { "expected_peer must be 128 lowercase hex characters" }
            require(
                !peer.substring(0, 64).all { it == '0' } &&
                    !peer.substring(64, 128).all { it == '0' },
            ) { "expected_peer must not have an all-zero encryption or signing key" }
        }

        fun encodeAttachHeader(
            role: String,
            slot: String,
            expectedPeer: String? = null,
            kind: String = "ble",
            transport: String? = null,
        ): ByteArray {
            require(role == "initiator" || role == "responder") {
                "adapter role must be initiator or responder"
            }
            require(kind == "ble" || kind == "direct_wifi") {
                "adapter link kind must be ble or direct_wifi"
            }
            if (transport != null) {
                require(kind == "direct_wifi") {
                    "adapter transport is only valid for direct_wifi links"
                }
                require(transport == "wifi_aware" || transport == "wifi_direct") {
                    "adapter transport must be wifi_aware or wifi_direct"
                }
            }
            validateSlot(slot)
            if (expectedPeer != null) validateExpectedPeer(expectedPeer)
            val json = JSONObject()
                .put("adapter", ADAPTER_PROTOCOL_VERSION)
                .put("role", role)
                .put("kind", kind)
                .put("slot", slot)
            if (expectedPeer != null) {
                json.put("expected_peer", expectedPeer)
            }
            if (transport != null) {
                json.put("transport", transport)
            }
            return encode(json)
        }

        fun encodeEnded(slot: String): ByteArray =
            encode(JSONObject().put("adapter", ADAPTER_PROTOCOL_VERSION).put("ended", slot))

        private fun encode(json: JSONObject): ByteArray {
            val body = json.toString().toByteArray(Charsets.UTF_8)
            require(body.size in 1..MAX_ATTACH_HEADER_BYTES) {
                "adapter attach header size ${body.size} outside 1..$MAX_ATTACH_HEADER_BYTES"
            }
            val packet = ByteArray(4 + body.size)
            packet[0] = ((body.size ushr 24) and 0xff).toByte()
            packet[1] = ((body.size ushr 16) and 0xff).toByte()
            packet[2] = ((body.size ushr 8) and 0xff).toByte()
            packet[3] = (body.size and 0xff).toByte()
            System.arraycopy(body, 0, packet, 4, body.size)
            return packet
        }
    }

    private val attachPacket = encodeAttachHeader(role, slot, expectedPeer, kind, transport)
    private val stopping = AtomicBoolean(false)
    private val localRef = AtomicReference<RawPipeStream?>(null)
    @Volatile private var alsoOn: String? = null
    private val why = AtomicReference<String?>(null)
    /** Why the link ended, for test runs; the first cause counts. */
    val endReason: String get() = why.get() ?: "closed_here"
    private val factory = Executors.defaultThreadFactory()
    private val watchdog = Executors.newSingleThreadScheduledExecutor { task ->
        factory.newThread(task).apply {
            name = "pathweft-rawpipe-watchdog"
            isDaemon = true
        }
    }

    init {
        require(localTimeoutMs > 0 && radioWriteTimeoutMs > 0)
    }

    fun start() {
        thread(name = "pathweft-ble-raw-in", isDaemon = true) {
            val currentThread = Thread.currentThread()
            val pipe: RawPipeStream
            try {
                val attachDeadline = watchdog.schedule({
                    currentThread.interrupt()
                    close()
                }, localTimeoutMs, TimeUnit.MILLISECONDS)
                try {
                    val connected = connectLocal()
                    localRef.set(connected)
                    if (stopping.get()) {
                        localRef.compareAndSet(connected, null)
                        runCatching { connected.close() }
                        return@thread
                    }
                    connected.outputStream.write(attachPacket)
                    connected.outputStream.flush()
                    pipe = connected
                } finally {
                    attachDeadline.cancel(false)
                }
            } catch (_: Exception) {
                if (!stopping.get()) { because("attach_failed"); event("attach_failed") }
                close()
                return@thread
            }

            if (stopping.get()) {
                close()
                return@thread
            }
            event("link_up")

            // Local -> radio.
            thread(name = "pathweft-ble-raw-out", isDaemon = true) {
                val outBuf = ByteArray(CHUNK_BYTES)
                try {
                    while (!stopping.get()) {
                        val n = pipe.inputStream.read(outBuf)
                        if (n <= 0) {
                            because("node_closed")
                            break
                        }
                        val deadline = watchdog.schedule({ because("radio_write_stalled"); close() },
                            radioWriteTimeoutMs, TimeUnit.MILLISECONDS)
                        try {
                            radioOutput.write(outBuf, 0, n)
                            radioOutput.flush()
                            moved(false, n)
                            event("outbound")
                        } finally {
                            deadline.cancel(false)
                        }
                    }
                } catch (failure: Exception) {
                    if (!stopping.get()) {
                        because("radio_write_failed: " + BleTrace.clean(failure.message))
                        event("link_write_failed")
                    }
                } finally {
                    finish()
                }
            }

            // Radio -> local.
            val inBuf = ByteArray(CHUNK_BYTES)
            try {
                while (!stopping.get()) {
                    val n = radioInput.read(inBuf)
                    if (n <= 0) {
                        because("radio_closed")
                        pipe.shutdownOutput()
                        break
                    }
                    moved(true, n)
                    val deadline = watchdog.schedule({ because("node_stalled"); close() },
                        localTimeoutMs, TimeUnit.MILLISECONDS)
                    try {
                        pipe.outputStream.write(inBuf, 0, n)
                        pipe.outputStream.flush()
                        event("inbound")
                    } finally {
                        deadline.cancel(false)
                    }
                }
            } catch (failure: Exception) {
                if (!stopping.get()) {
                    because("radio_read_failed: " + BleTrace.clean(failure.message))
                    event("link_read_failed")
                }
            } finally {
                finish()
            }
        }
    }

    private fun because(reason: String) { why.compareAndSet(null, reason) }

    /** The link is over, on one side or the other. */
    private fun finish() {
        if (role == "initiator" && !stopping.get()) askNode()?.let { alsoOn = it }
        close()
    }

    private fun askNode(): String? = runCatching {
        connectLocal().use { pipe ->
            val deadline = watchdog.schedule({ pipe.close() }, localTimeoutMs, TimeUnit.MILLISECONDS)
            try {
                pipe.outputStream.write(encodeEnded(slot))
                pipe.outputStream.flush()
                val input = DataInputStream(pipe.inputStream)
                val length = input.readInt()
                require(length in 1..MAX_ATTACH_HEADER_BYTES)
                val answer = JSONObject(String(ByteArray(length).also(input::readFully), Charsets.UTF_8))
                if (answer.isNull("also_on")) null else answer.getString("also_on")
            } finally {
                deadline.cancel(false)
            }
        }
    }.getOrNull()

    override fun close() {
        if (!stopping.compareAndSet(false, true)) return
        watchdog.shutdownNow()
        localRef.getAndSet(null)?.let { runCatching { it.close() } }
        runCatching { radio.close() }
        closed(alsoOn)
    }
}
