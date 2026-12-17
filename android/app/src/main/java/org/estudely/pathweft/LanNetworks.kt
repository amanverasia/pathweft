package org.estudely.pathweft

import org.json.JSONObject

/**
 * E-18: which of the phone's networks the node may announce itself on, and what the node is told. No Android types,
 * so JVM tests check every case. [LanWatch] feeds it what Android reports.
 */
internal object LanNetworks {
    /** One IPv4 address of a network: its four bytes (0 to 255) and the prefix length. */
    data class Address(val bytes: List<Int>, val prefix: Int)

    /** One network as Android reports it. */
    data class Seen(
        val wifi: Boolean = false,
        val ethernet: Boolean = false,
        val vpn: Boolean = false,
        val addresses: List<Address> = emptyList(),
    )

    /**
     * The network to name, as `a.b.c.d/prefix`, or null. Only Wi-Fi and Ethernet, never a VPN (mobile data never
     * gets here); Wi-Fi first, then the smallest address, so the same networks always give the same answer. Only the
     * addresses the node accepts: private or link-local, prefix 8 to 30, a device address of its network.
     */
    fun choose(networks: Collection<Seen>): String? = networks
        .filter { !it.vpn && (it.wifi || it.ethernet) }
        .flatMap { network -> network.addresses.filter(::usable).map { (if (network.wifi) 0 else 1) to text(it) } }
        .minWithOrNull(compareBy({ it.first }, { it.second }))?.second

    fun usable(address: Address): Boolean {
        val b = address.bytes
        if (b.size != 4 || b.any { it !in 0..255 } || address.prefix !in 8..30) return false
        val private = b[0] == 10 || (b[0] == 172 && b[1] in 16..31) || (b[0] == 192 && b[1] == 168) ||
            (b[0] == 169 && b[1] == 254)
        val value = b.fold(0L) { sum, byte -> sum * 256 + byte }
        val hostBits = (1L shl (32 - address.prefix)) - 1
        val host = value and hostBits
        return private && host != 0L && host != hostBits
    }

    fun text(address: Address): String = address.bytes.joinToString(".") + "/" + address.prefix

    /** The node's `lan` request: announce on this network, or stop with null. */
    fun request(chosen: String?): JSONObject =
        JSONObject().put("command", "lan").also { if (chosen != null) it.put("interface", chosen) }
}

/**
 * Tells the node the network to announce itself on: each change once, and again after every start of the node, which
 * begins without one. Nothing is sent while it is off (the node is stopped, or "Find routes automatically" or Protected
 * Links is off, which restarts the node).
 */
internal class LanRequests(private val send: (JSONObject) -> Unit) {
    private var enabled = false
    private var chosen: String? = null
    private var told: String? = null

    @Synchronized fun setEnabled(on: Boolean) {
        if (on == enabled) return
        enabled = on
        told = null
        if (on) tell()
    }

    /** The network that Android reports now, or null. */
    @Synchronized fun network(interfaceText: String?) {
        chosen = interfaceText
        if (enabled) tell()
    }

    private fun tell() {
        if (chosen == told) return
        told = chosen
        send(LanNetworks.request(chosen))
    }
}
