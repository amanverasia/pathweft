package org.estudely.pathweft

import org.json.JSONObject
import java.time.Instant
import java.time.LocalDate
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.time.format.FormatStyle
import java.time.format.TextStyle
import java.util.Locale

/*
 * What the Network screen shows, worked out from the node's `network` reply, the state of Bluetooth, the names the
 * owner gave and the time. No Android types: the screen only draws the result, and JVM tests check every state.
 */

/** Connection link labels shared across Network, Chat, Person, Group details, and Raw Log. */
internal enum class ConnectionLink { BLUETOOTH, SAME_WIFI, WIFI_AWARE, WIFI_DIRECT, DIRECT_WIFI, FIXED, OTHER;
    // A relay is a service, never a local route or a hop in a group path.
    object INTERNET {
        const val key = "internet"
    }
}

internal fun connectionLink(over: String?, transport: String?): ConnectionLink = when (over) {
    "bluetooth" -> ConnectionLink.BLUETOOTH
    "lan" -> ConnectionLink.SAME_WIFI
    "direct_wifi" -> when (transport) {
        "wifi_aware" -> ConnectionLink.WIFI_AWARE
        "wifi_direct" -> ConnectionLink.WIFI_DIRECT
        else -> ConnectionLink.DIRECT_WIFI
    }
    "fixed" -> ConnectionLink.FIXED
    else -> ConnectionLink.OTHER
}

internal fun JSONObject.optNonEmptyString(name: String): String? =
    if (has(name) && !isNull(name)) optString(name).takeIf { it.isNotEmpty() } else null

/** The node's answer to `{"command":"network"}`. Everything but `id`, `at_ms` and `what` can be missing. */
internal data class NetworkReply(
    val sinceMs: Long?,
    val nowMs: Long?,
    val findsPaths: Boolean,
    val relay: Boolean?,
    val passedOn: Long?,
    val people: List<Person>,
    val lately: List<Event>,
    val links: List<Link> = emptyList(),
    /** Messages that left and confirmations that came, newest first. */
    val moves: List<NetworkMove> = emptyList(),
) {
    /** [over] is "bluetooth", "lan", "direct_wifi", "other" or "fixed"; a fixed route has no hops. */
    data class Path(val over: String, val fewest: Int?, val most: Int?, val transport: String? = null,
        val link: Long? = null, val sinceMs: Long? = null)
    data class Link(val key: Long, val over: String, val transport: String? = null, val neighbour: Boolean = false,
        val same: Long? = null, val contact: String? = null)
    data class Person(val id: String, val path: Path?, val looking: Boolean, val reachedMs: Long?, val waiting: Int)
    data class Event(val atMs: Long, val what: String, val contact: String?, val hops: Int?, val count: Long?)

    companion object {
        /** A row that cannot be read is left out; a missing field is no reason to show nothing. */
        fun parse(json: JSONObject): NetworkReply {
            fun long(from: JSONObject, key: String) = (from.opt(key) as? Number)
                ?.takeIf { it is Int || it is Long }?.toLong()?.takeIf { it >= 0L }
            fun key(row: JSONObject, field: String) = (row.opt(field) as? Number)
                ?.takeIf { it is Int || it is Long }?.toLong()?.takeIf { it in 0..0xffffffffL }
            fun hop(hops: org.json.JSONArray?, index: Int) = (hops?.opt(index) as? Number)
                ?.takeIf { it is Int || it is Long }?.toLong()?.takeIf { it in 0L..255L }?.toInt()
            fun string(row: JSONObject, field: String) = (row.opt(field) as? String)?.takeIf { it.isNotBlank() }
            val links = json.optJSONArray("links")
            val people = json.optJSONArray("people")
            val lately = json.optJSONArray("lately")
            return NetworkReply(
                long(json, "since_ms"), long(json, "now_ms"), json.optBoolean("finds_paths", true),
                if (json.has("relay") && !json.isNull("relay")) json.optBoolean("relay") else null,
                long(json, "passed_on"),
                List(people?.length() ?: 0) { people?.optJSONObject(it) }.mapNotNull { row ->
                    val id = row?.optString("id").orEmpty()
                    if (row == null || id.isEmpty()) return@mapNotNull null
                    val path = row.optJSONObject("path")?.let { found ->
                        val hops = found.optJSONArray("hops")
                        val transport = found.optNonEmptyString("transport")
                        Path(found.optString("over", "other"), hop(hops, 0), hop(hops, 1),
                            transport, key(found, "link"), long(found, "since_ms"))
                    }
                    Person(id, path, row.optBoolean("looking"), long(row, "reached_ms"), row.optInt("waiting"))
                },
                List(lately?.length() ?: 0) { lately?.optJSONObject(it) }.mapNotNull { row ->
                    val what = row?.optString("what").orEmpty()
                    val atMs = if (row != null && what.isNotEmpty()) long(row, "at_ms") else null
                    if (row == null || atMs == null) return@mapNotNull null
                    Event(atMs, what, row.optString("contact").ifEmpty { null },
                        if (row.has("hops") && !row.isNull("hops")) row.optInt("hops") else null, long(row, "count"))
                },
                List(links?.length() ?: 0) { links?.optJSONObject(it) }.mapNotNull { row ->
                    if (row == null) return@mapNotNull null
                    Link(key(row, "key") ?: return@mapNotNull null, string(row, "over") ?: return@mapNotNull null,
                        string(row, "transport"), row.opt("neighbour") == true, key(row, "same"), string(row, "contact"))
                }.distinctBy { it.key },
                NetworkMoves.parse(json),
            )
        }
    }
}

