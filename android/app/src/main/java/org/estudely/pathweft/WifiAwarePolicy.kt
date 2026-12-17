package org.estudely.pathweft

import android.os.SystemClock

/**
 * Pure, JVM-testable seat, rate, cooldown, and deduplication policy for Android Wi-Fi Aware (E-79, D-70).
 */
internal class WifiAwarePolicy(
    localNonce: ByteArray,
    hardwareMaxDataPaths: Int,
    private val nowMs: () -> Long = { SystemClock.elapsedRealtime() },
) {
    enum class Origin { ACCEPTED, DIALLED }

    companion object {
        const val MAX_TOTAL_LINKS = 4
        const val MAX_ACCEPTED_LINKS = 2
        const val MAX_DIALLED_LINKS = 2
        const val MAX_PENDING_INBOUND = 2
        const val MAX_PENDING_OUTBOUND = 2
        const val MAX_PEERS = 64
        const val MAX_INBOUND_PER_MINUTE = 8
        const val RATE_WINDOW_MS = 60_000L
        const val PENDING_TIMEOUT_MS = 20_000L
        const val INITIAL_COOLDOWN_MS = 15_000L
        const val MAX_COOLDOWN_MS = 60_000L
        const val HEALTHY_LINK_MS = 30_000L
        const val ALSO_ON_FAILSAFE_MS = 300_000L
        const val MAX_EXPIRED_BUFFER = 256
    }

    private data class PeerState(
        val hex: String,
        var lastSeenMs: Long,
        var cooldownUntilMs: Long = 0L,
        var cooldownStepMs: Long = 0L,
        var suppressedUntilSlotClosed: String? = null,
        var suppressedUntilMs: Long = 0L,
    )

    private data class PendingSetup(
        val attemptHex: String,
        val peerHex: String,
        val origin: Origin,
        val startedAtMs: Long,
        var slot: String? = null,
    )

    private data class ActiveLink(
        val slot: String,
        val peerHex: String,
        val origin: Origin,
        val openedAtMs: Long,
    )

    private val localNonce: ByteArray = localNonce.copyOf().also {
        require(it.size == WifiAwareProtocol.NONCE_LEN) { "localNonce must be ${WifiAwareProtocol.NONCE_LEN} bytes" }
    }
    private val maxLinksValue = hardwareMaxDataPaths.coerceIn(1, MAX_TOTAL_LINKS)
    private val maxAccepted = minOf(MAX_ACCEPTED_LINKS, maxLinksValue)
    private val maxDialled = minOf(MAX_DIALLED_LINKS, maxLinksValue)
    private val peers = LinkedHashMap<String, PeerState>()
    private val pending = ArrayList<PendingSetup>()
    private val active = ArrayList<ActiveLink>()
    private val inboundAcceptTimes = ArrayDeque<Long>()
    private val expiredPending = LinkedHashSet<String>()

    @Synchronized fun maxLinks(): Int = maxLinksValue

    @Synchronized fun activeCount(): Int = active.size

    @Synchronized fun activeSlots(): List<String> = active.map { it.slot }

    @Synchronized
    fun onPeerDiscovered(remoteNonce: ByteArray, attemptId: ByteArray): Boolean {
        if (remoteNonce.size != WifiAwareProtocol.NONCE_LEN || attemptId.size != WifiAwareProtocol.ATTEMPT_LEN) {
            return false
        }
        val now = nowMs()
        sweepExpiredLocked(now)
        if (!WifiAwareProtocol.shouldInitiate(localNonce, remoteNonce)) return false
        val peerHex = WifiAwareProtocol.toHex(remoteNonce)
        val attemptHex = WifiAwareProtocol.toHex(attemptId)
        val peer = touchPeerLocked(peerHex, now) ?: return false
        if (now < peer.cooldownUntilMs) return false
        val suppressedSlot = peer.suppressedUntilSlotClosed
        if (suppressedSlot != null) {
            if (now < peer.suppressedUntilMs && active.any { it.slot == suppressedSlot }) {
                return false
            }
            peer.suppressedUntilSlotClosed = null
            peer.suppressedUntilMs = 0L
        }
        if (hasPeerLocked(peerHex) || hasAttemptLocked(attemptHex)) return false
        if (totalInUseLocked() >= maxLinksValue) return false
        if (dialledInUseLocked() >= maxDialled) return false
        if (pendingCountLocked(Origin.DIALLED) >= MAX_PENDING_OUTBOUND) return false
        pending.add(PendingSetup(attemptHex, peerHex, Origin.DIALLED, now))
        return true
    }

    @Synchronized
    fun onReqReceived(
        initiatorNonce: ByteArray,
        expectedResponderNonce: ByteArray,
        attemptId: ByteArray,
    ): Boolean {
        if (initiatorNonce.size != WifiAwareProtocol.NONCE_LEN ||
            expectedResponderNonce.size != WifiAwareProtocol.NONCE_LEN ||
            attemptId.size != WifiAwareProtocol.ATTEMPT_LEN
        ) {
            return false
        }
        val now = nowMs()
        sweepExpiredLocked(now)
        if (!expectedResponderNonce.contentEquals(localNonce)) return false
        if (!WifiAwareProtocol.shouldInitiate(initiatorNonce, localNonce)) return false
        while (inboundAcceptTimes.isNotEmpty() && now - inboundAcceptTimes.first() >= RATE_WINDOW_MS) {
            inboundAcceptTimes.removeFirst()
        }
        if (inboundAcceptTimes.size >= MAX_INBOUND_PER_MINUTE) return false
        val peerHex = WifiAwareProtocol.toHex(initiatorNonce)
        val attemptHex = WifiAwareProtocol.toHex(attemptId)
        if (hasPeerLocked(peerHex) || hasAttemptLocked(attemptHex)) return false
        if (totalInUseLocked() >= maxLinksValue) return false
        if (acceptedInUseLocked() >= maxAccepted) return false
        if (pendingCountLocked(Origin.ACCEPTED) >= MAX_PENDING_INBOUND) return false
        val slot = freeSlotLocked() ?: return false
        touchPeerLocked(peerHex, now) ?: return false
        inboundAcceptTimes.addLast(now)
        pending.add(PendingSetup(attemptHex, peerHex, Origin.ACCEPTED, now, slot))
        return true
    }

    @Synchronized
    fun onAckReceived(attemptId: ByteArray, responderNonce: ByteArray): Boolean {
        if (attemptId.size != WifiAwareProtocol.ATTEMPT_LEN || responderNonce.size != WifiAwareProtocol.NONCE_LEN) {
            return false
        }
        val now = nowMs()
        sweepExpiredLocked(now)
        val attemptHex = WifiAwareProtocol.toHex(attemptId)
        val peerHex = WifiAwareProtocol.toHex(responderNonce)
        val setup = pending.firstOrNull {
            it.origin == Origin.DIALLED && it.attemptHex == attemptHex && it.peerHex == peerHex
        } ?: return false
        if (setup.slot == null) {
            setup.slot = freeSlotLocked() ?: return false
        }
        return true
    }

    @Synchronized
    fun reservedSlot(attemptId: ByteArray): String? {
        if (attemptId.size != WifiAwareProtocol.ATTEMPT_LEN) return null
        val attemptHex = WifiAwareProtocol.toHex(attemptId)
        return pending.firstOrNull { it.attemptHex == attemptHex }?.slot
    }

    @Synchronized
    fun onPendingFailed(attemptId: ByteArray, peerNonce: ByteArray) {
        if (attemptId.size != WifiAwareProtocol.ATTEMPT_LEN || peerNonce.size != WifiAwareProtocol.NONCE_LEN) return
        val now = nowMs()
        val attemptHex = WifiAwareProtocol.toHex(attemptId)
        val peerHex = WifiAwareProtocol.toHex(peerNonce)
        expiredPending.remove(attemptHex)
        val removed = pending.removeAll { it.attemptHex == attemptHex && it.peerHex == peerHex }
        if (removed) {
            applyCooldownLocked(peerHex, now)
        }
    }

    @Synchronized
    fun onLinkOpened(slot: String, peerNonce: ByteArray, origin: Origin): Boolean {
        if (peerNonce.size != WifiAwareProtocol.NONCE_LEN) return false
        val now = nowMs()
        sweepExpiredLocked(now)
        val peerHex = WifiAwareProtocol.toHex(peerNonce)
        if (active.any { it.slot == slot || it.peerHex == peerHex }) return false
        if (pending.any { it.slot == slot && !(it.peerHex == peerHex && it.origin == origin) }) return false
        if (active.size >= maxLinksValue) return false
        val originActive = active.count { it.origin == origin }
        val cap = if (origin == Origin.ACCEPTED) maxAccepted else maxDialled
        if (originActive >= cap) return false
        pending.removeAll {
            val match = it.peerHex == peerHex && it.origin == origin
            if (match) expiredPending.remove(it.attemptHex)
            match
        }
        touchPeerLocked(peerHex, now)
        active.add(ActiveLink(slot, peerHex, origin, now))
        return true
    }

    @Synchronized
    fun onLinkClosed(slot: String, alsoOn: String?) {
        val now = nowMs()
        for (peer in peers.values) {
            if (peer.suppressedUntilSlotClosed == slot) {
                peer.suppressedUntilSlotClosed = null
                peer.suppressedUntilMs = 0L
            }
        }
        val index = active.indexOfFirst { it.slot == slot }
        if (index < 0) return
        val link = active.removeAt(index)
        val peer = peers[link.peerHex] ?: return
        if (now - link.openedAtMs >= HEALTHY_LINK_MS) {
            peer.cooldownStepMs = 0L
            peer.cooldownUntilMs = 0L
        }
        if (alsoOn != null && active.any { it.slot == alsoOn }) {
            peer.suppressedUntilSlotClosed = alsoOn
            peer.suppressedUntilMs = now + ALSO_ON_FAILSAFE_MS
            peer.cooldownStepMs = 0L
            peer.cooldownUntilMs = 0L
        } else if (link.origin == Origin.DIALLED && now - link.openedAtMs < HEALTHY_LINK_MS) {
            applyCooldownLocked(link.peerHex, now)
        }
    }

    /** Removes expired pending setups and returns every swept attempt hex not yet drained by caller. */
    @Synchronized
    fun sweepExpired(): List<String> {
        sweepExpiredLocked(nowMs())
        if (expiredPending.isEmpty()) return emptyList()
        return expiredPending.toList().also { expiredPending.clear() }
    }

    private fun sweepExpiredLocked(now: Long) {
        val iter = pending.iterator()
        while (iter.hasNext()) {
            val setup = iter.next()
            if (now - setup.startedAtMs >= PENDING_TIMEOUT_MS) {
                iter.remove()
                recordExpiredLocked(setup.attemptHex)
                applyCooldownLocked(setup.peerHex, now)
            }
        }
        for (peer in peers.values) {
            if (peer.suppressedUntilSlotClosed != null && now >= peer.suppressedUntilMs) {
                peer.suppressedUntilSlotClosed = null
                peer.suppressedUntilMs = 0L
            }
        }
    }

    private fun recordExpiredLocked(attemptHex: String) {
        if (expiredPending.size >= MAX_EXPIRED_BUFFER) {
            val iter = expiredPending.iterator()
            if (iter.hasNext()) {
                iter.next()
                iter.remove()
            }
        }
        expiredPending.add(attemptHex)
    }

    private fun touchPeerLocked(hex: String, now: Long): PeerState? {
        peers[hex]?.let {
            it.lastSeenMs = now
            return it
        }
        if (peers.size >= MAX_PEERS) {
            val victim = peers.values
                .filter { p -> !hasPeerLocked(p.hex) }
                .minByOrNull { it.lastSeenMs }
                ?: return null
            peers.remove(victim.hex)
        }
        return PeerState(hex, now).also { peers[hex] = it }
    }

    private fun applyCooldownLocked(peerHex: String, now: Long) {
        val peer = peers[peerHex] ?: return
        val next = if (peer.cooldownStepMs == 0L) INITIAL_COOLDOWN_MS else minOf(peer.cooldownStepMs * 2, MAX_COOLDOWN_MS)
        peer.cooldownStepMs = next
        peer.cooldownUntilMs = now + next
    }

    private fun hasPeerLocked(peerHex: String): Boolean =
        active.any { it.peerHex == peerHex } || pending.any { it.peerHex == peerHex }

    private fun hasAttemptLocked(attemptHex: String): Boolean =
        pending.any { it.attemptHex == attemptHex }

    private fun pendingCountLocked(origin: Origin): Int = pending.count { it.origin == origin }

    private fun totalInUseLocked(): Int = active.size + pending.size

    private fun acceptedInUseLocked(): Int =
        active.count { it.origin == Origin.ACCEPTED } + pendingCountLocked(Origin.ACCEPTED)

    private fun dialledInUseLocked(): Int =
        active.count { it.origin == Origin.DIALLED } + pendingCountLocked(Origin.DIALLED)

    private fun freeSlotLocked(): String? {
        val used = active.mapTo(HashSet()) { it.slot }
        pending.mapNotNullTo(used) { it.slot }
        for (i in 1..maxLinksValue) {
            val candidate = "aware:$i"
            if (candidate !in used) return candidate
        }
        return null
    }
}
