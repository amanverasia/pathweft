package org.estudely.pathweft

/**
 * Pure, JVM-testable owner of the phone's link table, current central and rolling scan-start
 * history. BleTransport keeps one for the lifetime of the process and delegates the non-Android
 * parts of accepted-link attachment, central ownership and shutdown to it.
 */
internal class BleLinkHost(
    val lock: Any = Any(),
    private val connectLocal: (String) -> RawPipeStream,
    private val slotEvents: LiveLinks? = null,
    val limits: BleLinkLimits = BleLinkLimits.SHIPPED,
    /** Kept when a host is made again with other limits, so that Android's scan limit still holds. */
    val scanStartHistory: BleScanStartHistory = BleScanStartHistory(),
    val trace: BleTrace = BleTrace(),
    clock: () -> Long = { 0L },
) {
    val budgets = BleLinkBudgets(limits)
    val slots = BleLinkSlots(limits.total)
    val table = BleLinkTable(
        slots, budgets,
        connectLocal = connectLocal,
        slotEvents = slotEvents,
        onSeatReleased = { onSeatReleased() },
        lock = lock,
        trace = trace,
        clock = clock,
    )
    private var central: BleCentral? = null

    fun currentCentral(): BleCentral? = synchronized(lock) { central }

    fun setCentral(newCentral: BleCentral?) {
        synchronized(lock) { central = newCentral }
    }

    /**
     * Attaches an accepted socket. The dial policy hears `linkAccepted` only after the table has
     * claimed a seat and started the bridge, and the id is registered under the shared lock
     * before its close callback can run. A refused socket leaves the policy untouched.
     */
    fun attachAccepted(socket: BleRadioSocket, mode: BleLinkMode): BleLinkTable.AttachResult =
        synchronized(lock) {
            val current = central
            var acceptedId: Long? = null
            val result = table.attach(socket, mode, BleLinkBudgets.Origin.ACCEPTED) { _, _ ->
                synchronized(lock) {
                    val id = acceptedId
                    if (id != null) current?.acceptedLinkClosed(id)
                }
            }
            when (result) {
                is BleLinkTable.AttachResult.Opened -> {
                    acceptedId = current?.linkAccepted(socket.address)
                    current?.onLinkChanged()
                    result
                }
                is BleLinkTable.AttachResult.Refused -> result
            }
        }

    /**
     * Stops the current central and closes every link. This is the JVM-reachable part of
     * BleTransport.stop(), including the Bluetooth-off path. Later releases from old bridges
     * cannot reach the stopped central; any release that happens while a new central is current
     * notifies that current central through [onSeatReleased].
     */
    fun shutdown() {
        val current = synchronized(lock) {
            val value = central
            central = null
            value
        }
        current?.let { runCatching { it.stop() } }
        table.closeAll()
    }

    private fun onSeatReleased() {
        synchronized(lock) { central?.onLinkChanged() }
    }
}
