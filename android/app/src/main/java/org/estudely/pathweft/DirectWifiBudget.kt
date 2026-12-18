package org.estudely.pathweft

/**
 * Shared atomic reservation budget for Direct Wi-Fi links across [WifiAwareTransport] and
 * [WifiDirectTransport] (E-79 + E-80). Enforces the node's 4-link `direct_wifi` discovery budget
 * (and Wi-Fi Direct's max 3 concurrent P2P links) across both transports, including pending setups.
 *
 * Strictly a leaf monitor: never acquires transport locks or calls back into transports.
 */
internal class DirectWifiBudget(
    val maxTotal: Int = WifiDirectPolicy.MAX_DIRECT_WIFI_LINKS,
    val maxDirect: Int = WifiDirectPolicy.MAX_CLIENTS,
) {
    enum class Kind { AWARE, DIRECT }

    private val seats = LinkedHashMap<String, Kind>()

    /** Reserves a seat for [token] of [kind]; idempotent for the same token and kind. */
    @Synchronized
    fun tryReserve(token: String, kind: Kind): Boolean {
        val existing = seats[token]
        if (existing != null) return existing == kind
        if (seats.size >= maxTotal) return false
        if (kind == Kind.DIRECT && countLocked(Kind.DIRECT) >= maxDirect) return false
        seats[token] = kind
        return true
    }

    /** Atomically trades a pending reservation [oldToken] for an active slot reservation [newToken]. */
    @Synchronized
    fun promote(oldToken: String, newToken: String, kind: Kind): Boolean {
        if (seats[oldToken] != kind) return false
        if (oldToken == newToken) return true
        if (seats.containsKey(newToken)) return false
        seats.remove(oldToken)
        seats[newToken] = kind
        return true
    }

    /** Releases a single reservation token, if held. */
    @Synchronized
    fun release(token: String) {
        seats.remove(token)
    }

    /** Releases all reservations owned by [kind] (e.g. on full transport teardown). */
    @Synchronized
    fun releaseAll(kind: Kind) {
        val iter = seats.entries.iterator()
        while (iter.hasNext()) {
            if (iter.next().value == kind) iter.remove()
        }
    }

    @Synchronized
    fun count(kind: Kind): Int = countLocked(kind)

    @Synchronized
    fun totalCount(): Int = seats.size

    @Synchronized
    fun availableFor(kind: Kind): Int {
        val totalFree = (maxTotal - seats.size).coerceAtLeast(0)
        return when (kind) {
            Kind.AWARE -> totalFree
            Kind.DIRECT -> minOf(totalFree, (maxDirect - countLocked(Kind.DIRECT)).coerceAtLeast(0))
        }
    }

    private fun countLocked(kind: Kind): Int = seats.values.count { it == kind }
}
