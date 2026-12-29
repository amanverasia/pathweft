package org.estudely.pathweft

/** One advertiser: its Bluetooth address and channel number. The cooldown and candidate key. */
internal data class BleAdvertiserKey(val address: String, val psm: Int)

/**
 * What one scan result says about an advertiser. `computer` is true when it advertised the name
 * `pw-<number>` ([BleAdvertisement.parse]); phones add no name.
 */
internal data class BleSighting(val address: String, val psm: Int, val computer: Boolean = false) {
    val key: BleAdvertiserKey get() = BleAdvertiserKey(address, psm)
}

/**
 * Decides which advertiser to dial and when (design E-40 sections 2 and 5). Pure Kotlin: the clock
 * (milliseconds, monotonic) and the random delay are passed in, and it never sleeps or starts a
 * thread. The caller (later `BleTransport`) feeds it events and asks [poll] what to do:
 *
 *  - [sighted] for each scan result, [linkAccepted] for each link a neighbour opened to us;
 *  - [poll] returns [Decision.Dial] (the caller is now dialling; it must report [dialFailed] or
 *    [dialSucceeded]), [Decision.WaitUntil] (ask again then, or sooner after any event), or
 *    [Decision.Idle];
 *  - [linkClosed] when a dialled link ends.
 *
 * The rules:
 *  - **Which side dials.** The phone with the lower channel number dials after a random 0.3 to 3 s.
 *    The higher one waits 10 s from the first sighting and then dials after the same random delay.
 *    While any link that was accepted after it first saw the advertiser is still open, it does not
 *    dial that advertiser (the lower phone most likely made that link); when the last such link has
 *    closed the 10 s wait starts over from that moment. Equal numbers count as lower.
 *    A `pw-N` computer is dialled at once (it never dials back, so there is nothing to wait for).
 *  - **Inbound hint.** An advertiser whose address equals that of an accepted link is not dialled
 *    while that link is open, and for 15 s after it was accepted.
 *  - **A neighbour we already have.** An advertiser can turn out to be a phone that another link
 *    leads to: both phones dialled, or it changed its address. The node closes the second link and
 *    knows which one stays ([linkClosed]). While that one is open the advertiser is not dialled.
 *  - **Unseen candidates** are dropped after 60 s without a scan result for them.
 *
 * The caller must report every accepted link's end with [acceptedLinkClosed]; a link never reported
 * closed holds its skips for good (until [reset]).
 *  - **One dial at a time**, and only while a dial seat is free.
 *  - **Cooldown** per advertiser ([BleCooldowns]) and the newest-unpaused choice ([BleCandidates]);
 *    after a failed dial the next dial waits 1 s (the desktop retry pace).
 *  - **Only paused advertisers in range:** the one whose pause ends first is still tried, so that a
 *    restarted neighbour is found soon, but the waits double from 1 s to 120 s (E-106). A phone with
 *    every incoming seat taken refuses every dial, and dialling it each second would drain both
 *    phones. An advertiser that is not paused never waits for this: it is dialled next. A device
 *    whose dials keep timing out is also paused ever longer at the source ([BleCooldowns]), so it
 *    never holds this one-at-a-time dialler up for long. A link that lasts 15 s resets it.
 *  - **Global back-off.** 4 different advertisers failing within 60 s pause all dialling for 30 s,
 *    doubling on each repeat up to 5 minutes; a dialled link that lasts 15 s resets it. A lone
 *    advertiser failing again and again never triggers it.
 *
 * Methods are synchronised, so scan and dial threads may call them. Do not call back into it from
 * the clock or random lambdas.
 */
