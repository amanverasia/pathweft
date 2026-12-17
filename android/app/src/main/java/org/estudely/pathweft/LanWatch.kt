package org.estudely.pathweft

import android.content.Context
import android.content.BroadcastReceiver
import android.content.Intent
import android.content.IntentFilter
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.net.ConnectivityManager
import android.net.LinkProperties
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.net.wifi.WifiManager
import java.net.Inet4Address

/**
 * E-18: watches the phone's Wi-Fi and Ethernet networks and tells the node the one to announce itself on, so that it
 * finds the other Pathweft devices there by itself ([LanNetworks], [LanRequests]). Never mobile data and never a VPN.
 * It opens brief multicast windows: without it many phones drop what other devices announce.
 */
internal class LanWatch(context: Context, private val requests: LanRequests) {
    private val connectivity = context.getSystemService(ConnectivityManager::class.java)
    private val lock: LanMulticastLock? = try {
        context.applicationContext.getSystemService(WifiManager::class.java)
            ?.createMulticastLock("pathweft-lan")?.apply { setReferenceCounted(false) }
            ?.let { lock -> LanMulticastLock({ lock.isHeld }, lock::acquire, lock::release) }
    } catch (_: RuntimeException) { null }
    private val app = context.applicationContext
    private val handler = Handler(Looper.getMainLooper())
    private val windows = LanWindows(
        { System.currentTimeMillis() },
        { task, delay -> handler.postDelayed(task, delay) },
        { handler.removeCallbacks(it) },
        { lock?.update(it) },
    )
    private var selected: Network? = null
    private var address: String? = null
    private val receiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            if (intent.action == Intent.ACTION_USER_PRESENT) windows.open()
        }
    }
    private val seen = HashMap<Network, LanNetworks.Seen>()
    private var callback: ConnectivityManager.NetworkCallback? = null

    /** On while the node runs with "Find routes automatically" and Protected Links ([NodeSwitches.lanEnabled]). */
    @Synchronized fun setEnabled(on: Boolean) {
        requests.setEnabled(on)
        if (on && callback == null) watch()
        else if (!on && callback != null) {
            callback?.let { runCatching { connectivity?.unregisterNetworkCallback(it) } }
            runCatching { app.unregisterReceiver(receiver) }
            callback = null
            seen.clear()
            update()
        }
    }

    private fun watch() {
        val request = NetworkRequest.Builder()
            .addTransportType(NetworkCapabilities.TRANSPORT_WIFI)
            .addTransportType(NetworkCapabilities.TRANSPORT_ETHERNET)
            .addCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN)
            // A Wi-Fi without internet counts, too: that is where it matters most.
            .removeCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
            .build()
        val watching = object : ConnectivityManager.NetworkCallback() {
            override fun onCapabilitiesChanged(network: Network, capabilities: NetworkCapabilities) = changed(this, network) {
                it.withAndroidCapabilities(capabilities::hasTransport, capabilities::hasCapability)
            }

            override fun onLinkPropertiesChanged(network: Network, properties: LinkProperties) = changed(this, network) {
                it.copy(addresses = properties.linkAddresses.mapNotNull { link ->
                    (link.address as? Inet4Address)?.let { address ->
                        LanNetworks.Address(address.address.map { byte -> byte.toInt() and 0xff }, link.prefixLength)
                    }
                })
            }

            override fun onLost(network: Network) = changed(this, network) { null }
        }
        try {
            connectivity?.registerNetworkCallback(request, watching)
            callback = watching
            val filter = IntentFilter(Intent.ACTION_USER_PRESENT)
            runCatching {
                if (Build.VERSION.SDK_INT >= 33) {
                    app.registerReceiver(receiver, filter, Context.RECEIVER_NOT_EXPORTED)
                } else {
                    app.registerReceiver(receiver, filter)
                }
            }
        } catch (_: RuntimeException) {
            // Too many callbacks or no permission: the phone then finds nobody on the Wi-Fi, Bluetooth still works.
        }
    }

    /** What Android reported about [network]; null: it is gone. A late report of an earlier watch is ignored. */
    @Synchronized private fun changed(
        from: ConnectivityManager.NetworkCallback, network: Network, change: (LanNetworks.Seen) -> LanNetworks.Seen?,
    ) {
        if (from !== callback) return
        val next = change(seen[network] ?: LanNetworks.Seen())
        if (next == null) seen.remove(network) else seen[network] = next
        update()
    }

    private fun update() {
        val chosen = LanNetworks.choose(seen.values)
        val network = if (chosen == null) null else seen.entries
            .filter { LanNetworks.choose(listOf(it.value)) == chosen }
            .minWithOrNull(compareBy({ !it.value.wifi }, { it.key.networkHandle }))?.key
        if (selected == network && address == chosen) return
        if (selected != network && address == chosen) requests.network(null)
        selected = network
        address = chosen
        requests.network(chosen)
        windows.network(network != null && seen[network]?.wifi == true)
    }
}

internal fun LanNetworks.Seen.withAndroidCapabilities(
    hasTransport: (Int) -> Boolean,
    hasCapability: (Int) -> Boolean,
): LanNetworks.Seen = copy(
    wifi = hasTransport(NetworkCapabilities.TRANSPORT_WIFI),
    ethernet = hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET),
    vpn = hasTransport(NetworkCapabilities.TRANSPORT_VPN) ||
        !hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN),
)

/** Align periodic windows across phones without scheduling a wakeup from deep sleep. */
internal class LanWindows(
    private val now: () -> Long,
    private val schedule: (Runnable, Long) -> Unit,
    private val cancel: (Runnable) -> Unit,
    private val hold: (Boolean) -> Unit,
) {
    private var enabled = false
    private val close = Runnable { synchronized(this) { hold(false) } }
    private val periodic = Runnable { tick() }

    @Synchronized fun network(wifi: Boolean) {
        enabled = wifi
        cancel(periodic)
        cancel(close)
        if (wifi) tick() else hold(false)
    }

    @Synchronized private fun tick() {
        if (!enabled) return
        open()
        val period = 180_000L
        schedule(periodic, period - Math.floorMod(now(), period))
    }

    @Synchronized fun open() {
        if (!enabled) return
        cancel(close)
        hold(true)
        schedule(close, 30_000L)
    }
}

/** Pair lock acquisition and release even if several events overlap. */
internal class LanMulticastLock(
    private val isHeld: () -> Boolean,
    private val acquire: () -> Unit,
    private val release: () -> Unit,
) {
    fun update(named: Boolean) {
        try {
            val held = isHeld()
            if (named && !held) acquire()
            if (!named && held) release()
        } catch (_: RuntimeException) { }
    }
}
