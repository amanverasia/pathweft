package org.estudely.pathweft

import android.os.SystemClock
import org.estudely.pathweft.WifiDirectProtocol.Ad
import org.estudely.pathweft.WifiDirectProtocol.Preamble
import org.estudely.pathweft.WifiDirectProtocol.Role
import org.estudely.pathweft.WifiDirectProtocol.Session

/**
 * Pure, JVM-testable decisions of the Wi-Fi Direct transport (E-80, D-71): windows and their backoff, the
 * advertisements heard in a window, who hosts and who joins, the group's timers, places, rate limit, cooldowns
 * and `also_on` suppression. The transport asks [tick] once a second and carries out the [Action] it gets; it
 * publishes [ad] whenever that changes. Nothing here touches Android, so every decision has a test.
 */
internal class WifiDirectPolicy(
    private val newSession: () -> Session,
    private val nowMs: () -> Long = { SystemClock.elapsedRealtime() },
    /** Whether a slot of another Direct Wi-Fi transport (Wi-Fi Aware) is still open, for `also_on`. */
    private val slotActiveElsewhere: (String) -> Boolean = { false },
) {
    enum class Phase { IDLE, LOOKING, LISTED, CREATING, OWNER, JOINING, CLIENT }
    enum class Origin { ACCEPTED, DIALLED }

    /** This phone as a decision needs it, read fresh for every call. */
    data class Self(
        /** This phone uses Wi-Fi Aware for Direct Wi-Fi (supported, switched on, permitted). */
        val aware: Boolean,
        /** This phone has a working same-router Wi-Fi link. */
        val lan: Boolean,
        /** Open Wi-Fi Aware links: they share Direct Wi-Fi's places, and with one no window opens. */
        val awareLinks: Int,
    )

    sealed interface Action {
        object None : Action
        /** The window is over and nothing is going on: stop discovery, clear the ad and the query, close the channel. */
        object EndWindow : Action
        /** Join this owner's group (by its network name and passphrase), then dial it. */
        data class Join(val ad: Ad) : Action
        /** Create this phone's own group with its session's network name and passphrase. */
        object CreateGroup : Action
        /** End the group: close its links and listener, remove our group or leave it; then [endWindow] or look on. */
        data class EndGroup(val endWindow: Boolean) : Action
    }

    companion object {
        const val WINDOW_MS = 30_000L
        const val WINDOW_PERIOD_MS = 300_000L
        const val FORCED_WINDOW_GAP_MS = 60_000L
        const val MAX_PEERS = 64
        const val AD_FRESH_MS = 20_000L
        const val SETTLE_MS = 4_000L
        const val PATIENCE_MS = 15_000L
        const val LIST_LEAD_MS = 8_000L
        const val JOIN_DELAY_MS = 4_000L
        const val CREATE_TIMEOUT_MS = 20_000L
        /** Policy tick timeout across group formation, owner address polling (up to 10 attempts at ~1 s intervals) and deadline-clamped dial budget (20 s). */
        const val JOIN_TIMEOUT_MS = 60_000L
        const val OWNER_FIRST_LINK_MS = 60_000L
        const val OWNER_EMPTY_GRACE_MS = 30_000L
        const val MAX_CLIENTS = 3
        /** Direct Wi-Fi's places in the node's discovery budget, shared with Wi-Fi Aware. */
        const val MAX_DIRECT_WIFI_LINKS = 4
        const val MAX_ACCEPTS_PER_MINUTE = 8
        const val RATE_WINDOW_MS = 60_000L
        const val INITIAL_COOLDOWN_MS = 15_000L
        const val MAX_COOLDOWN_MS = 60_000L
        const val HEALTHY_LINK_MS = 30_000L
        const val ALSO_ON_FAILSAFE_MS = 300_000L
        /** Scheduled windows skipped after the 1st, 2nd, 3rd, 4th and later negotiation in a row without a link. */
        val SKIPPED_WINDOWS = intArrayOf(0, 1, 2, 4, 5)
        const val CLIENT_SLOT = "p2p:1"

        fun slot(index: Int): String = "p2p:$index"

        /** The first scheduled window after [wallMs]: every phone opens it at the same wall-clock time. */
        fun nextWindowDelay(wallMs: Long, period: Long = WINDOW_PERIOD_MS): Long = period - Math.floorMod(wallMs, period)

        /** How many Wi-Fi Direct links fit next to [awareLinks] Wi-Fi Aware links. */
        fun capacity(awareLinks: Int): Int = (MAX_DIRECT_WIFI_LINKS - awareLinks).coerceIn(0, MAX_CLIENTS)
    }

    private class Peer(
        var ad: Ad,
        var heardMs: Long,
        val firstHeardMs: Long,
        var listedMeSinceMs: Long?,
        var cooldownUntilMs: Long = 0L,
        var cooldownStepMs: Long = 0L,
        var suppressedSlot: String? = null,
        var suppressedUntilMs: Long = 0L,
    )

    private class Link(val slot: String, val peer: String, val origin: Origin, val openedAtMs: Long)

    private val peers = LinkedHashMap<String, Peer>()
    private val links = ArrayList<Link>()
    private val acceptTimes = ArrayDeque<Long>()

    private var phase = Phase.IDLE
    private var phaseSinceMs = 0L
    private var session: Session? = null
    private var windowOpen = false
    private var windowStartMs = 0L
    private var windowEndMs = 0L
    private var lastForcedMs: Long? = null
    private var listed: List<String> = emptyList()
    private var target: Ad? = null
    private var ownerHadLink = false
    private var ownerEmptySinceMs = 0L
    private var failures = 0
    private var skipWindows = 0

    @Synchronized fun phase(): Phase = phase

    @Synchronized fun session(): Session? = session

    @Synchronized fun target(): Ad? = target

    @Synchronized fun windowOpen(): Boolean = windowOpen

    @Synchronized fun linkCount(): Int = links.size

    @Synchronized fun slots(): List<String> = links.map { it.slot }

    @Synchronized fun peerCount(): Int = peers.size

    /** Scheduled windows that will still be skipped (backoff). */
    @Synchronized fun skippedWindows(): Int = skipWindows

    /**
     * A window is due ([forced]: the owner caused it by starting, unlocking or opening the Network screen). Returns
     * whether it opens. A phone with a Wi-Fi Aware link opens none: most chips cannot run both, and Android would end
     * the Wi-Fi Aware link. Scheduled windows are skipped after failures; forced ones at most once a minute.
     */
    @Synchronized
    fun openWindow(forced: Boolean, self: Self): Boolean {
        val now = nowMs()
        if (self.awareLinks > 0 && phase == Phase.IDLE) return false
        if (forced) {
            val last = lastForcedMs
            if (last != null && now - last < FORCED_WINDOW_GAP_MS) return false
            lastForcedMs = now
        } else if (skipWindows > 0) {
            skipWindows -= 1
            return false
        }
        windowEndMs = maxOf(windowEndMs, now + WINDOW_MS)
        windowOpen = true
        if (phase == Phase.IDLE) {
            session = newSession()
            peers.clear()
            windowStartMs = now
            enter(Phase.LOOKING, now)
        }
        return true
    }

    /** The transport stops (switch off, permission gone, Wi-Fi off): everything is forgotten but the backoff. */
    @Synchronized
    fun stop() {
        phase = Phase.IDLE
        session = null
        windowOpen = false
        windowEndMs = 0L
        peers.clear()
        links.clear()
        listed = emptyList()
        target = null
        acceptTimes.clear()
    }

    /** An advertisement heard in this window. Returns whether it was taken into the table. */
    @Synchronized
    fun onAd(ad: Ad): Boolean {
        val own = session ?: return false
        if (phase !in setOf(Phase.LOOKING, Phase.LISTED, Phase.CREATING) || ad.nonce == own.nonce) return false
        val now = nowMs()
        val listsMe = ad.role == Role.LOOKING && ad.hosts(own.nonce)
        peers[ad.nonce]?.let { known ->
            known.ad = ad
            known.heardMs = now
            known.listedMeSinceMs = if (listsMe) known.listedMeSinceMs ?: now else null
            return true
        }
        if (peers.size >= MAX_PEERS) {
            val victim = peers.values.filter { p -> links.none { it.peer == p.ad.nonce } }.minByOrNull { it.heardMs }
                ?: return false
            peers.remove(victim.ad.nonce)
        }
        peers[ad.nonce] = Peer(ad, now, now, if (listsMe) now else null)
        return true
    }

    /** What this phone advertises now, or null for no advertisement. */
    @Synchronized
    fun ad(self: Self): Ad? {
        val own = session ?: return null
        return when (phase) {
            Phase.LOOKING -> Ad(own, Role.LOOKING, self.aware, self.lan)
            Phase.LISTED, Phase.CREATING -> Ad(own, Role.LOOKING, self.aware, self.lan, listed)
            Phase.OWNER -> Ad(own, if (links.size < capacity(self.awareLinks)) Role.OWNER_OPEN else Role.OWNER_FULL, self.aware, self.lan)
            Phase.IDLE, Phase.JOINING, Phase.CLIENT -> null
        }
    }

    /** Once a second: timers, the end of the window and, while looking, who hosts and who joins. */
    @Synchronized
    fun tick(self: Self): Action {
        val now = nowMs()
        if (windowOpen && now >= windowEndMs) windowOpen = false
        return when (phase) {
            Phase.IDLE -> Action.None
            Phase.LOOKING -> when {
                self.awareLinks > 0 -> {
                    toIdle()
                    Action.EndWindow
                }
                !windowOpen -> {
                    toIdle()
                    Action.EndWindow
                }
                else -> decide(now, self)
            }
            Phase.LISTED -> when {
                self.awareLinks > 0 -> {
                    toIdle()
                    Action.EndWindow
                }
                now - phaseSinceMs < LIST_LEAD_MS -> Action.None
                !hasEligibleListed(now, self) -> {
                    // Nobody it listed stays eligible and looking (or capacity vanished): hosting would fail.
                    listed = emptyList()
                    if (windowOpen) {
                        enter(Phase.LOOKING, now)
                        Action.None
                    } else {
                        toIdle()
                        Action.EndWindow
                    }
                }
                else -> {
                    enter(Phase.CREATING, now)
                    Action.CreateGroup
                }
            }
            Phase.CREATING -> if (now - phaseSinceMs >= CREATE_TIMEOUT_MS) endNegotiation(now, linked = false) else Action.None
            Phase.OWNER -> when {
                links.isNotEmpty() -> Action.None
                !ownerHadLink && now - phaseSinceMs >= OWNER_FIRST_LINK_MS -> {
                    for (prefix in listed) peers.values.filter { WifiDirectProtocol.prefix(it.ad.nonce) == prefix }.forEach { cool(it, now) }
                    endNegotiation(now, linked = false)
                }
                ownerHadLink && now - ownerEmptySinceMs >= OWNER_EMPTY_GRACE_MS -> endNegotiation(now, linked = true)
                else -> Action.None
            }
            Phase.JOINING -> if (now - phaseSinceMs >= JOIN_TIMEOUT_MS) failJoin(now) else Action.None
            Phase.CLIENT -> Action.None
        }
    }

    /** Android created our group: this phone owns it now. False when nothing waited for it (the transport removes it). */
    @Synchronized
    fun onGroupCreated(): Boolean {
        if (phase != Phase.CREATING) return false
        val now = nowMs()
        enter(Phase.OWNER, now)
        ownerHadLink = false
        ownerEmptySinceMs = now
        return true
    }

    /** Creating the group failed (Android refused, or the owner's listener could not start). */
    @Synchronized
    fun onCreateFailed(): Action {
        if (phase !in setOf(Phase.LISTED, Phase.CREATING, Phase.OWNER)) return Action.None
        return endNegotiation(nowMs(), linked = ownerHadLink && phase == Phase.OWNER)
    }

    /** Joining or dialling the owner failed. */
    @Synchronized
    fun onJoinFailed(): Action = if (phase == Phase.JOINING) failJoin(nowMs()) else Action.None

    /** Our group went away (Android ended it, Wi-Fi went off, the owner left). */
    @Synchronized
    fun onGroupGone(): Action = when (phase) {
        Phase.OWNER -> endNegotiation(nowMs(), linked = ownerHadLink)
        Phase.CLIENT -> endNegotiation(nowMs(), linked = true)
        Phase.JOINING -> failJoin(nowMs())
        else -> Action.None
    }

    /** A connection reached the owner's listener: whether it may send its preamble (8 a minute). */
    @Synchronized
    fun allowConnection(): Boolean {
        if (phase != Phase.OWNER) return false
        val now = nowMs()
        while (acceptTimes.isNotEmpty() && now - acceptTimes.first() >= RATE_WINDOW_MS) acceptTimes.removeFirst()
        if (acceptTimes.size >= MAX_ACCEPTS_PER_MINUTE) return false
        acceptTimes.addLast(now)
        return true
    }

    /** A client's valid preamble: its slot, or null when it is not for this owner, a twin, or there is no place. */
    @Synchronized
    fun admitClient(preamble: Preamble, self: Self): String? {
        val own = session ?: return null
        if (phase != Phase.OWNER || preamble.ownerNonce != own.nonce || preamble.clientNonce == own.nonce) return null
        if (links.any { it.peer == preamble.clientNonce }) return null
        if (links.size >= capacity(self.awareLinks)) return null
        val slot = (1..MAX_CLIENTS).map(::slot).firstOrNull { s -> links.none { it.slot == s } } ?: return null
        links.add(Link(slot, preamble.clientNonce, Origin.ACCEPTED, nowMs()))
        ownerHadLink = true
        return slot
    }

    /** The client's dial and preamble went through: its slot, or null when it may no longer link. */
    @Synchronized
    fun admitOwner(self: Self): String? {
        val owner = target ?: return null
        if (phase != Phase.JOINING || capacity(self.awareLinks) < 1 || links.isNotEmpty()) return null
        val now = nowMs()
        links.add(Link(CLIENT_SLOT, owner.nonce, Origin.DIALLED, now))
        enter(Phase.CLIENT, now)
        return CLIENT_SLOT
    }

    /**
     * A link ended. [alsoOn] is the node's answer to a dialled link's end: another open Direct Wi-Fi slot to the same
     * neighbour, so this owner is not joined again while it lasts (at most [ALSO_ON_FAILSAFE_MS]).
     */
    @Synchronized
    fun onLinkClosed(slot: String, alsoOn: String?): Action {
        val now = nowMs()
        for (peer in peers.values) {
            if (peer.suppressedSlot == slot) {
                peer.suppressedSlot = null
                peer.suppressedUntilMs = 0L
            }
        }
        val index = links.indexOfFirst { it.slot == slot }
        if (index < 0) return Action.None
        val link = links.removeAt(index)
        val healthy = now - link.openedAtMs >= HEALTHY_LINK_MS
        peers[link.peer]?.let { peer ->
            if (healthy) {
                peer.cooldownStepMs = 0L
                peer.cooldownUntilMs = 0L
            }
            if (alsoOn != null && alsoOn != slot && (slotActiveElsewhere(alsoOn) || links.any { it.slot == alsoOn })) {
                peer.suppressedSlot = alsoOn
                peer.suppressedUntilMs = now + ALSO_ON_FAILSAFE_MS
            } else if (link.origin == Origin.DIALLED && !healthy) {
                cool(peer, now)
            }
        }
        return when (phase) {
            Phase.CLIENT -> endNegotiation(now, linked = true)
            Phase.OWNER -> {
                if (links.isEmpty()) ownerEmptySinceMs = now
                Action.None
            }
            else -> Action.None
        }
    }

    private fun decide(now: Long, self: Self): Action {
        val own = session ?: return Action.None
        if (capacity(self.awareLinks) < 1) return Action.None
        val usable = peers.values.filter { fresh(it, now) && eligible(it, now, self, own.nonce) }
        val owners = usable.filter { it.ad.role == Role.OWNER_OPEN }
        val hosts = usable.filter { it.ad.role == Role.LOOKING && it.ad.nonce > own.nonce && it.listedMeSinceMs != null }
        val join = (owners + hosts).maxByOrNull { it.ad.nonce }
        if (join != null) {
            // A host that listed us creates its group a little later: give it that time before scanning for it.
            val since = join.listedMeSinceMs
            if (join.ad.role != Role.OWNER_OPEN && since != null && now - since < JOIN_DELAY_MS) return Action.None
            target = join.ad
            enter(Phase.JOINING, now)
            return Action.Join(join.ad)
        }
        if (now - windowStartMs < SETTLE_MS) return Action.None
        val looking = usable.filter { it.ad.role == Role.LOOKING }
        val smaller = looking.filter { it.ad.nonce < own.nonce }
        // A larger phone that has not listed us for a while does not hear us: it no longer holds us back.
        val larger = looking.filter { it.ad.nonce > own.nonce && now - it.firstHeardMs < PATIENCE_MS }
        if (smaller.isEmpty() || larger.isNotEmpty()) return Action.None
        listed = smaller.sortedByDescending { it.heardMs }.take(capacity(self.awareLinks))
            .map { WifiDirectProtocol.prefix(it.ad.nonce) }
        enter(Phase.LISTED, now)
        return Action.None
    }

    private fun hasEligibleListed(now: Long, self: Self): Boolean {
        val own = session ?: return false
        if (capacity(self.awareLinks) < 1) return false
        return listed.any { prefix ->
            peers.values.any { p ->
                fresh(p, now) &&
                    eligible(p, now, self, own.nonce) &&
                    p.ad.role == Role.LOOKING &&
                    p.ad.nonce < own.nonce &&
                    WifiDirectProtocol.prefix(p.ad.nonce) == prefix
            }
        }
    }

    private fun fresh(peer: Peer, now: Long): Boolean = now - peer.heardMs <= AD_FRESH_MS

    private fun eligible(peer: Peer, now: Long, self: Self, own: String): Boolean {
        if (peer.ad.nonce == own || now < peer.cooldownUntilMs) return false
        val suppressed = peer.suppressedSlot
        if (suppressed != null) {
            if (now < peer.suppressedUntilMs && (slotActiveElsewhere(suppressed) || links.any { it.slot == suppressed })) return false
            peer.suppressedSlot = null
            peer.suppressedUntilMs = 0L
        }
        // Two Wi-Fi Aware phones meet over Wi-Fi Aware; two phones with a working router link very likely share it.
        if (self.aware && peer.ad.aware) return false
        if (self.lan && peer.ad.lan) return false
        return links.none { it.peer == peer.ad.nonce }
    }

    private fun failJoin(now: Long): Action {
        target?.let { owner -> peers[owner.nonce]?.let { cool(it, now) } }
        return endNegotiation(now, linked = false)
    }

    /** The group of this window's negotiation ends; the transport closes what is left of it. */
    private fun endNegotiation(now: Long, linked: Boolean): Action {
        if (linked) {
            failures = 0
            skipWindows = 0
        } else {
            failures += 1
            skipWindows = SKIPPED_WINDOWS[(failures - 1).coerceAtMost(SKIPPED_WINDOWS.size - 1)]
        }
        links.clear()
        listed = emptyList()
        target = null
        ownerHadLink = false
        acceptTimes.clear()
        return if (windowOpen) {
            enter(Phase.LOOKING, now)
            Action.EndGroup(endWindow = false)
        } else {
            toIdle()
            Action.EndGroup(endWindow = true)
        }
    }

    private fun cool(peer: Peer, now: Long) {
        val next = if (peer.cooldownStepMs == 0L) INITIAL_COOLDOWN_MS else minOf(peer.cooldownStepMs * 2, MAX_COOLDOWN_MS)
        peer.cooldownStepMs = next
        peer.cooldownUntilMs = now + next
    }

    private fun enter(next: Phase, now: Long) {
        phase = next
        phaseSinceMs = now
    }

    private fun toIdle() {
        phase = Phase.IDLE
        session = null
        windowOpen = false
        windowEndMs = 0L
        peers.clear()
        listed = emptyList()
        target = null
    }
}
