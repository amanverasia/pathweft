package org.estudely.pathweft.mini

/** Sliding-window limiter for bridge calls (pure Kotlin, tested on the JVM). */
class SlidingRateLimiter(private val limit: Int, private val windowMs: Long) {
    private val marks = ArrayDeque<Long>()

    @Synchronized
    fun allow(nowMs: Long): Boolean {
        while (marks.isNotEmpty() && nowMs - marks.first() >= windowMs) marks.removeFirst()
        if (marks.size >= limit) return false
        marks.addLast(nowMs)
        return true
    }
}
