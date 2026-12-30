package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject

internal fun JSONObject.hosts(): String {
    val urls = optJSONArray("relays") ?: return ""
    return (0 until urls.length()).joinToString(", ") { java.net.URI(urls.optString(it)).host.orEmpty() }
}

internal fun JSONObject.rows(key: String): List<JSONObject> {
    val array = optJSONArray(key) ?: return emptyList()
    return List(array.length()) { array.getJSONObject(it) }
}

/** A single, immutable-by-convention bridge snapshot. An absent bridge fails closed. */
internal class InternetModel(val data: JSONObject = JSONObject()) {
    val enabled = data.optBoolean("enabled")
    val state = if (enabled || data.optString("state") == "needs_enrollment") data.optString("state", "off") else "off"
    val reason = data.optJSONObject("network")?.optString("reason")
    val relays = data.rows("relays")
    val contacts = data.rows("contacts").associateBy { it.optString("contact") }
    /** Include live internet pins for display and chat, never in the saved configuration. */
    fun contactSettings(saved: String): String {
        val live = contacts.values
        if (live.isEmpty()) return saved
        val view = JSONObject(saved)
        val keys = view.optJSONArray("contacts") ?: JSONArray()
        val known = (0 until keys.length()).map { keys.getString(it) }.toMutableSet()
        for (row in live) {
            val key = row.optString("public_key")
            // A row still setting up has no pin yet, so it cannot be messaged.
            if (row.optString("state") == "active" && key.isNotEmpty() && known.add(key))
                keys.put(key)
        }
        return view.put("contacts", keys).toString()
    }

    fun active(key: String) = contacts.values.firstOrNull { it.optString("state") == "active" && it.optString("public_key") == key }
    /** A pairing with this key is in flight (our request is waiting to be approved): not yet connected. */
    fun pending(key: String) = contacts.values.any { it.optString("state") == "setting_up" && it.optString("public_key") == key }
    /** Keys with a live binding: only a row in state "active" counts, never any other state. */
    fun activeKeys(): Set<String> = contacts.values
        .filter { it.optString("state") == "active" }
        .map { it.optString("public_key") }.filter { it.isNotEmpty() }.toSet()
    fun connected(key: String) = active(key) != null
    /** Active contacts whose key is not in [saved]: these are saved as contacts. */
    fun unsaved(saved: Set<String>) = contacts.values.filter { it.optString("state") == "active" }
        .map { it.optString("public_key") }.filter { it.isNotEmpty() && it !in saved }

    val requests = data.optInt("requests")
    val changes = data.optInt("relay_changes")
    val attention = state in setOf("needs_enrollment", "no_relay") || state == "waiting_network" && reason == "blocked"
    /** A member is an internet contact of this phone: an active binding, also while internet chat is off. */
    fun bound(id: String): Boolean = contacts[id]?.optString("state") == "active"
    /** The bridge's bounded map of group message ID to each member's internet copy status (5E, `group_deliveries`). */
    private val groupDeliveries: Map<String, Map<String, String>> = data.optJSONObject("group_deliveries")?.let { rows ->
        rows.keys().asSequence().associateWith { id ->
            val members = rows.optJSONObject(id) ?: JSONObject()
            members.keys().asSequence().associateWith { member -> members.optString(member) }
        }
    }.orEmpty()

    /**
     * What the internet says about one member's copy of a group message (5E): `pending`, `waiting_for_recipient`,
     * `no_relay`, `size_failure`, or null when there is nothing (also while internet chat is off, so nothing changes).
     */
    fun groupDelivery(message: String, member: String): String? =
        if (!enabled) null else groupDeliveries[message]?.get(member)?.takeIf { it.isNotEmpty() }
    val label = when (state) {
        "on" -> InternetMsg.DEGRADED.takeIf { data.optBoolean("degraded") }
        "waiting_network" -> when (reason) {
            "not_validated", "suspended" -> InternetMsg.NOT_VALIDATED
            "captive" -> InternetMsg.CAPTIVE
            "blocked" -> InternetMsg.BLOCKED
            "roaming" -> InternetMsg.ROAMING
            else -> InternetMsg.NO_NETWORK
        }
        "checking" -> InternetMsg.CHECKING
        "no_relay" -> InternetMsg.NO_RELAY
        "starting" -> InternetMsg.STARTING
        "needs_enrollment" -> InternetMsg.NEEDS_ENROLLMENT
        "stopped" -> InternetMsg.STOPPED
        else -> InternetMsg.OFF
    }

    fun contact(id: String) = if (!enabled) null else when (contacts[id]?.optString("state")) {
        "active" -> InternetMsg.ACTIVE
        "setting_up" -> InternetMsg.SETTING_UP
        "waiting_for_them" -> InternetMsg.WAITING_FOR_THEM
        "incomplete" -> InternetMsg.INCOMPLETE
        else -> null
    }

    fun reaches(id: String) = state == "on" && contact(id) == InternetMsg.ACTIVE

    fun showRetry(row: JSONObject) = !row.optBoolean("checking") && !row.isNull("retry_after") &&
        row.optString("verdict") != "unchecked"

    fun retryText(row: JSONObject) = when {
        !showRetry(row) -> null
        row.optBoolean("suspect") -> R.string.internet_recheck
        else -> R.string.internet_retry
    }

    fun verdict(row: JSONObject) = when {
        row.optBoolean("checking") -> InternetMsg.TESTING
        else -> when (row.optString("verdict")) {
            "open" -> if (data.optBoolean("custom_only") && row.optString("source") == "default")
                InternetMsg.UNUSED else InternetMsg.OPEN
            "auth_one_key" -> InternetMsg.AUTH_ONE_KEY
            "refused" -> InternetMsg.REFUSED
            "not_stored" -> InternetMsg.NOT_STORED
            "unreadable" -> InternetMsg.UNREADABLE
            "unchecked" -> if (row.isNull("retry_after")) InternetMsg.UNCHECKED else InternetMsg.CHECK_FAILED
            else -> InternetMsg.UNCHECKED
        }
    }

    fun detail(id: String, node: String?, person: String, noPath: Boolean): ChatMsg? {
        if (!enabled || node !in listOf("queued", "in_flight", "unconfirmed")) return null
        val status = data.optJSONObject("messages")?.optString(id).orEmpty()
        return when {
            status == "waiting_for_recipient" -> ChatMsg.INTERNET_LEFT
            node != "queued" -> null
            status == "no_relay" -> ChatMsg.INTERNET_NONE
            status == "size_failure" -> ChatMsg.INTERNET_SIZE
            status.isNotEmpty() -> null
            state == "on" && noPath && contact(person) == null -> ChatMsg.INTERNET_INVITE
            else -> null
        }
    }
}

internal enum class RelayAge { UNKNOWN, JUST_NOW, OLDER }

internal fun relayAge(checked: Long, now: Long) = when {
    checked <= 0 || checked > now -> RelayAge.UNKNOWN
    now - checked < 60 -> RelayAge.JUST_NOW
    else -> RelayAge.OLDER
}
