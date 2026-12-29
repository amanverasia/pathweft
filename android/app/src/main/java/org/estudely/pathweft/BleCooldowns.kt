package org.estudely.pathweft

/**
 * Advertisers to pass over after a failed or very short link: a Kotlin port of
 * `crates/pathweft-ble/src/cooldown.rs` with the same numbers (security review M-2 / B-3,
 * PENDING S-10 / S-20), plus one Android-only addition (E-106): an advertiser whose dials keep
 * timing out is paused ever longer, 60 s doubling to [MAX_TIMEOUT_COOLDOWN_MS], so one device
 * that never answers cannot hold the one-at-a-time dialler busy. A link that lasts the window
 * clears the count. Times are milliseconds from one monotonic clock chosen by the caller.
 * Pure Kotlin; not thread-safe, so the caller keeps it behind one lock or thread.
 */
internal class BleCooldowns<K : Any> {
    companion object {
        /** A link that fails, or ends within this time of opening, counts as a failed attempt. */
        const val FAILED_LINK_WINDOW_MS = 15_000L
        /** How long an advertiser with a failed attempt is paused. */
        const val COOLDOWN_MS = 60_000L
        /** The longest pause for an advertiser whose dials keep timing out (E-106). */
        const val MAX_TIMEOUT_COOLDOWN_MS = 480_000L
        /** Upper bound on remembered advertisers; many failing advertisers cannot grow memory. */
        const val MAX_COOLDOWNS = 32
    }

    private val until = HashMap<K, Long>()
    /** Consecutive timed-out dials per advertiser, oldest first; bounded like [until]. */
    private val timeouts = LinkedHashMap<K, Int>()

    /** Milliseconds left before `peer` may be tried again, or null if it is not paused. */
    fun remaining(peer: K, nowMs: Long): Long? {
        prune(nowMs)
        val end = until[peer] ?: return null
        return end - nowMs
    }

    /**
     * Record the end of a link to `peer` that opened at `openedMs` (null: it never opened).
     * A dial that timed out (`timedOut`) pauses ever longer the more often it happens in a row.
     * Returns true if the advertiser is now paused.
     */
    fun linkEnded(peer: K, openedMs: Long?, nowMs: Long, timedOut: Boolean = false): Boolean {
        if (openedMs != null && nowMs - openedMs >= FAILED_LINK_WINDOW_MS) {
            timeouts.remove(peer)
            return false
        }
        prune(nowMs)
        if (until.size >= MAX_COOLDOWNS && !until.containsKey(peer)) {
            val soonest = until.entries.minByOrNull { it.value }?.key
            if (soonest != null) {
                until.remove(soonest)
                timeouts.remove(soonest)
            }
        }
        val pauseMs = if (timedOut) {
            val count = (timeouts[peer] ?: 0) + 1
            timeouts.remove(peer)
            timeouts[peer] = count
            while (timeouts.size > MAX_COOLDOWNS) timeouts.remove(timeouts.keys.first())
            var pause = COOLDOWN_MS
            repeat(minOf(count - 1, 3)) { pause = minOf(pause * 2, MAX_TIMEOUT_COOLDOWN_MS) }
            pause
        } else {
            COOLDOWN_MS
        }
        until[peer] = nowMs + pauseMs
        return true
    }

    /** Forget `peer`'s pause and timeout count: a link that lasted proved it answers (review F2). */
    fun clear(peer: K) {
        until.remove(peer)
        timeouts.remove(peer)
    }

    internal val size: Int get() = until.size

    /** Number of advertisers currently paused; expired pauses are pruned. */
    fun activeCount(nowMs: Long): Int {
        prune(nowMs)
        return until.size
    }

    private fun prune(nowMs: Long) {
        until.entries.removeAll { it.value <= nowMs }
    }
}

/**
 * The newest advertisers seen in one scan (8, like `bluez.rs` `MAX_CANDIDATES`), oldest first.
 * `best` picks the newest one that is not paused; when every one is paused, the one whose pause
 * ends first, so a lone restarted peer is still retried (review B-3, S-20).
 */
internal class BleCandidates<T : Any>(private val max: Int = MAX_CANDIDATES) {
    companion object {
        const val MAX_CANDIDATES = 8
    }

    private val seen = ArrayList<T>()

    init {
        require(max >= 1)
    }

    /** Remember `value` as the newest. Returns the oldest one forgotten to stay within the limit. */
    fun saw(value: T): T? {
        seen.remove(value)
        seen.add(value)
        return if (seen.size > max) seen.removeAt(0) else null
    }

    fun remove(value: T) {
        seen.remove(value)
    }

    operator fun contains(value: T): Boolean = seen.contains(value)

    internal val size: Int get() = seen.size

    /** The remembered advertisers, oldest first. */
    fun all(): List<T> = ArrayList(seen)

    /**
     * The newest eligible advertiser that is not paused; if all eligible ones are paused, the one
     * whose pause ends first (ties go to the older one, as in Rust). `eligible` lets a caller leave
     * out candidates that are not ready yet; with the default every candidate counts.
     */
    fun best(cooldowns: BleCooldowns<T>, nowMs: Long, eligible: (T) -> Boolean = { true }): T? {
        var soonest: T? = null
        var soonestLeft = 0L
        for (index in seen.indices.reversed()) {
            val value = seen[index]
            if (!eligible(value)) continue
            val left = cooldowns.remaining(value, nowMs)
            if (left == null) return value
            if (soonest == null || left <= soonestLeft) {
                soonest = value
                soonestLeft = left
            }
        }
        return soonest
    }
}
