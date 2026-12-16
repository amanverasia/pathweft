package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject

/**
 * The "Catch-up relays" setting: relays the user chose, one `host:port` per line, written to
 * `feeds.sync_from` in the node settings. The node never looks names up, so each line must be an IP
 * address and a port. The Rust node validates again; this gives a precise message before saving.
 */
object CatchupRelays {
    const val MAX = 8

    sealed class Parsed {
        data class Relays(val relays: List<String>) : Parsed()
        data class Invalid(val message: String) : Parsed()
    }

    private val ipv4 = Regex("""(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3}):(\d{1,5})""")
    private val ipv6 = Regex("""\[([0-9A-Fa-f:.]{2,45})]:(\d{1,5})""")

    private fun port(text: String): Int? = text.toIntOrNull()?.takeIf { it in 1..65535 }

    internal fun normaliseAddress(line: String): String? {
        ipv4.matchEntire(line)?.let { match ->
            val octets = match.groupValues.subList(1, 5)
            if (octets.any { (it.length > 1 && it.startsWith("0")) || it.toInt() > 255 }) return null
            val p = port(match.groupValues[5]) ?: return null
            return "${octets.joinToString(".")}:$p"
        }
        ipv6.matchEntire(line)?.let { match ->
            if (match.groupValues[1].count { it == ':' } < 2) return null
            val p = port(match.groupValues[2]) ?: return null
            return "[${match.groupValues[1]}]:$p"
        }
        return null
    }

    fun parse(text: String): Parsed {
        val relays = ArrayList<String>()
        text.split('\n').forEachIndexed { index, raw ->
            val line = raw.trim()
            if (line.isEmpty()) return@forEachIndexed
            val relay = normaliseAddress(line) ?: return Parsed.Invalid(
                "Line ${index + 1} is not an address. Use an IP address and port, like 192.168.0.5:47001. " +
                    "Names are not looked up.")
            if (relay in relays) return Parsed.Invalid("Line ${index + 1} repeats an earlier relay.")
            relays.add(relay)
            if (relays.size > MAX) return Parsed.Invalid("Use at most $MAX catch-up relays.")
        }
        return Parsed.Relays(relays)
    }

    fun format(relays: List<String>): String = relays.joinToString("\n")

    /** The relays saved in [settings] (`feeds.sync_from`). */
    fun relaysIn(settings: JSONObject): List<String> {
        val list = settings.optJSONObject("feeds")?.optJSONArray("sync_from") ?: return emptyList()
        return (0 until list.length()).mapNotNull { list.optString(it).takeIf { relay -> relay.isNotEmpty() } }
    }

    /** A copy of [settings] whose `feeds.sync_from` is exactly [relays]; other feed settings are kept. */
    fun withRelays(settings: JSONObject, relays: List<String>): JSONObject {
        val result = JSONObject(settings.toString())
        val feeds = result.optJSONObject("feeds") ?: JSONObject()
        feeds.remove("sync_from")
        if (relays.isNotEmpty()) feeds.put("sync_from", JSONArray(relays))
        if (feeds.length() == 0) result.remove("feeds") else result.put("feeds", feeds)
        return result
    }
}