/** What the phone says about Bluetooth. */
internal data class BluetoothInput(
    /** Android before 10 has no Bluetooth links. */
    val tooOld: Boolean = false,
    val adapter: Adapter = Adapter.ON,
    /** Listening needs a permission the owner has not given. */
    val missingPermission: Boolean = false,
    /** Android 12 and later may look for other devices; it needs its own permission. */
    val canLookForOthers: Boolean = true,
    val lookingNeedsPermission: Boolean = false,
    val listening: Boolean = false,
    /** The owner switched it on and Pathweft waits for it. */
    val wanted: Boolean = false,
    val links: Int = 0,
    val maxLinks: Int = 4,
    /** The app's own text about a problem. */
    val error: String? = null,
) {
    enum class Adapter { MISSING, OFF, ON }
}

/** What the node says about the Wi-Fi (E-18): it announces itself there, and how many devices it found. */
internal data class LanInput(
    val on: Boolean = false,
    val links: Int = 0,
    val unreachable: Int = 0,
) {
    companion object {
        /** From the node's `status` (`discovery.lan`); missing parts read as nothing found. */
        fun parse(status: JSONObject?): LanInput {
            val lan = status?.optJSONObject("discovery")?.optJSONObject("lan") ?: return LanInput()
            return LanInput(
                lan.optBoolean("on"),
                lan.optInt("links").coerceAtLeast(0),
                lan.optInt("unreachable").coerceAtLeast(0),
            )
        }
    }
}

/** What the phone says about router-free Direct Wi-Fi over Wi-Fi Aware (E-79, D-70). */
internal data class WifiAwareInput(
    val supported: Boolean = false,
    val tooOld: Boolean = false,
    val available: Boolean = false,
    val missingPermission: Boolean = false,
    val active: Boolean = false,
    val links: Int = 0,
    val maxLinks: Int = WifiAwarePolicy.MAX_TOTAL_LINKS,
    val error: String? = null,
) {
    companion object {
        /** From `NodeController.snapshot` (`wifi_aware`); missing parts read as unsupported. */
        fun parse(status: JSONObject?): WifiAwareInput {
            val wa = status?.optJSONObject("wifi_aware") ?: return WifiAwareInput()
            val max = wa.optInt("max_links", WifiAwarePolicy.MAX_TOTAL_LINKS)
                .coerceIn(1, WifiAwarePolicy.MAX_TOTAL_LINKS)
            return WifiAwareInput(
                supported = wa.optBoolean("supported"),
                tooOld = wa.optBoolean("too_old"),
                available = wa.optBoolean("available"),
                missingPermission = wa.optBoolean("missing_permission"),
                active = wa.optBoolean("active"),
                links = wa.optInt("links").coerceAtLeast(0),
                maxLinks = max,
                error = wa.optString("error").takeIf { it != "null" && it.isNotEmpty() },
            )
        }
    }
}

/** What the phone says about router-free Direct Wi-Fi over Wi-Fi Direct (E-80, D-71). */
internal data class WifiDirectInput(
    val supported: Boolean = false,
    val tooOld: Boolean = false,
    val available: Boolean = false,
    val missingPermission: Boolean = false,
    val blocked: Boolean = false,
    val active: Boolean = false,
    val links: Int = 0,
    val maxLinks: Int = WifiDirectPolicy.MAX_CLIENTS,
    val role: String = "idle",
    val window: Boolean = false,
    val error: String? = null,
) {
    companion object {
        /** From `NodeController.snapshot` (`wifi_direct`); missing parts read as unsupported. */
        fun parse(status: JSONObject?): WifiDirectInput {
            val wd = status?.optJSONObject("wifi_direct") ?: return WifiDirectInput()
            val max = wd.optInt("max_links", WifiDirectPolicy.MAX_CLIENTS)
                .coerceIn(1, WifiDirectPolicy.MAX_CLIENTS)
            return WifiDirectInput(
                supported = wd.optBoolean("supported"),
                tooOld = wd.optBoolean("too_old"),
                available = wd.optBoolean("available"),
                missingPermission = wd.optBoolean("missing_permission"),
                blocked = wd.optBoolean("blocked"),
                active = wd.optBoolean("active"),
                links = wd.optInt("links").coerceAtLeast(0),
                maxLinks = max,
                role = wd.optString("role", "idle").ifEmpty { "idle" },
                window = wd.optBoolean("window"),
                error = wd.optString("error").takeIf { it != "null" && it.isNotEmpty() },
            )
        }
    }
}