internal class BleDialPolicy(
    private val ownPsm: Int,
    private val budgets: BleLinkBudgets,
    private val clock: () -> Long,
    /** Whether the link with this id ([BleLinkTable.AttachedLink.id]) is still open. */
    private val linkOpen: (Long) -> Boolean = { false },
    /** A delay in `[minMs, maxMs]`; the policy clamps whatever this returns into that range. */
    private val randomDelayMs: (minMs: Long, maxMs: Long) -> Long,
) {
    companion object {
        const val DELAY_MIN_MS = 300L
        const val DELAY_MAX_MS = 3_000L
        /** How long the higher-numbered phone leaves the dialling to the other one. */
        const val HIGHER_WAIT_MS = 10_000L
        /** An accepted link from the advertiser's own address blocks a dial for this long. */
        const val INBOUND_HINT_MS = 15_000L
        /** After a failed dial the next one waits this long (`bluez.rs` retry pace). */
        const val RETRY_GAP_MS = 1_000L
        /** The longest wait between two tries while every advertiser in range is paused (E-106). */
        const val PAUSED_RETRY_MAX_MS = 120_000L
        const val BACKOFF_ADVERTISERS = 4
        const val BACKOFF_WINDOW_MS = 60_000L
        const val BACKOFF_FIRST_MS = 30_000L
        const val BACKOFF_MAX_MS = 300_000L
        /** A dialled link open this long counts as good and resets the back-off. */
        const val GOOD_LINK_MS = 15_000L
        /** An advertiser not seen in any scan result for this long is forgotten. */
        const val CANDIDATE_UNSEEN_MS = 60_000L
        /** The fewest accepted links tracked at once; the oldest is treated as closed beyond the limit. */
        private const val MIN_TRACKED_ACCEPTED = 8
    }

    sealed class Decision {
        /** Dial this advertiser now. */
        data class Dial(val sighting: BleSighting) : Decision()
        /** Nothing to do before this time (clock milliseconds). */
        data class WaitUntil(val atMs: Long) : Decision()
        data class Idle(val reason: Reason) : Decision()
    }

    enum class Reason { NOTHING_TO_DIAL, DIAL_IN_PROGRESS, NO_FREE_DIAL_SEAT }

    private class Entry(
        val sighting: BleSighting,
        val firstSeenMs: Long,
        val readyAtMs: Long,
        /** The higher-numbered phone's 10 s wait applies. */
        val waits: Boolean,
    ) {
        var lastSeenMs = firstSeenMs
        /** Accepted links opened since the first sighting that are still open (only when `waits`). */
        val blockers = HashSet<Long>()
    }

    private class Known(val link: Long, var lastSeenMs: Long)

    private class Accepted(val address: String?, val atMs: Long) {
        var open = true
    }

    /** Room for every accepted link and for the closed ones of the 15 s hint. */
    private val maxTrackedAccepted = maxOf(MIN_TRACKED_ACCEPTED, 2 * budgets.acceptedLimit)
    private val cooldowns = BleCooldowns<BleAdvertiserKey>()
    /** A phone with more links hears more neighbours that it need not dial, so it remembers more advertisers. */
    private val candidates = BleCandidates<BleAdvertiserKey>(maxOf(BleCandidates.MAX_CANDIDATES, 2 * budgets.limits.total))
    private val entries = HashMap<BleAdvertiserKey, Entry>()
    /** Dialled links that are open, with the time each opened. */
    private val open = HashMap<BleAdvertiserKey, Long>()
    private val credited = HashSet<BleAdvertiserKey>()
    /** Advertisers that are a neighbour we already have, and the link that leads there. */
    private val known = HashMap<BleAdvertiserKey, Known>()
    /** Accepted links by id, oldest first: the open ones, and closed ones for the 15 s hint. */
    private val accepted = LinkedHashMap<Long, Accepted>()
    private var nextAcceptedId = 0L
    private var dialling: BleAdvertiserKey? = null
    private var retryNotBeforeMs = Long.MIN_VALUE
    /** A paused advertiser is not tried before this time; the gap doubles with every failure. */
    private var pausedNotBeforeMs = Long.MIN_VALUE
    private var pausedGapMs = RETRY_GAP_MS
    private var backoffUntilMs = Long.MIN_VALUE
    private var nextBackoffMs = BACKOFF_FIRST_MS
    /** The latest failure time of each advertiser, oldest first. */
    private val failures = LinkedHashMap<BleAdvertiserKey, Long>()

    /** One scan result. A repeat sighting keeps its original delay; one for an open link is ignored. */
    @Synchronized fun sighted(sighting: BleSighting) {
        val key = sighting.key
        if (open.containsKey(key)) return
        val evicted = candidates.saw(key)
        if (evicted != null) entries.remove(evicted)
        val now = clock()
        known[key]?.lastSeenMs = now
        val existing = entries[key]
        if (existing != null) existing.lastSeenMs = now else entries[key] = newEntry(sighting, now)
    }

    /**
     * A neighbour opened a link to us (the accept loop). `address` is its address if known. Returns
     * an id to pass to [acceptedLinkClosed] when that link ends.
     */
    @Synchronized fun linkAccepted(address: String?): Long {
        val now = clock()
        val id = ++nextAcceptedId
        accepted[id] = Accepted(address, now)
        for (entry in entries.values) {
            if (entry.waits) entry.blockers.add(id)
        }
        pruneAccepted(now)
        return id
    }

    /**
     * An accepted link ended. A higher-numbered advertiser it was holding back starts its 10 s wait
     * again from now, once no other accepted link that it saw open is still open.
     */
    @Synchronized fun acceptedLinkClosed(id: Long) {
        val record = accepted[id] ?: return
        val now = clock()
        record.open = false
        releaseBlocker(id, now)
        pruneAccepted(now)
    }

    /** The connect to `key` failed; `timedOut` says it ran into the dial limit (E-106). */
    @Synchronized fun dialFailed(key: BleAdvertiserKey, timedOut: Boolean = false) {
        val now = clock()
        if (dialling == key) dialling = null
        noteFailure(key, null, now, timedOut)
        retryNotBeforeMs = now + RETRY_GAP_MS
    }

    /** The connect to `key` worked; the link is open from now on. */
    @Synchronized fun dialSucceeded(key: BleAdvertiserKey) {
        if (dialling == key) dialling = null
        open[key] = clock()
    }

    /**
     * A dialled link ended. One that opened less than 15 s ago pauses its advertiser; a longer one
     * does not, and the advertiser can be dialled again after a new random delay. With [sameAs] the
     * neighbour is still connected through that link, so the end is no failure.
     */
    @Synchronized fun linkClosed(key: BleAdvertiserKey, sameAs: Long? = null) {
        val opened = open.remove(key) ?: return
        val now = clock()
        if (sameAs != null) {
            known[key] = Known(sameAs, now)
        } else if (now - opened >= GOOD_LINK_MS) {
            cooldowns.clear(key) // The link lasted: this advertiser answers again (review F2).
            resetBackoff()
        } else {
            noteFailure(key, opened, now)
            // A link that ends under 15 s is a failed attempt. Apply the same 1 s retry pace as
            // dialFailed() so a lone paused advertiser (returned by BleCandidates.best for B-3
            // recovery) is not redialled in a tight loop.
            retryNotBeforeMs = now + RETRY_GAP_MS
        }
        credited.remove(key)
        val entry = entries[key]
        // A close is not a sighting, so an advertiser that stopped advertising still expires
        // CANDIDATE_UNSEEN_MS after it was seen.
        if (entry != null) entries[key] = renewed(entry, now)
    }

    /** Bluetooth stopped: forget everything. */
    @Synchronized fun reset() {
        entries.clear(); open.clear(); credited.clear(); accepted.clear(); failures.clear(); known.clear()
        candidates.all().forEach { candidates.remove(it) }
        dialling = null
        retryNotBeforeMs = Long.MIN_VALUE
        resetPausedGap()
        backoffUntilMs = Long.MIN_VALUE
        nextBackoffMs = BACKOFF_FIRST_MS
    }

    /** What to do now. A [Decision.Dial] makes the policy treat the dial as in progress. */
    @Synchronized fun poll(): Decision {
        val now = clock()
        creditGoodLinks(now)
        forgetKnown(now)
        if (dialling != null) return Decision.Idle(Reason.DIAL_IN_PROGRESS)
        expireUnseen(now)
        if (budgets.free(BleLinkBudgets.Origin.DIALLED) <= 0) return Decision.Idle(Reason.NO_FREE_DIAL_SEAT)
        pruneAccepted(now)
        if (entries.isEmpty()) return Decision.Idle(Reason.NOTHING_TO_DIAL)
        if (now < backoffUntilMs) return waitUntil(backoffUntilMs)
        if (now < retryNotBeforeMs) return Decision.WaitUntil(retryNotBeforeMs)
        val pick = candidates.best(cooldowns, now) { key -> eligible(key, now) }
        if (pick != null && (now >= pausedNotBeforeMs || cooldowns.remaining(pick, now) == null)) {
            val entry = entries[pick]
            if (entry != null) {
                dialling = pick
                return Decision.Dial(entry.sighting)
            }
        }
        var wake = if (pick != null) pausedNotBeforeMs else Long.MAX_VALUE
        for ((key, entry) in entries) {
            if (key in open || key in known || entry.blockers.isNotEmpty()) continue
            if (entry.readyAtMs > now) {
                wake = minOf(wake, entry.readyAtMs)
            } else {
                val hintEnds = hintEndsAt(entry.sighting.address, now)
                val pauseLeft = cooldowns.remaining(key, now)
                if (hintEnds != null) wake = minOf(wake, hintEnds)
                else if (pauseLeft != null) wake = minOf(wake, now + pauseLeft)
            }
        }
        return if (wake == Long.MAX_VALUE) Decision.Idle(Reason.NOTHING_TO_DIAL) else waitUntil(wake)
    }

    /** An open link that turns good ends the back-off and the longer pauses, so look again at that moment. */
    private fun waitUntil(atMs: Long): Decision {
        val good = open.filterKeys { it !in credited }.values.minOrNull()?.let { it + GOOD_LINK_MS }
        return Decision.WaitUntil(minOf(atMs, good ?: atMs))
    }

    private fun newEntry(sighting: BleSighting, now: Long): Entry {
        val delay = randomDelayMs(DELAY_MIN_MS, DELAY_MAX_MS).coerceIn(DELAY_MIN_MS, DELAY_MAX_MS)
        return when {
            sighting.computer -> Entry(sighting, now, now, waits = false)
            // The advertiser's number is lower than ours: we are the higher phone and the other
            // one dials first. Lower and equal numbers dial after the random delay.
            sighting.psm < ownPsm -> Entry(sighting, now, now + HIGHER_WAIT_MS + delay, waits = true)
            else -> Entry(sighting, now, now + delay, waits = false)
        }
    }

    private fun eligible(key: BleAdvertiserKey, now: Long): Boolean {
        val entry = entries[key] ?: return false
        if (key in open || key in known) return false
        if (entry.blockers.isNotEmpty()) return false
        if (now < entry.readyAtMs) return false
        return !hinted(entry.sighting.address, now)
    }

    /** True while an accepted link from `address` is open, and for 15 s after one was accepted. */
    private fun hinted(address: String, now: Long): Boolean =
        accepted.values.any { it.address == address && (it.open || now - it.atMs < INBOUND_HINT_MS) }

    /**
     * When the hint for `address` ends on its own, or null if no hint holds or an open link holds
     * it (that ends with [acceptedLinkClosed], not with time).
     */
    private fun hintEndsAt(address: String, now: Long): Long? {
        var latest: Long? = null
        for (link in accepted.values) {
            if (link.address != address) continue
            if (link.open) return null
            val ends = link.atMs + INBOUND_HINT_MS
            if (ends > now && (latest == null || ends > latest)) latest = ends
        }
        return latest
    }

    /** Forget closed accepted links older than the hint, and the oldest ones beyond the limit. */
    private fun pruneAccepted(now: Long) {
        val expired = accepted.filter { (_, link) -> !link.open && now - link.atMs >= INBOUND_HINT_MS }.keys
        for (id in expired) accepted.remove(id)
        while (accepted.size > maxTrackedAccepted) {
            val oldest = accepted.keys.first()
            releaseBlocker(oldest, now) // Treated as closed: it can no longer hold anything back.
            accepted.remove(oldest)
        }
    }

    /** `id` no longer holds back any advertiser; one with nothing else holding it starts over. */
    private fun releaseBlocker(id: Long, now: Long) {
        for ((key, entry) in entries.entries.toList()) {
            if (entry.blockers.remove(id) && entry.blockers.isEmpty()) {
                entries[key] = newEntry(entry.sighting, now)
            }
        }
    }

    /** When the link to a known neighbour is over, its advertiser is like a new one. */
    private fun forgetKnown(now: Long) {
        for ((key, neighbour) in known.entries.toList()) {
            val over = !linkOpen(neighbour.link)
            if (over) entries[key]?.let { entries[key] = renewed(it, now) }
            if (over || now - neighbour.lastSeenMs >= CANDIDATE_UNSEEN_MS) known.remove(key)
        }
    }

    /** A new random delay, but the last real sighting is kept. */
    private fun renewed(entry: Entry, now: Long) =
        newEntry(entry.sighting, now).also { it.lastSeenMs = entry.lastSeenMs }

    /** Advertisers not in any scan result for 60 s are forgotten (their cooldown is kept). */
    private fun expireUnseen(now: Long) {
        val stale = entries.filter { (_, entry) -> now - entry.lastSeenMs >= CANDIDATE_UNSEEN_MS }.keys
        for (key in stale) {
            entries.remove(key)
            candidates.remove(key)
        }
    }

    internal fun trackedAcceptedLinks(): Int = synchronized(this) { accepted.size }

    data class Status(val dialling: Boolean, val pausedAdvertisers: Int, val backoffRemainingMs: Long)

    /** Read-only counts for `BleTransport.status()`; never includes an address or channel number. */
    @Synchronized fun status(): Status {
        val now = clock()
        return Status(
            dialling = dialling != null,
            pausedAdvertisers = cooldowns.activeCount(now),
            backoffRemainingMs = if (now < backoffUntilMs) backoffUntilMs - now else 0L,
        )
    }

    private fun noteFailure(key: BleAdvertiserKey, openedMs: Long?, now: Long, timedOut: Boolean = false) {
        if (!cooldowns.linkEnded(key, openedMs, now, timedOut)) return
        pausedNotBeforeMs = now + pausedGapMs
        pausedGapMs = minOf(pausedGapMs * 2, PAUSED_RETRY_MAX_MS)
        failures.remove(key)
        failures[key] = now
        failures.entries.removeAll { now - it.value >= BACKOFF_WINDOW_MS }
        while (failures.size > BleCooldowns.MAX_COOLDOWNS) failures.remove(failures.keys.first())
        if (failures.size >= BACKOFF_ADVERTISERS) {
            backoffUntilMs = now + nextBackoffMs
            nextBackoffMs = minOf(nextBackoffMs * 2, BACKOFF_MAX_MS)
            failures.clear()
            resetPausedGap() // The longer pause replaces it.
        }
    }

    private fun creditGoodLinks(now: Long) {
        for ((key, opened) in open) {
            if (now - opened >= GOOD_LINK_MS && credited.add(key)) resetBackoff()
        }
    }

    private fun resetBackoff() {
        nextBackoffMs = BACKOFF_FIRST_MS
        backoffUntilMs = Long.MIN_VALUE
        failures.clear()
        resetPausedGap()
    }

    private fun resetPausedGap() {
        pausedNotBeforeMs = Long.MIN_VALUE
        pausedGapMs = RETRY_GAP_MS
    }
}
