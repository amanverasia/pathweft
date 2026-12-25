package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject

/**
 * The last things that happened to Bluetooth links, for test runs (E-100): debug builds hand it out, release builds
 * never do. It holds no address, channel number or name, and no content. Safe to call from several threads.
 */
internal class BleTrace(private val clock: () -> Long = { 0L }, private val keep: Int = KEEP) {
    companion object {
        const val KEEP = 500
        private val ADDRESS = Regex("(?i)([0-9a-f]{2}[:_-]){5}[0-9a-f]{2}")

        /** An exception's text, short and without anything that looks like a Bluetooth address. */
        fun clean(text: String?): String = (text ?: "no message").replace(ADDRESS, "[address]").take(120)
    }

    private val events = ArrayDeque<JSONObject>()
    private val counts = sortedMapOf<String, Int>()

    @Synchronized fun add(what: String, details: JSONObject.() -> Unit = {}) {
        val event = JSONObject().put("at_ms", clock()).put("what", what)
        event.details()
        counts[what] = (counts[what] ?: 0) + 1
        events.addLast(event)
        while (events.size > keep) events.removeFirst()
    }

    @Synchronized fun json(): JSONObject {
        val list = JSONArray()
        events.forEach { list.put(it) }
        val totals = JSONObject()
        counts.forEach { (what, count) -> totals.put(what, count) }
        return JSONObject().put("now_ms", clock()).put("counts", totals).put("events", list)
    }
}