/** What waits for the owner, at the top of the screen. */
internal data class Needs(
    val olderIdentity: Boolean = false,
    val restartRequests: Int = 0,
    val invitations: Int = 0,
    val localNetworkRefused: Boolean = false,
)

internal data class Contact(val id: String, val name: String?)

internal class NetworkTimes(val zone: ZoneId, val locale: Locale, val is24Hour: Boolean)

internal data class NetworkInput(
    /** The node runs. */
    val running: Boolean,
    /** The service runs and the node is not up yet. */
    val starting: Boolean = false,
    /** Null with the network off, and until the first answer. */
    val reply: NetworkReply? = null,
    /** The contacts of the owner who are not blocked, with the names the owner gave. Null until they were read. */
    val contacts: List<Contact>? = emptyList(),
    /** The saved relay setting; the running node's own answer counts when there is one. */
    val relayOn: Boolean = true,
    val bluetooth: BluetoothInput = BluetoothInput(),
    val wifiConnected: Boolean = false,
    val needs: Needs = Needs(),
    val unreadChats: Int = 0,
    val appsAsking: Int = 0,
    val nowMs: Long,
    val times: NetworkTimes,
    val lan: LanInput = LanInput(),
    val wifiAware: WifiAwareInput = WifiAwareInput(),
    val wifiDirect: WifiDirectInput = WifiDirectInput(),
    val internet: InternetModel,
    val internetText: String = "",
    val requestText: String = "",
    val changedContact: String? = null,
)

internal enum class Action {
    REVIEW_INTERNET_REQUESTS, REVIEW_INTERNET_RELAYS, INTERNET_SETTINGS,
    TURN_ON_BLUETOOTH, ALLOW_BLUETOOTH, START_BLUETOOTH, OPEN_SETTINGS,
    OLDER_IDENTITY, ANSWER_RESTART, REVIEW_INVITATIONS, ALLOW_LOCAL_NETWORK, ALLOW_NEARBY_WIFI,
}

/** A button that comes with a row: its label, and what it does. */
internal data class Offer(val label: String, val action: Action)

internal enum class Tone { NORMAL, ATTENTION }

/** The line from a connection to a person: one ring per device in between, or only an open ring without a path. */
internal sealed interface Line {
    data class Branch(val rings: Int, val last: Boolean) : Line
    object Away : Line
}

internal sealed interface Item {
    val key: String

    data class MapLink(override val key: String, val label: String) : Item
    data class Need(override val key: String, val text: String, val button: Offer) : Item
    data class Connection(
        override val key: String, val kind: Kind, val title: String, val text: String, val state: State,
        val button: Offer?, val hasPeople: Boolean,
    ) : Item {
        enum class Kind { BLUETOOTH, WIFI, OTHER, INTERNET }
        enum class State { LIVE, IDLE, BAD }
    }
    data class Person(
        override val key: String, val id: String, val name: String, val text: String?, val looking: String?,
        val waiting: String?, val line: Line, val description: String, val writeDescription: String,
    ) : Item
    data class Heading(override val key: String, val text: String) : Item
    data class Note(override val key: String, val text: String, val button: Offer? = null) : Item
    data class Actions(override val key: String, val highlightFirst: Boolean) : Item
    data class Relay(override val key: String, val title: String, val text: String, val on: Boolean) : Item
    /** [timeWidth] is the widest time of the format in use: every row keeps the same room for its time. */
    data class Log(override val key: String, val time: String, val text: String, val timeWidth: String) : Item
}

internal data class NetworkScreen(
    val status: String,
    val tone: Tone,
    val switchOn: Boolean,
    val switchDescription: String,
    val items: List<Item>,
    val unreadChats: Int,
    val appsAsking: Int,
    val chatsDescription: String,
    val appsDescription: String,
)

