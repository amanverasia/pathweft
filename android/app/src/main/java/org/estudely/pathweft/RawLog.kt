package org.estudely.pathweft

import org.json.JSONObject
import java.time.Instant
import java.time.format.DateTimeFormatter

/**
 * The whole short log of the node (`lately` in its `network` answer, newest first, at most 50 lines, only in memory),
 * for the page "Log, fixed routes and raw settings". The Network screen shows three of its lines; this shows every
 * one, links to devices nearby too, with seconds. It names people by the names the owner gave them, or by the start
 * of their ID, and never a message or a device in between. No Android types: RawLogTest checks it.
 */
internal object RawLog {
    data class Line(val time: String, val text: String)

    fun lines(reply: JSONObject, names: Map<String, String>, times: NetworkTimes, nowMs: Long, network: NetworkTexts, texts: SettingsTexts): List<Line> {
        val lately = reply.optJSONArray("lately") ?: return emptyList()
        val clock = DateTimeFormatter.ofPattern(if (times.is24Hour) "H:mm:ss" else "h:mm:ss a", times.locale)
        val day = DateTimeFormatter.ofPattern("d MMM", times.locale)
        val today = Instant.ofEpochMilli(nowMs).atZone(times.zone).toLocalDate()
        fun name(id: String) = names[id]?.takeIf { it.isNotBlank() }?.let { FeedText.clean(it, FeedText.MAX_NAME) } ?: SavedMessages.shortId(id)
        return List(lately.length()) { lately.optJSONObject(it) }.mapNotNull { row ->
            val what = row?.optString("what").orEmpty()
            if (row == null || what.isEmpty() || !row.has("at_ms")) return@mapNotNull null
            val at = Instant.ofEpochMilli(row.optLong("at_ms")).atZone(times.zone)
            val time = if (at.toLocalDate() == today) clock.format(at) else day.format(at) + ", " + clock.format(at)
            val who = row.optString("contact").takeIf { it.isNotEmpty() }?.let(::name)
            val hops = if (row.has("hops") && !row.isNull("hops")) row.optInt("hops") else null
            val over = when (connectionLink(row.optNonEmptyString("over"), row.optNonEmptyString("transport"))) {
                ConnectionLink.BLUETOOTH -> texts.text(SettingsMsg.LOG_OVER_BLUETOOTH)
                ConnectionLink.SAME_WIFI -> texts.text(SettingsMsg.LOG_OVER_LAN)
                ConnectionLink.WIFI_AWARE -> texts.text(SettingsMsg.LOG_OVER_WIFI_AWARE)
                ConnectionLink.WIFI_DIRECT -> texts.text(SettingsMsg.LOG_OVER_WIFI_DIRECT)
                ConnectionLink.DIRECT_WIFI -> texts.text(SettingsMsg.LOG_OVER_DIRECT_WIFI)
                ConnectionLink.FIXED, ConnectionLink.OTHER -> texts.text(SettingsMsg.LOG_OVER_OTHER)
            }
            val text = when {
                what == "confirmed" && who != null -> network.text(Msg.LATELY_CONFIRMED, who)
                what == "path_found" && who != null -> when (hops) {
                    null -> network.text(Msg.LATELY_FOUND, who)
                    1 -> network.text(Msg.LATELY_FOUND_DIRECT, who)
                    else -> network.text(Msg.LATELY_FOUND_HOPS, who, hops)
                }
                what == "path_lost" && who != null -> network.text(Msg.LATELY_LOST, who)
                what == "passed_on" -> row.optLong("count", 1).toInt().let { network.plural(Plural.LATELY_PASSED_ON, it, it) }
                what == "link_opened" -> texts.text(SettingsMsg.LOG_LINK_OPENED, over)
                what == "link_closed" -> texts.text(SettingsMsg.LOG_LINK_CLOSED, over)
                // A kind of line this app does not know yet: its own word, which names nobody.
                else -> FeedText.clean(what, 40)
            }
            Line(time, text)
        }
    }
}
