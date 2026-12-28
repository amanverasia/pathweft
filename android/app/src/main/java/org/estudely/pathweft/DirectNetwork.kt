package org.estudely.pathweft

import android.app.Application
import android.net.LinkProperties
import android.os.Build
import android.telephony.SubscriptionManager
import android.telephony.TelephonyManager
import org.json.JSONObject
import java.net.Inet4Address
import java.net.Inet6Address
import java.net.InetAddress
import java.util.concurrent.atomic.AtomicLong

/** The usable addresses of the current network (step 3, section 4.2).
 *  In memory only. Not a data class: its text must never show an address. */
internal class DirectLink(val v4: Boolean, val v6: Boolean, private val addresses: Set<InetAddress>) {
    fun lost(next: DirectLink) = !next.addresses.containsAll(addresses)
}

/** Lives as long as the process, so a restarted node never sees an old number again. */
internal class DirectChanges {
    private val number = AtomicLong()
    fun raise() { number.incrementAndGet() }
    fun current() = number.get()
}

/** When the network number rises (section 4.2), apart from Android's callbacks so
 *  that each rule has a JVM test. Main thread only. */
internal class DirectRaises(private val changes: DirectChanges) {
    private var lastComplete: InternetCapabilities? = null
    var link: DirectLink? = null
        private set
    /** True once the current network's capabilities are known. */
    val complete: Boolean get() = lastComplete != null

    /** Rule 1: another network than the current one (or the first). */
    fun available(previous: Any?, next: Any?) {
        if (DirectNetwork.changedNetwork(previous, next)) changes.raise()
        lastComplete = null
        link = null
    }

    /** Rule 2: real changes only, not every callback (signal strength alone ends no healthy run). */
    fun capabilities(next: InternetCapabilities) {
        if (DirectNetwork.capsChanged(lastComplete, next)) changes.raise()
        lastComplete = next
    }

    /** Android blocked or unblocked the app; before the first capabilities nothing has changed yet. */
    fun blocked(next: InternetCapabilities) {
        if (lastComplete != null) capabilities(next)
    }

    /** Rule 3: a lost address counts; a new one alone does not (phones rotate IPv6 addresses). */
    fun linked(next: DirectLink) {
        if (link?.lost(next) == true) changes.raise()
        link = next
    }

    fun lost() {
        changes.raise()
        lastComplete = null
        link = null
    }
}

internal object DirectNetwork {
    /** What a bridge answer says about the trial's switch, or null when it says nothing. */
    fun trialSaid(operation: String, response: JSONObject): Boolean? {
        // Turning off "Help test delivery" turns the trial off with it.
        if (operation == "check_set") {
            val set = if (response.optBoolean("ok")) response.optJSONObject("result") else null
            return if (set != null && set.has("on") && !set.optBoolean("on")) false else null
        }
        val key = when (operation) {
            "internet_network" -> "direct_on"
            "direct_status", "direct_set", "direct_default_on" -> "on"
            else -> return null
        }
        val result = if (response.optBoolean("ok")) response.optJSONObject("result") else null
        return if (result != null && result.has(key)) result.optBoolean(key) else null
    }

    /** A change of addresses or routes is reported only while the trial is on. */
    fun reportsLinkChange(api: Int, trial: Boolean): Boolean = trial && api >= 31

    /** The usable addresses of [p], and whether a default route of each family exists. */
    fun link(p: LinkProperties): DirectLink {
        val addresses = p.linkAddresses.map { it.address }.filter { usable(it) }.toSet()
        var v4Route = false
        var v6Route = false
        for (route in p.routes) {
            if (!route.isDefaultRoute) continue
            when (route.destination.address) {
                is Inet4Address -> v4Route = true
                is Inet6Address -> v6Route = true
                else -> {}
            }
        }
        val v4 = v4Route && addresses.any { it is Inet4Address }
        val v6 = v6Route && addresses.any { it is Inet6Address }
        return DirectLink(v4, v6, addresses)
    }

    /** Not loopback, link-local, any-local or multicast; for IPv6 also not
     *  site-local and not in fc00::/7 (unique local). */
    fun usable(address: InetAddress): Boolean {
        if (address.isLoopbackAddress || address.isLinkLocalAddress ||
            address.isAnyLocalAddress || address.isMulticastAddress) return false
        if (address is Inet6Address) {
            if (address.isSiteLocalAddress) return false
            // fc00::/7: the first seven bits are 1111110.
            if ((address.address[0].toInt() and 0xFE) == 0xFC) return false
        }
        return true
    }

    /** True when the capabilities changed from the last complete ones (rule 2). */
    fun capsChanged(previous: InternetCapabilities?, next: InternetCapabilities): Boolean =
        previous != next

    /** A present numeric code that is not Indian (404/405) gives `other`, so a
     *  foreign carrier of the same name does not count. Then the name, in
     *  lower case, split at everything that is not a letter. */
    fun operatorWord(name: String?, numeric: String?): String {
        if (!numeric.isNullOrEmpty() && !numeric.startsWith("404") && !numeric.startsWith("405")) {
            return "other"
        }
        val lower = name?.lowercase() ?: return "other"
        val words = lower.split(Regex("[^\\p{L}]+")).filter { it.isNotEmpty() }
        return when {
            lower.contains("airtel") -> "airtel"
            lower.contains("jio") -> "jio"
            lower.contains("bsnl") || lower.contains("cellone") -> "bsnl"
            lower.contains("vodafone") || words.any { it == "vi" || it == "idea" } -> "vi"
            else -> "other"
        }
    }

    /** API 31+, called on the worker (section 4.3). Never logs: a tablet may
     *  have no telephony service, and the raw name must never be stored. */
    fun operator(app: Application): String {
        if (Build.VERSION.SDK_INT < 31) return "other"
        return runCatching {
        val id = SubscriptionManager.getActiveDataSubscriptionId()
        val phone = app.getSystemService(TelephonyManager::class.java)
        val tm = if (id == SubscriptionManager.INVALID_SUBSCRIPTION_ID) phone else phone.createForSubscriptionId(id)
        operatorWord(tm.networkOperatorName, tm.networkOperator)
        }.getOrDefault("other")
    }

    /** The nested `direct` object, or null when it must be left out: below
     *  API 31, or without a network (no complete capabilities). The operator
     *  supplier runs only when the object is built, the trial is on and the
     *  network is mobile: while the trial is off the name is never read. */
    fun directObject(
        api: Int, caps: InternetCapabilities, link: DirectLink?,
        trial: Boolean, operator: () -> String?, number: Long,
    ): JSONObject? =
        if (api < 31 || caps.handle == null) null
        else facts(caps, link, if (trial && caps.cellular) operator() else null, number)

    /** True when [next] is another network than [previous] (rule 1). */
    fun changedNetwork(previous: Any?, next: Any?): Boolean = previous != next

    /** The nested `direct` object (section 4.1). `operator` is present only
     *  on cellular. No address is ever put in. */
    fun facts(caps: InternetCapabilities, link: DirectLink?, operator: String?, number: Long): JSONObject {
        val direct = JSONObject()
            .put("wifi", caps.wifi)
            .put("vpn", caps.vpn)
            .put("v4", link?.v4 ?: false)
            .put("v6", link?.v6 ?: false)
            .put("network", number)
        if (caps.cellular && operator != null) direct.put("operator", operator)
        return direct
    }
}
