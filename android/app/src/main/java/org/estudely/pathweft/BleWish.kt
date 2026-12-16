package org.estudely.pathweft

/** How the owner started Bluetooth: the kind of link, and whether this phone may dial others. */
internal data class BleStart(val mode: BleLinkMode, val central: Boolean)

/** The phone's Bluetooth is switched off. */
internal class BluetoothOff : IllegalStateException("Turn on Bluetooth first")

/**
 * Remembers that the owner wants to listen over Bluetooth, until they stop it. Android ends every link when Bluetooth
 * is switched off, so the same start runs again once it is back on. The caller holds its lock during every call.
 */
internal class BleWish(
    private val start: (BleStart) -> Unit,
    private val stop: () -> Unit,
    private val listening: () -> Boolean,
) {
    var wanted: BleStart? = null
        private set

    /** The owner starts Bluetooth. If that fails, they see why, and an earlier wish stays as it was. */
    fun begin(request: BleStart) {
        start(request)
        wanted = request
    }

    /** The network started again, perhaps with other settings. Returns the problem to show, or null. */
    fun renew(request: BleStart): String? {
        wanted = request
        return resume()
    }

    fun end() {
        wanted = null
        stop()
    }

    /** Bluetooth went off. Returns what to show, or null when nobody is waiting for it. */
    fun switchedOff(): String? {
        if (wanted == null) return null
        if (listening()) stop()
        return OFF
    }

    /** Start again as the owner did. Returns the problem to show, or null. */
    fun resume(): String? {
        val request = wanted ?: return null
        if (listening()) return null
        return try {
            start(request)
            null
        } catch (_: BluetoothOff) {
            OFF
        } catch (failure: Exception) {
            failure.message ?: "Bluetooth did not start again"
        }
    }

    companion object {
        const val OFF = "Bluetooth is off. Pathweft listens again when you turn it on."
    }
}
