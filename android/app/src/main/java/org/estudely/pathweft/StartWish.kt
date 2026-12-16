package org.estudely.pathweft

/** What the owner switched on. */
internal data class Wanted(val network: Boolean = false, val bluetooth: Boolean = false)

/** How often the owner had stopped the network and Bluetooth at the moment when a start was asked for. */
internal data class Asked(val networkStops: Int, val bluetoothStops: Int)

/**
 * Remembers across the end of the process what the owner switched on, so that Pathweft starts again by itself after a
 * restart of the phone, an update or Android closing the app (E-54, D-55). A start is remembered once it worked, and
 * forgotten only when the owner stops it, never because the process ended. [save] says whether the change reached
 * the disk.
 *
 * A start can wait for seconds before it runs. So it takes [asked] along. After a stop by the owner in between it does
 * not count any more.
 */
internal class StartWish(private var wanted: Wanted, private val save: (Wanted) -> Boolean) {
    private var stops = Asked(0, 0)
    private var saved = true

    @Synchronized fun asked(): Asked = stops

    @Synchronized fun networkCounts(asked: Asked): Boolean = asked.networkStops == stops.networkStops

    @Synchronized fun bluetoothCounts(asked: Asked): Boolean = asked == stops

    @Synchronized fun networkStarted(asked: Asked) {
        if (networkCounts(asked)) change(wanted.copy(network = true))
    }

    @Synchronized fun bluetoothStarted(asked: Asked) {
        if (bluetoothCounts(asked)) change(Wanted(network = true, bluetooth = true))
    }

    @Synchronized fun bluetoothStopped() {
        stops = stops.copy(bluetoothStops = stops.bluetoothStops + 1)
        change(wanted.copy(bluetooth = false))
    }

    /** Stopping the network also ends the wish for Bluetooth. */
    @Synchronized fun networkStopped() {
        stops = Asked(stops.networkStops + 1, stops.bluetoothStops + 1)
        change(Wanted())
    }

    /** Whether Bluetooth is wanted but not listening or waiting for the adapter ([waiting]). The network must be running. */
    @Synchronized fun bluetoothToBringBack(waiting: Boolean): Boolean = wanted.network && wanted.bluetooth && !waiting

    private fun change(next: Wanted) {
        if (next == wanted && saved) return
        wanted = next
        saved = save(next)
    }
}
