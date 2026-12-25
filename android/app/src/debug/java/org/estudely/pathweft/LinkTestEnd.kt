package org.estudely.pathweft

/**
 * When a link test run ends by itself (E-100): after [MAX_RUN_MS], or once the screen has been away for [AWAY_MS]. A
 * short glance at another app does not end it. Times are from one clock; the caller keeps it behind its lock.
 */
internal class LinkTestEnd(private val startedMs: Long) {
    companion object {
        const val MAX_RUN_MS = 10 * 60_000L
        const val AWAY_MS = 30_000L
        const val TIME = "time"
        const val LEFT = "left"
        const val CLOSED = "closed"
        const val BUTTON = "button"
    }

    private var leftMs: Long? = null

    fun left(nowMs: Long) {
        if (leftMs == null) leftMs = nowMs
    }

    /** Back on the screen. Returns why the run is over, if it was away too long or ran out of time meanwhile. */
    fun returned(nowMs: Long): String? = due(nowMs).also { if (it == null) leftMs = null }

    /** Why the run has to end now, or null. */
    fun due(nowMs: Long): String? = when {
        leftMs?.let { nowMs - it >= AWAY_MS } == true -> LEFT
        nowMs - startedMs >= MAX_RUN_MS -> TIME
        else -> null
    }
}