/** Every text of the screen. The Android side reads them from `res/values/network.xml`. */
internal enum class Msg {
    INTERNET_REVIEW,
    INTERNET_CONTACT,
    INTERNET_MOVED,
    LINK_INTERNET,
    SEE_MAP, STATUS_OFF, STARTING, STATUS_ON, STATUS_ON_SINCE, STATUS_NOBODY, STATUS_LOOKING, SWITCH_DESCRIPTION,
    BLUETOOTH, BLUETOOTH_OFF_TITLE, BLUETOOTH_OFF_TEXT, BLUETOOTH_TURN_ON, ALLOW, BLUETOOTH_NEEDS_PERMISSION,
    BLUETOOTH_LINKS, BLUETOOTH_LOOKING, BLUETOOTH_FOUND_ONLY, BLUETOOTH_NO_SCAN, BLUETOOTH_IDLE, BLUETOOTH_START,
    BLUETOOTH_TOO_OLD, BLUETOOTH_MISSING, CONNECTION_OFF, WIFI, WIFI_CONNECTED, WIFI_NOT_CONNECTED, WIFI_LOOKING,
    WIFI_ROUTER_BLOCKED, WIFI_DIRECT_LOOKING_AWARE, WIFI_DIRECT_LOOKING_P2P, WIFI_DIRECT_LOOKING_BOTH,
    WIFI_DIRECT_NEEDS_PERMISSION, WIFI_DIRECT_TOO_OLD, WIFI_DIRECT_UNAVAILABLE, FIXED_ROUTE,
    LINK_BLUETOOTH, LINK_SAME_WIFI, LINK_WIFI_AWARE, LINK_WIFI_DIRECT, LINK_DIRECT_WIFI, LINK_OTHER, PATH_WITH_LINK,
    OTHER_TITLE, OTHER_TEXT,
    PATH_DIRECT, PATH_HOPS_ONE_DEVICE, PATH_HOPS_OTHER_DEVICES, PATH_THROUGH_OTHERS, PATH_IN_REACH,
    NO_PATH_TITLE, LAST_REACHED, NOT_REACHED_YET, YESTERDAY, LOOKING, WAITING_GO_OUT, FINDING_OFF, SETTINGS,
    NOBODY_ADDED, ADD_PERSON, MY_CARD,
    RELAY_TITLE, RELAY_OFF, RELAY_WAITING,
    LATELY_TITLE, LATELY_CONFIRMED, LATELY_FOUND, LATELY_FOUND_HOPS, LATELY_FOUND_DIRECT, LATELY_LOST,
    NEED_OLDER_IDENTITY, NEED_REVIEW, NEED_ANSWER, NEED_LOCAL_NETWORK,
    PERSON_IN_REACH, PERSON_AWAY, WRITE_TO, NAV_CHATS, NAV_APPS,
}

/** The texts that have a number in them: the form follows the number. */
internal enum class Plural {
    PEOPLE_IN_REACH, MESSAGES_WAITING, RELAY_COUNT, RELAY_COUNT_UNKNOWN, LATELY_PASSED_ON, NEED_RESTART,
    NEED_INVITATIONS, NAV_CHATS_UNREAD, NAV_APPS_ASKING, WIFI_DEVICES,
    WIFI_DIRECT_DEVICES_AWARE, WIFI_DIRECT_DEVICES_P2P, WIFI_DIRECT_DEVICES_BOTH,
}

internal interface NetworkTexts {
    fun text(id: Msg, vararg args: Any): String
    fun plural(id: Plural, count: Int, vararg args: Any): String
}

internal object NetworkModel {
    /** So many devices in between are drawn; more would not fit the line, and the text says the number. */
    private const val MOST_RINGS = 3
    private const val LATELY_LINES = 3
    private const val WEEK_DAYS = 6L

    fun build(input: NetworkInput, texts: NetworkTexts): NetworkScreen {
        val reply = input.reply.takeIf { input.running }
        val now = reply?.nowMs ?: input.nowMs
        val names = input.contacts.orEmpty().associate { it.id to it.name }
        fun name(id: String) = names[id]?.takeIf { it.isNotBlank() } ?: SavedMessages.shortId(id)
        val clock = Clock(input.times, now, texts)
        val people = people(input, reply)
        val reached = people.filter { it.path != null }
        val away = people.filter { it.path == null }

        val items = mutableListOf<Item>()
        items += needs(input.needs, texts)
        val internet = input.internet
        if (internet.enabled) {
            if (internet.requests > 0) items += Item.Need("need-internet-requests", input.requestText,
                Offer(texts.text(Msg.INTERNET_REVIEW), Action.REVIEW_INTERNET_REQUESTS))
            if (internet.changes > 0) {
                val who = input.changedContact?.takeIf { internet.changes == 1 }?.let(::name) ?: texts.text(Msg.INTERNET_CONTACT)
                items += Item.Need("need-internet-relays", texts.text(Msg.INTERNET_MOVED, who),
                    Offer(texts.text(Msg.INTERNET_REVIEW), Action.REVIEW_INTERNET_RELAYS))
            }
        }
        val groups = reached.groupBy { group(it.path!!) }
        fun branch(kind: Item.Connection.Kind) = groups[kind].orEmpty()
            .sortedWith(compareBy({ it.path!!.fewest ?: Int.MAX_VALUE }, { name(it.id).lowercase() }, { it.id }))
            .let { sorted -> sorted.mapIndexed { index, person -> reachedRow(person, name(person.id), index == sorted.lastIndex, texts) } }
        val bluetoothPeople = branch(Item.Connection.Kind.BLUETOOTH)
        items += bluetoothConnection(input, texts, bluetoothPeople.isNotEmpty())
        items += bluetoothPeople
        val wifiPeople = branch(Item.Connection.Kind.WIFI)
        items += wifiConnection(input, texts, wifiPeople.isNotEmpty())
        items += wifiPeople
        val otherPeople = branch(Item.Connection.Kind.OTHER)
        if (otherPeople.isNotEmpty()) {
            items += Item.Connection("other", Item.Connection.Kind.OTHER, texts.text(Msg.OTHER_TITLE),
                texts.text(Msg.OTHER_TEXT), Item.Connection.State.LIVE, null, true)
            items += otherPeople
        }

        if (internet.enabled) items += Item.Connection(ConnectionLink.INTERNET.key, Item.Connection.Kind.INTERNET,
            texts.text(Msg.LINK_INTERNET), input.internetText, when {
                internet.attention -> Item.Connection.State.BAD
                internet.state == "on" -> Item.Connection.State.LIVE
                else -> Item.Connection.State.IDLE
            }, null, false)
        items += Item.MapLink("map", texts.text(Msg.SEE_MAP))
        val findingOff = reply != null && !reply.findsPaths
        if (away.isNotEmpty()) {
            items += Item.Heading("no-path", texts.text(Msg.NO_PATH_TITLE))
            items += awayRows(away, ::name, reply != null, clock, texts, internet)
            if (findingOff) items += Item.Note("finding-off", texts.text(Msg.FINDING_OFF), Offer(texts.text(Msg.SETTINGS), Action.OPEN_SETTINGS))
            if (away.any { it.waiting > 0 }) items += Item.Note("waiting-go-out", texts.text(Msg.WAITING_GO_OUT))
        }
        // Until the contacts are read, nobody can be said to be missing.
        val nobody = input.contacts != null && people.isEmpty()
        if (nobody) items += Item.Note("nobody-added", texts.text(Msg.NOBODY_ADDED))
        items += Item.Actions("actions", highlightFirst = nobody)
        items += relay(input, reply, clock, texts)
        if (reply != null) {
            val lines = lately(reply, names.keys + people.map { it.id }, ::name, clock, texts)
            if (lines.isNotEmpty()) { items += Item.Heading("lately", texts.text(Msg.LATELY_TITLE)); items += lines }
        }

        val (status, tone) = status(input, reply, people, reached.size, clock, texts)
        return NetworkScreen(status, tone, input.running || input.starting, texts.text(Msg.SWITCH_DESCRIPTION), items,
            input.unreadChats, input.appsAsking,
            if (input.unreadChats > 0) texts.plural(Plural.NAV_CHATS_UNREAD, input.unreadChats, input.unreadChats) else texts.text(Msg.NAV_CHATS),
            if (input.appsAsking > 0) texts.plural(Plural.NAV_APPS_ASKING, input.appsAsking, input.appsAsking) else texts.text(Msg.NAV_APPS))
    }

