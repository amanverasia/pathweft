package org.estudely.pathweft

import android.app.Activity
import android.app.Application
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.telephony.TelephonyManager
import org.json.JSONObject
import java.util.concurrent.Executor

internal data class InternetCapabilities(
    val handle: String? = null, val validated: Boolean = false, val captive: Boolean = false,
    val suspended: Boolean = false, val blocked: Boolean = false, val cellular: Boolean = false,
    val metered: Boolean = true, val vpn: Boolean = false, val roaming: Boolean = false,
) {
    fun facts(api: Int, legacyRoaming: () -> Boolean) = JSONObject()
        .put("available", handle != null).put("handle", handle ?: "0")
        .put("validated", validated).put("captive", captive).put("suspended", api >= 28 && suspended)
        .put("blocked", blocked).put("cellular", cellular).put("metered", metered || api < 28 && vpn)
        // Below API 28 a VPN hides the cellular transport, so ask telephony then too.
        .put("roaming", if (api >= 28) roaming else (cellular || vpn) && legacyRoaming())
}

/** One scheduled flush per burst, always sending the latest capabilities. */
internal class InternetBatch {
    private var pending = false
    fun changed(schedule: (Long) -> Boolean) {
        if (!pending) pending = schedule(2000)
    }
    fun flushed() { pending = false }
}

internal class InternetNetwork(private val app: Application, private val worker: Executor,
    private val report: (JSONObject) -> Unit) {
    private val manager = app.getSystemService(ConnectivityManager::class.java)
    private val handler = Handler(Looper.getMainLooper())
    @Volatile private var current: Watch? = null

    // Invalidate the bridge's cached network before another host can start.
    @Synchronized fun setEnabled(enabled: Boolean) {
        if (enabled == (current != null)) return
        val old = current
        current = null
        if (old != null) {
            runCatching { manager.unregisterNetworkCallback(old) }
            handler.removeCallbacks(old)
            report(InternetCapabilities().facts(Build.VERSION.SDK_INT) { true })
        }
        if (enabled) {
            val watch = Watch()
            current = watch
            // There may be no default network, in which case Android sends no callbacks at all.
            worker.execute {
                synchronized(this) {
                    if (current === watch) report(InternetCapabilities().facts(Build.VERSION.SDK_INT) { true })
                }
            }
            try { manager.registerDefaultNetworkCallback(watch, handler) }
            catch (_: RuntimeException) { current = null }
        }
    }

    private inner class Watch : ConnectivityManager.NetworkCallback(), Runnable {
        private var network: Network? = null
        private var caps = InternetCapabilities()
        private val batch = InternetBatch()
        override fun onAvailable(network: Network) {
            this.network = network
            caps = InternetCapabilities(blocked = Build.VERSION.SDK_INT >= 29)
            schedule()
        }
        override fun onCapabilitiesChanged(network: Network, c: NetworkCapabilities) {
            if (this.network != network) return
            caps = InternetCapabilities(network.networkHandle.toString(),
                c.hasCapability(NetworkCapabilities.NET_CAPABILITY_VALIDATED),
                c.hasCapability(NetworkCapabilities.NET_CAPABILITY_CAPTIVE_PORTAL),
                Build.VERSION.SDK_INT >= 28 && !c.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_SUSPENDED),
                caps.blocked, c.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR),
                !c.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_METERED),
                c.hasTransport(NetworkCapabilities.TRANSPORT_VPN),
                Build.VERSION.SDK_INT >= 28 && !c.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_ROAMING))
            schedule()
        }
        override fun onBlockedStatusChanged(network: Network, blocked: Boolean) {
            if (this.network != network) return
            caps = caps.copy(blocked = blocked)
            schedule()
        }
        override fun onLost(network: Network) {
            if (this.network != network) return
            this.network = null
            caps = InternetCapabilities()
            schedule()
        }
        private fun schedule() {
            if (current === this) batch.changed { handler.postDelayed(this, it) }
        }
        override fun run() {
            batch.flushed()
            val captured = caps
            worker.execute {
                val facts = captured.facts(Build.VERSION.SDK_INT) {
                    runCatching { app.getSystemService(TelephonyManager::class.java).isNetworkRoaming }.getOrDefault(true)
                }
                synchronized(this@InternetNetwork) { if (current === this) report(facts) }
            }
        }
    }
}

internal object InternetResume : Application.ActivityLifecycleCallbacks {
    override fun onActivityResumed(activity: Activity) {
        if (activity is GroupChatActivity) NodeController.internetSync()
    }
    override fun onActivityStarted(activity: Activity) {}
    override fun onActivityStopped(activity: Activity) {}
    override fun onActivityCreated(activity: Activity, state: Bundle?) {}
    override fun onActivityPaused(activity: Activity) {}
    override fun onActivityDestroyed(activity: Activity) {}
    override fun onActivitySaveInstanceState(activity: Activity, state: Bundle) {}
}
