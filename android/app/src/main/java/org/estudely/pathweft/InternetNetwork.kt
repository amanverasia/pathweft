package org.estudely.pathweft

import android.app.Activity
import android.app.Application
import android.net.ConnectivityManager
import android.net.LinkProperties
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
    val wifi: Boolean = false,
) {
    // iroh trial (D-97) step 3: `direct` is the nested object of section 4.1,
    // built by DirectNetwork.facts; null leaves it out (below API 31,
    // without a network, and in the reports of setEnabled).
    fun facts(api: Int, legacyRoaming: () -> Boolean, direct: JSONObject? = null) = JSONObject()
        .put("available", handle != null).put("handle", handle ?: "0")
        .put("validated", validated).put("captive", captive).put("suspended", api >= 28 && suspended)
        .put("blocked", blocked).put("cellular", cellular).put("metered", metered || api < 28 && vpn)
        // Below API 28 a VPN hides the cellular transport, so ask telephony then too.
        .put("roaming", if (api >= 28) roaming else (cellular || vpn) && legacyRoaming())
        // Below API 31 there is no `direct` object; Wi-Fi is reported top-level for loading
        // contacts' pages ahead (D-152) without turning on the direct test on those phones.
        .apply { if (api < 31) put("wifi", wifi) }
        .apply { if (direct != null) put("direct", direct) }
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
    // iroh trial (D-97): one counter for the process, shared by every Watch,
    // so a restarted node never sees an old number again (section 4.2).
    private val directChanges = DirectChanges()
    @Volatile private var current: Watch? = null
    // iroh trial (D-97): the trial's switch, as the bridge last said it. While it
    // is off, the phone behaves as it did before the trial: a change of
    // addresses sends no report and the operator name is not read.
    @Volatile private var trial = false

    /** Turned on: report again at once, so that the facts carry the operator before a run can start. */
    fun setTrial(on: Boolean) {
        if (trial == on) return
        trial = on
        if (on) current?.let { watch -> handler.post { watch.reportNow() } }
    }

    // Invalidate the bridge's cached network before another host can start.
    @Synchronized fun setEnabled(enabled: Boolean) {
        if (enabled == (current != null)) return
        val old = current
        current = null
        if (old != null) {
            runCatching { manager.unregisterNetworkCallback(old) }
            handler.removeCallbacks(old)
            report(InternetCapabilities().facts(Build.VERSION.SDK_INT, legacyRoaming = { true }))
        }
        if (enabled) {
            val watch = Watch()
            current = watch
            // There may be no default network, in which case Android sends no callbacks at all.
            worker.execute {
                synchronized(this) {
                    if (current === watch) report(InternetCapabilities().facts(Build.VERSION.SDK_INT, legacyRoaming = { true }))
                }
            }
            try { manager.registerDefaultNetworkCallback(watch, handler) }
            catch (_: RuntimeException) { current = null }
        }
    }

    private inner class Watch : ConnectivityManager.NetworkCallback(), Runnable {
        private var network: Network? = null
        private var caps = InternetCapabilities()
        // iroh trial (D-97) step 3: raises the network number; main thread only.
        private val raises = DirectRaises(directChanges)
        private val batch = InternetBatch()
        override fun onAvailable(network: Network) {
            raises.available(this.network, network)
            this.network = network
            caps = InternetCapabilities(blocked = Build.VERSION.SDK_INT >= 29)
            schedule()
        }
        override fun onCapabilitiesChanged(network: Network, c: NetworkCapabilities) {
            if (this.network != network) return
            val next = InternetCapabilities(network.networkHandle.toString(),
                c.hasCapability(NetworkCapabilities.NET_CAPABILITY_VALIDATED),
                c.hasCapability(NetworkCapabilities.NET_CAPABILITY_CAPTIVE_PORTAL),
                Build.VERSION.SDK_INT >= 28 && !c.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_SUSPENDED),
                caps.blocked, c.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR),
                !c.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_METERED),
                c.hasTransport(NetworkCapabilities.TRANSPORT_VPN),
                Build.VERSION.SDK_INT >= 28 && !c.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_ROAMING),
                c.hasTransport(NetworkCapabilities.TRANSPORT_WIFI))
            raises.capabilities(next)
            caps = next
            schedule()
        }
        override fun onBlockedStatusChanged(network: Network, blocked: Boolean) {
            if (this.network != network) return
            val next = caps.copy(blocked = blocked)
            raises.blocked(next)
            caps = next
            schedule()
        }
        override fun onLinkPropertiesChanged(network: Network, props: LinkProperties) {
            if (this.network != network) return
            raises.linked(DirectNetwork.link(props))
            if (DirectNetwork.reportsLinkChange(Build.VERSION.SDK_INT, trial)) schedule()
        }
        override fun onLost(network: Network) {
            if (this.network != network) return
            raises.lost()
            this.network = null
            caps = InternetCapabilities()
            schedule()
        }
        private fun schedule() {
            if (current === this) batch.changed { handler.postDelayed(this, it) }
        }
        /** Without the pause of a burst, but never halfway through a network's first callbacks. */
        fun reportNow() {
            if (current !== this) return
            if (!raises.complete) return schedule()
            handler.removeCallbacks(this)
            run()
        }
        override fun run() {
            batch.flushed()
            // Captured caps, link and number together on the main thread;
            // the operator is read on the worker, only on cellular.
            val captured = caps
            val capturedLink = raises.link
            val capturedNumber = directChanges.current()
            worker.execute {
                val direct = DirectNetwork.directObject(
                    Build.VERSION.SDK_INT, captured, capturedLink, trial,
                    { DirectNetwork.operator(app) }, capturedNumber,
                )
                val facts = captured.facts(Build.VERSION.SDK_INT, legacyRoaming = {
                    runCatching { app.getSystemService(TelephonyManager::class.java).isNetworkRoaming }.getOrDefault(true)
                }, direct = direct)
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