    internal fun people(input: NetworkInput, reply: NetworkReply?): List<NetworkReply.Person> = when {
        input.contacts == null -> emptyList()
        reply != null -> reply.people
        // No answer yet: the first search is about to begin, so nobody is called out of reach yet.
        else -> input.contacts.map { NetworkReply.Person(it.id, null, input.running, null, 0) }
    }

    private fun group(path: NetworkReply.Path) = when (path.over) {
        "bluetooth" -> Item.Connection.Kind.BLUETOOTH
        "lan", "direct_wifi", "fixed" -> Item.Connection.Kind.WIFI
        else -> Item.Connection.Kind.OTHER
    }

    internal fun status(
        input: NetworkInput, reply: NetworkReply?, people: List<NetworkReply.Person>, reached: Int, clock: Clock, texts: NetworkTexts,
    ): Pair<String, Tone> {
        if (!input.running) return (if (input.starting) texts.text(Msg.STARTING) else texts.text(Msg.STATUS_OFF)) to Tone.NORMAL
        val searching = people.any { it.path == null && it.looking }
        // Nobody in reach is a warning only when nobody is being looked for either: right after the screen opens the
        // node has no paths and its first searches are still running.
        if (reply != null && people.isNotEmpty() && reached == 0 && !searching) return texts.text(Msg.STATUS_NOBODY) to Tone.ATTENTION
        val on = reply?.sinceMs?.let { texts.text(Msg.STATUS_ON_SINCE, clock.time(it)) } ?: texts.text(Msg.STATUS_ON)
        val count = when {
            reply == null || people.isEmpty() -> ""
            reached == 0 -> " " + texts.text(Msg.STATUS_LOOKING)
            else -> " " + texts.plural(Plural.PEOPLE_IN_REACH, people.size, reached, people.size)
        }
        return (on + count) to Tone.NORMAL
    }

    private fun needs(needs: Needs, texts: NetworkTexts): List<Item> = listOfNotNull(
        needs.olderIdentity.takeIf { it }?.let {
            Item.Need("need-identity", texts.text(Msg.NEED_OLDER_IDENTITY), Offer(texts.text(Msg.NEED_REVIEW), Action.OLDER_IDENTITY))
        },
        needs.localNetworkRefused.takeIf { it }?.let {
            Item.Need("need-local-network", texts.text(Msg.NEED_LOCAL_NETWORK), Offer(texts.text(Msg.ALLOW), Action.ALLOW_LOCAL_NETWORK))
        },
        needs.restartRequests.takeIf { it > 0 }?.let {
            Item.Need("need-restart", texts.plural(Plural.NEED_RESTART, it, it), Offer(texts.text(Msg.NEED_ANSWER), Action.ANSWER_RESTART))
        },
        needs.invitations.takeIf { it > 0 }?.let {
            Item.Need("need-invitations", texts.plural(Plural.NEED_INVITATIONS, it, it), Offer(texts.text(Msg.NEED_REVIEW), Action.REVIEW_INVITATIONS))
        },
    )

