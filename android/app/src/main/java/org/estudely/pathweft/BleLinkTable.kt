package org.estudely.pathweft

import org.json.JSONObject
import java.io.Closeable
import java.net.InetSocketAddress
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong

internal sealed class BleLinkMode {
    data class Legacy(val nodePort: Int) : BleLinkMode()
    data class Protected(val adapterSocketPath: String, val expectedPeer: String? = null) : BleLinkMode()
}

/**
 * The phone's links: seat budgets, slot leases and bridges, shared by accepted links (the accept
 * loop) and dialled links (the central). Android wrappers stay in BleTransport; JVM tests attach
 * their own [BleRadioSocket] and local pipe factory.
 */
internal class BleLinkTable(
    private val slots: BleLinkSlots,
    private val budgets: BleLinkBudgets,
    private val connectLocal: (String) -> RawPipeStream,
    private val slotEvents: LiveLinks? = null,
    private val onSeatReleased: () -> Unit = {},
    private val lock: Any = Any(),
    private val trace: BleTrace = BleTrace(),
    private val clock: () -> Long = { 0L },
) {
    data class AttachedLink(
        val id: Long,
        val address: String,
        val slot: String,
        val origin: BleLinkBudgets.Origin,
    )

    data class LinkStatus(
        val id: Long,
        val address: String,
        val local: String,
        val slot: String,
        val inbound: Long,
        val outbound: Long,
        val origin: BleLinkBudgets.Origin = BleLinkBudgets.Origin.ACCEPTED,
        val ageMs: Long = 0,
        val inboundBytes: Long = 0,
        val outboundBytes: Long = 0,
    )

    sealed class AttachResult {
        data class Opened(val link: AttachedLink) : AttachResult()
        data class Refused(val error: String?) : AttachResult()
    }

    private inner class Link(
        val id: Long,
        val attached: AttachedLink,
        val seat: BleLinkBudgets.Ticket,
        val lease: BleLinkSlots.Lease,
        val mode: BleLinkMode,
        val onClosed: (AttachedLink, Long?) -> Unit,
    ) {
        @Volatile var bridge: Closeable? = null
        val inbound = AtomicLong()
        val outbound = AtomicLong()
        val inboundBytes = AtomicLong()
        val outboundBytes = AtomicLong()
        val openedMs = clock()
        @Volatile var opened = false
        val released = AtomicBoolean(false)
    }

    private val links = linkedMapOf<Long, Link>()
    private var nextLink = 0L

    /**
     * The one ownership transition for a link, exactly once: its close callback first, then
     * removing it from the table and releasing its seat and slot, then the current-central
     * re-check. Callbacks run outside the table lock. [alsoOn] is the slot of another link to the
     * same neighbour, if there is one.
     */
    private fun release(link: Link, alsoOn: String? = null) {
        // Decide under the lock (attach sets `opened` under it), so an opened link is always reported.
        val (opened, stays) = synchronized(lock) {
            if (!link.released.compareAndSet(false, true)) return
            link.opened to links.values.firstOrNull { it.attached.slot == alsoOn && !it.released.get() }?.id
        }
        // The close callback runs before the seat is freed (and outside the table lock), so the
        // dial policy has applied its retry gap or back-off before any other dial can take the seat.
        if (opened) {
            note("closed") {
                put("link", link.id).put("origin", link.attached.origin.name.lowercase())
                put("age_ms", clock() - link.openedMs)
                put("in_bytes", link.inboundBytes.get()).put("out_bytes", link.outboundBytes.get())
                put("reason", (link.bridge as? BleRawPipeBridge)?.endReason ?: "closed")
                put("second_link", stays != null)
            }
            runCatching { link.onClosed(link.attached, stays) }
        }
        synchronized(lock) {
            links.remove(link.id)
            budgets.release(link.seat)
            val freed = slots.release(link.lease)
            if (freed && link.mode is BleLinkMode.Legacy) slotEvents?.slotDown(link.lease.port)
            TestingTelemetry.recordBleOpenNow(budgets.total()) // testing telemetry (D-118, review N2)
        }
        runCatching { onSeatReleased() }
    }

    /** A note for test runs. It must never cost a link or a place, whatever goes wrong in it. */
    private fun note(what: String, details: JSONObject.() -> Unit) {
        runCatching { trace.add(what, details) }
    }

    fun isOpen(id: Long): Boolean = synchronized(lock) { links[id]?.released?.get() == false }

    /** [onClosed] also gets the id of the link through which the neighbour is still connected, or null. */
    fun attach(
        socket: BleRadioSocket,
        mode: BleLinkMode,
        origin: BleLinkBudgets.Origin,
        onClosed: (AttachedLink, Long?) -> Unit = { _, _ -> },
    ): AttachResult = synchronized(lock) {
        if (origin == BleLinkBudgets.Origin.DIALLED && mode !is BleLinkMode.Protected) {
            runCatching { socket.close() }
            return@synchronized AttachResult.Refused(null)
        }
        // Read before anything is claimed: if it fails there is nothing to give back.
        val address = try {
            socket.address
        } catch (failure: Exception) {
            runCatching { socket.close() }
            return@synchronized AttachResult.Refused(failure.message)
        }
        val seat = budgets.claim(origin)
        if (seat == null) {
            note("refused_full") { put("origin", origin.name.lowercase()).put("held", links.size) }
            runCatching { socket.close() }
            return@synchronized AttachResult.Refused(null)
        }
        val lease = slots.claim()
        if (lease == null) {
            budgets.release(seat)
            runCatching { socket.close() }
            return@synchronized AttachResult.Refused(null)
        }
        val id = ++nextLink
        val slotAddr = "127.0.0.1:${lease.port}"
        val attached = AttachedLink(id, address, slotAddr, origin)
        val link = Link(id, attached, seat, lease, mode, onClosed)
        try {
            when (mode) {
                is BleLinkMode.Legacy -> {
                    val bridge = BleFrameBridge(
                        socket.inputStream, socket.outputStream, socket,
                        InetSocketAddress("127.0.0.1", mode.nodePort),
                        { event -> when (event) {
                            "inbound" -> link.inbound.incrementAndGet()
                            "outbound" -> link.outbound.incrementAndGet()
                        } },
                        { release(link) },
                        bindPort = lease.port,
                    )
                    link.bridge = bridge
                    links[id] = link
                    bridge.start()
                    slotEvents?.slotUp(lease.port)
                }
                is BleLinkMode.Protected -> {
                    val bridge = BleRawPipeBridge(
                        socket.inputStream, socket.outputStream, socket,
                        { connectLocal(mode.adapterSocketPath) },
                        slot = slotAddr,
                        role = if (origin == BleLinkBudgets.Origin.ACCEPTED) "responder" else "initiator",
                        // Phones never pin a key on a dialled link (design E-40 section 6, N-1).
                        expectedPeer = if (origin == BleLinkBudgets.Origin.ACCEPTED) mode.expectedPeer else null,
                        event = { event -> when (event) {
                            "inbound" -> link.inbound.incrementAndGet()
                            "outbound" -> link.outbound.incrementAndGet()
                        } },
                        closed = { alsoOn -> release(link, alsoOn) },
                        moved = { inbound, count ->
                            (if (inbound) link.inboundBytes else link.outboundBytes).addAndGet(count.toLong())
                        },
                    )
                    link.bridge = bridge
                    links[id] = link
                    bridge.start()
                }
            }
            if (link.released.get()) {
                return@synchronized AttachResult.Refused("link closed while opening")
            }
            link.opened = true
            note("opened") {
                put("link", id).put("origin", origin.name.lowercase()).put("held", links.size)
            }
            AttachResult.Opened(attached)
        } catch (failure: Exception) {
            runCatching { link.bridge?.close() }
            release(link)
            runCatching { socket.close() }
            AttachResult.Refused(failure.message)
        }
    }

    fun snapshot(): List<LinkStatus> = synchronized(lock) {
        links.values.map { link ->
            LinkStatus(
                link.id,
                link.attached.address,
                link.attached.slot,
                link.attached.slot,
                link.inbound.get(),
                link.outbound.get(),
                link.attached.origin,
                clock() - link.openedMs,
                link.inboundBytes.get(),
                link.outboundBytes.get(),
            )
        }
    }

    fun closeAll() {
        val toClose = synchronized(lock) { links.values.toList() }
        toClose.asReversed().forEach { link ->
            runCatching { link.bridge?.close() }
            // Usually the bridge's closed callback has already done release(link). If another
            // thread was already inside bridge.close() and it returned early, take the same
            // one-way ownership transition here so seats and slots are free before this returns.
            release(link)
        }
    }
}
