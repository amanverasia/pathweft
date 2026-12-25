package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject

/**
 * The file that the link test screen offers to share (E-100). Everything in it is listed here: a random number for
 * this run, the phone's model and Android version, the chosen number of links, the battery level at start and end,
 * links over time (with the run numbers of the linked phones), what happened to links, for every link how long it was
 * open, how much went each way and when it last answered, how often a linked phone was lost, delays, speed, why the
 * run ended and when the screen was left. No name,
 * Bluetooth address, identifier of the phone, contact or message.
 */
internal class LinkTestRecord(
    private val run: Int,
    private val model: String,
    private val android: String,
    private val limits: BleLinkLimits,
    private val startedMs: Long,
    private val batteryStart: Int,
) {
    companion object {
        const val SAMPLE_MS = 5_000L
        private const val MAX_SAMPLES = 720 // an hour
        /** The only details of a link event that the file takes over. */
        private val DETAILS = listOf("link", "origin", "age_ms", "in_bytes", "out_bytes", "reason", "held", "links")

        fun spread(values: List<Long>): JSONObject {
            val sorted = values.sorted()
            val out = JSONObject().put("count", sorted.size)
            if (sorted.isNotEmpty()) out.put("median", sorted[sorted.size / 2])
                .put("lowest", sorted.first()).put("highest", sorted.last())
            return out
        }
    }

    private val samples = JSONArray()
    private var nextSampleMs = 0L
    private val away = ArrayList<Pair<Long, Long?>>()

    /** The screen was left. */
    @Synchronized fun left(nowMs: Long) {
        if (away.size < 100 && away.lastOrNull()?.let { it.second == null } != true) away.add(nowMs to null)
    }

    @Synchronized fun returned(nowMs: Long) {
        val last = away.lastOrNull() ?: return
        if (last.second == null) away[away.lastIndex] = last.first to nowMs
    }

    @Synchronized fun sample(nowMs: Long, up: Int, dialled: Int, neighbours: List<Int>, silent: Int) {
        if (nowMs < nextSampleMs || samples.length() >= MAX_SAMPLES) return
        nextSampleMs = nowMs + SAMPLE_MS
        samples.put(JSONObject().put("s", (nowMs - startedMs) / 1000).put("up", up).put("dialled", dialled)
            .put("phones", JSONArray(neighbours)).put("silent", silent))
    }

    /** [trace] is [BleTrace.json]. [ended] is why the run ended, or "not_ended" in a save while it runs. */
    @Synchronized fun json(nowMs: Long, batteryEnd: Int, node: LinkTestNode, trace: JSONObject, ended: String):
        JSONObject {
        val events = JSONArray()
        val all = trace.getJSONArray("events")
        for (i in 0 until all.length()) {
            val from = all.getJSONObject(i)
            if (from.getLong("at_ms") < startedMs) continue
            val event = JSONObject().put("s", (from.getLong("at_ms") - startedMs) / 1000).put("what", from.getString("what"))
            for (key in DETAILS) if (from.has(key)) event.put(key, from.get(key))
            from.optString("reason").takeIf { it.isNotEmpty() }?.let { event.put("reason", BleTrace.clean(it)) }
            events.put(event)
        }
        val (direct, twoHops) = node.delays()
        return JSONObject().put("test", "pathweft-link-test-1").put("run", run)
            .put("model", model).put("android", android)
            .put("total", limits.total).put("kept_accepted", limits.keptAccepted).put("kept_dialled", limits.keptDialled)
            .put("seconds", (nowMs - startedMs) / 1000)
            .put("battery_start", batteryStart).put("battery_end", batteryEnd)
            .put("samples", samples).put("counts", trace.getJSONObject("counts")).put("events", events)
            .put("round_trip_ms", JSONObject().put("direct", spread(direct)).put("two_hops", spread(twoHops))
                .put("lost", node.lost))
            .put("burst_bytes_per_s", spread(synchronized(node) { node.speeds.toList() }))
            .put("second_links_closed", node.secondLinksClosed).put("phones_lost", node.phonesLost)
            .put("links", node.linkRecords(startedMs)).put("silent_links", node.silentLinksSeen())
            .put("bursts_started", node.burstsStarted)
            .put("bursts_unfinished", node.burstsStarted - node.burstsFinished)
            .put("stack_ceiling_applied", limits.appliesStackCeiling)
            .put("ended", ended).put("away_s", JSONArray(away.map { (from, to) ->
                JSONArray().put((from - startedMs) / 1000).put(to?.let { (it - startedMs) / 1000 } ?: JSONObject.NULL)
            }))
    }
}