    private fun bluetoothConnection(input: NetworkInput, texts: NetworkTexts, hasPeople: Boolean): Item.Connection {
        val bluetooth = input.bluetooth
        val title = texts.text(Msg.BLUETOOTH)
        fun row(text: String, state: Item.Connection.State, button: Offer? = null, heading: String = title) =
            Item.Connection("bluetooth", Item.Connection.Kind.BLUETOOTH, heading, text, state, button, hasPeople)
        val idle = Item.Connection.State.IDLE
        val bad = Item.Connection.State.BAD
        return when {
            !input.running -> row(texts.text(if (input.starting) Msg.STARTING else Msg.CONNECTION_OFF), idle)
            bluetooth.tooOld -> row(texts.text(Msg.BLUETOOTH_TOO_OLD), bad)
            bluetooth.adapter == BluetoothInput.Adapter.MISSING -> row(texts.text(Msg.BLUETOOTH_MISSING), idle)
            bluetooth.adapter == BluetoothInput.Adapter.OFF -> row(texts.text(Msg.BLUETOOTH_OFF_TEXT), bad,
                Offer(texts.text(Msg.BLUETOOTH_TURN_ON), Action.TURN_ON_BLUETOOTH), texts.text(Msg.BLUETOOTH_OFF_TITLE))
            !bluetooth.listening && bluetooth.missingPermission -> row(texts.text(Msg.BLUETOOTH_NEEDS_PERMISSION), bad,
                Offer(texts.text(Msg.ALLOW), Action.ALLOW_BLUETOOTH))
            !bluetooth.error.isNullOrEmpty() -> row(bluetooth.error, bad)
            bluetooth.listening -> {
                val text = when {
                    bluetooth.links > 0 -> texts.text(Msg.BLUETOOTH_LINKS, bluetooth.links, bluetooth.maxLinks)
                    bluetooth.canLookForOthers -> texts.text(Msg.BLUETOOTH_LOOKING)
                    else -> texts.text(Msg.BLUETOOTH_FOUND_ONLY)
                }
                if (bluetooth.canLookForOthers && bluetooth.lookingNeedsPermission) {
                    row(text + "\n" + texts.text(Msg.BLUETOOTH_NO_SCAN), Item.Connection.State.LIVE, Offer(texts.text(Msg.ALLOW), Action.ALLOW_BLUETOOTH))
                } else row(text, Item.Connection.State.LIVE)
            }
            bluetooth.wanted -> row(texts.text(Msg.STARTING), idle)
            else -> row(texts.text(Msg.BLUETOOTH_IDLE), idle, Offer(texts.text(Msg.BLUETOOTH_START), Action.START_BLUETOOTH))
        }
    }

    private fun wifiConnection(input: NetworkInput, texts: NetworkTexts, hasPeople: Boolean): Item.Connection {
        val title = texts.text(Msg.WIFI)
        fun row(text: String, state: Item.Connection.State, button: Offer? = null) =
            Item.Connection("wifi", Item.Connection.Kind.WIFI, title, text, state, button, hasPeople)
        if (!input.running) return row(texts.text(Msg.CONNECTION_OFF), Item.Connection.State.IDLE)

        val lanLine = when {
            // E-18: the Pathweft devices that the phone found on this Wi-Fi by itself, people or not.
            input.lan.links > 0 -> texts.plural(Plural.WIFI_DEVICES, input.lan.links, input.lan.links)
            input.lan.on && input.lan.unreachable > 0 -> texts.text(Msg.WIFI_ROUTER_BLOCKED)
            input.lan.on -> texts.text(Msg.WIFI_LOOKING)
            input.wifiConnected -> texts.text(Msg.WIFI_CONNECTED)
            else -> null
        }

        val wa = input.wifiAware
        val wd = input.wifiDirect
        val anySupported = wa.supported || wd.supported
        val anyTooOld = !anySupported && (wa.tooOld || wd.tooOld)
        val directLinks = wa.links + wd.links
        val missingPerm = (wa.supported && wa.missingPermission) || (wd.supported && wd.missingPermission)
        val waError = wa.error?.takeIf { it.isNotEmpty() }
        val wdError = wd.error?.takeIf { it.isNotEmpty() }
        val directError = waError ?: wdError
        val waActive = wa.active && waError == null
        val wdActive = wd.active && wdError == null && !wd.blocked

        var button: Offer? = null
        val directLine = when {
            missingPerm -> {
                button = Offer(texts.text(Msg.ALLOW), Action.ALLOW_NEARBY_WIFI)
                texts.text(Msg.WIFI_DIRECT_NEEDS_PERMISSION)
            }
            directLinks > 0 -> {
                val plural = when {
                    wa.links > 0 && wd.links > 0 -> Plural.WIFI_DIRECT_DEVICES_BOTH
                    wa.links > 0 -> Plural.WIFI_DIRECT_DEVICES_AWARE
                    else -> Plural.WIFI_DIRECT_DEVICES_P2P
                }
                texts.plural(plural, directLinks, directLinks)
            }
            waActive || wdActive -> {
                val msg = when {
                    waActive && wdActive -> Msg.WIFI_DIRECT_LOOKING_BOTH
                    waActive -> Msg.WIFI_DIRECT_LOOKING_AWARE
                    else -> Msg.WIFI_DIRECT_LOOKING_P2P
                }
                texts.text(msg)
            }
            directError != null -> directError
            anyTooOld -> texts.text(Msg.WIFI_DIRECT_TOO_OLD)
            !anySupported -> texts.text(Msg.WIFI_DIRECT_UNAVAILABLE)
            else -> null
        }

        val directSayingActive = missingPerm || directLinks > 0 || waActive || wdActive || directError != null
        val topLine = lanLine ?: if (!directSayingActive) {
            texts.text(if (hasPeople) Msg.WIFI_CONNECTED else Msg.WIFI_NOT_CONNECTED)
        } else {
            null
        }
        val text = listOfNotNull(topLine, directLine).joinToString("\n")
        val routerBlockedOnly =
            input.lan.on && input.lan.links == 0 && input.lan.unreachable > 0 && directLinks == 0 && !waActive && !wdActive
        val live = input.wifiConnected || input.lan.on || waActive || wdActive || directLinks > 0 || hasPeople
        val state = when {
            routerBlockedOnly -> Item.Connection.State.BAD
            live -> Item.Connection.State.LIVE
            missingPerm || directError != null -> Item.Connection.State.BAD
            else -> Item.Connection.State.IDLE
        }
        return row(text, state, button)
    }

    internal fun linkText(over: String, transport: String?, texts: NetworkTexts): String = when (connectionLink(over, transport)) {
        ConnectionLink.BLUETOOTH -> texts.text(Msg.LINK_BLUETOOTH)
        ConnectionLink.SAME_WIFI -> texts.text(Msg.LINK_SAME_WIFI)
        ConnectionLink.WIFI_AWARE -> texts.text(Msg.LINK_WIFI_AWARE)
        ConnectionLink.WIFI_DIRECT -> texts.text(Msg.LINK_WIFI_DIRECT)
        ConnectionLink.DIRECT_WIFI -> texts.text(Msg.LINK_DIRECT_WIFI)
        ConnectionLink.FIXED -> texts.text(Msg.FIXED_ROUTE)
        ConnectionLink.OTHER -> texts.text(Msg.LINK_OTHER)
    }

    /** What the hops, fewest and most, allow to say. Nobody proves them, and a relay could lie, so the text stays careful. */
    fun pathText(path: NetworkReply.Path, texts: NetworkTexts): String {
        if (path.over == "fixed") return texts.text(Msg.FIXED_ROUTE)
        val link = linkText(path.over, path.transport, texts)
        val (fewest, most) = hops(path) ?: return texts.text(Msg.PATH_WITH_LINK, texts.text(Msg.PATH_IN_REACH), link)
        val base = when {
            fewest == 1 && most == 1 -> texts.text(Msg.PATH_DIRECT)
            fewest == most -> texts.text(if (fewest == 2) Msg.PATH_HOPS_ONE_DEVICE else Msg.PATH_HOPS_OTHER_DEVICES, fewest)
            fewest >= 2 -> texts.text(Msg.PATH_THROUGH_OTHERS)
            else -> texts.text(Msg.PATH_IN_REACH) // The length is not known yet: one device or several are possible.
        }
        return texts.text(Msg.PATH_WITH_LINK, base, link)
    }

    internal fun hops(path: NetworkReply.Path): Pair<Int, Int>? {
        val fewest = path.fewest?.takeIf { it >= 1 } ?: return null
        return fewest to maxOf(path.most ?: fewest, fewest)
    }

    internal fun rings(path: NetworkReply.Path): Int {
        val (fewest, most) = hops(path) ?: return 0
        // Only what is certain is drawn: the devices that every path of this length has to cross.
        return if (fewest == 1 && most != 1) 0 else (fewest - 1).coerceIn(0, MOST_RINGS)
    }

    private fun reachedRow(person: NetworkReply.Person, name: String, last: Boolean, texts: NetworkTexts): Item.Person {
        val path = person.path!!
        val text = pathText(path, texts)
        return Item.Person("person:${person.id}", person.id, name, text, null, null, Line.Branch(rings(path), last),
            texts.text(Msg.PERSON_IN_REACH, name, text), texts.text(Msg.WRITE_TO, name))
    }

    internal fun awayRows(away: List<NetworkReply.Person>, name: (String) -> String, known: Boolean,
        clock: Clock, texts: NetworkTexts, internet: InternetModel = InternetModel()): List<Item.Person> =
        away.sortedWith(compareBy({ it.reachedMs == null }, { -(it.reachedMs ?: 0) }, { name(it.id).lowercase() }, { it.id }))
            .map { awayRow(it, name(it.id), known, clock, texts, internet.reaches(it.id)) }

    private fun awayRow(person: NetworkReply.Person, name: String, known: Boolean, clock: Clock, texts: NetworkTexts, relay: Boolean): Item.Person {
        // With the network off nothing is known, so no time is shown.
        val previous = if (!known) null else person.reachedMs?.let { texts.text(Msg.LAST_REACHED, clock.whenReached(it)) } ?: texts.text(Msg.NOT_REACHED_YET)
        val last = if (relay) listOfNotNull(previous, texts.text(Msg.LINK_INTERNET)).joinToString(" · ") else previous
        val looking = texts.text(Msg.LOOKING).takeIf { person.looking }
        val waiting = person.waiting.takeIf { it > 0 }?.let { texts.plural(Plural.MESSAGES_WAITING, it, it) }
        val description = listOfNotNull(texts.text(Msg.PERSON_AWAY, name), last, looking, waiting).joinToString(". ")
        return Item.Person("person:${person.id}", person.id, name, last, looking, waiting, Line.Away, description, texts.text(Msg.WRITE_TO, name))
    }

    private fun relay(input: NetworkInput, reply: NetworkReply?, clock: Clock, texts: NetworkTexts): Item.Relay {
        val on = reply?.relay ?: input.relayOn
        val text = when {
            !input.running -> texts.text(Msg.RELAY_WAITING)
            !on -> texts.text(Msg.RELAY_OFF)
            reply?.passedOn == null -> texts.plural(Plural.RELAY_COUNT_UNKNOWN, 0, 0)
            reply.sinceMs == null -> texts.plural(Plural.RELAY_COUNT_UNKNOWN, reply.passedOn.toInt(), reply.passedOn.toInt())
            else -> texts.plural(Plural.RELAY_COUNT, reply.passedOn.toInt(), reply.passedOn.toInt(), clock.time(reply.sinceMs))
        }
        return Item.Relay("relay", texts.text(Msg.RELAY_TITLE), text, on)
    }

    /** The last three lines that say something a person understands. Links are not among them. */
    private fun lately(
        reply: NetworkReply, known: Set<String>, name: (String) -> String, clock: Clock, texts: NetworkTexts,
    ): List<Item.Log> = reply.lately.mapNotNull { event ->
        val who = event.contact
        val text = when (event.what) {
            "confirmed" -> who?.takeIf { it in known }?.let { texts.text(Msg.LATELY_CONFIRMED, name(it)) }
            "path_found" -> who?.takeIf { it in known }?.let {
                when (event.hops) {
                    null -> texts.text(Msg.LATELY_FOUND, name(it))
                    1 -> texts.text(Msg.LATELY_FOUND_DIRECT, name(it))
                    else -> texts.text(Msg.LATELY_FOUND_HOPS, name(it), event.hops)
                }
            }
            "path_lost" -> who?.takeIf { it in known }?.let { texts.text(Msg.LATELY_LOST, name(it)) }
            "passed_on" -> event.count?.toInt()?.let { texts.plural(Plural.LATELY_PASSED_ON, it, it) }
            else -> null
        }
        text?.let { event to it }
    }.take(LATELY_LINES).mapIndexed { index, (event, text) -> Item.Log("log:$index", clock.short(event.atMs), text, clock.widest) }

    internal class Clock(private val times: NetworkTimes, private val now: Long, private val texts: NetworkTexts) {
        private val clock = DateTimeFormatter.ofPattern(if (times.is24Hour) "H:mm" else "h:mm a", times.locale)
        private val date = DateTimeFormatter.ofLocalizedDate(FormatStyle.MEDIUM).withLocale(times.locale)
        private val short = DateTimeFormatter.ofPattern("d MMM", times.locale)
        private fun at(ms: Long) = Instant.ofEpochMilli(ms).atZone(times.zone)
        private fun daysAgo(ms: Long) = at(now).toLocalDate().toEpochDay() - at(ms).toLocalDate().toEpochDay()

        fun time(ms: Long): String = clock.format(at(ms))

        /** "9:40" today, "yesterday", the weekday within a week, then the date. */
        fun whenReached(ms: Long): String = when (daysAgo(ms)) {
            in Long.MIN_VALUE..0 -> time(ms)
            1L -> texts.text(Msg.YESTERDAY)
            in 2..WEEK_DAYS -> at(ms).dayOfWeek.getDisplayName(TextStyle.FULL, times.locale)
            else -> date.format(at(ms))
        }

        /** The longest text that the column of the log can hold in this format: a late and an early time, and a day. */
        val widest: String by lazy {
            val day = LocalDate.of(2000, 12, 28)
            listOf(time(day.atTime(0, 0).atZone(times.zone).toInstant().toEpochMilli()),
                time(day.atTime(10, 22).atZone(times.zone).toInstant().toEpochMilli()),
                time(day.atTime(22, 22).atZone(times.zone).toInstant().toEpochMilli()),
                short.format(day)).maxByOrNull { it.length }!!
        }

        /** For the narrow column of the log: the time today, otherwise the day. */
        fun short(ms: Long): String = if (daysAgo(ms) <= 0) time(ms) else short.format(at(ms))
    }
}
