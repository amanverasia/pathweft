package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject
import java.util.UUID

/**
 * Pure JVM model for an Android node's redeemed offline mailbox status and per-contact deposit label mapping.
 * Keeps secrets and filesystem paths out of Android preferences and UI models.
 */
data class MailboxAccountView(
    val configured: Boolean,
    val redeemed: Boolean = false,
    val relayKey: String? = null,
    val relayId: String? = null,
    val relayAddress: String? = null,
    val mailboxKey: String? = null,
    val maxLabels: Int = MailboxLabels.DEFAULT_MAX_LABELS,
    val maxWaitMs: Long? = null,
    val labels: List<String> = emptyList(),
)

object MailboxAccount {
    private fun optText(json: JSONObject, key: String): String? =
        if (json.isNull(key)) null else json.optString(key, "").takeIf { it.isNotEmpty() }

    fun parse(json: JSONObject?): MailboxAccountView {
        if (json == null || !json.optBoolean("configured", false)) {
            return MailboxAccountView(configured = false)
        }
        val relay = json.optJSONObject("relay")
        val rawLabels = json.optJSONArray("labels") ?: JSONArray()
        val labels = (0 until rawLabels.length()).mapNotNull { index ->
            if (rawLabels.isNull(index)) null
            else rawLabels.optString(index, "").takeIf { it.isNotEmpty() }
        }
        val maxWaitMs = if (json.isNull("max_wait_ms")) null
        else json.optLong("max_wait_ms", -1L).takeIf { it > 0L }
        return MailboxAccountView(
            configured = true,
            redeemed = json.optBoolean("redeemed", false),
            relayKey = relay?.let { optText(it, "public_key") },
            relayId = optText(json, "relay_id"),
            relayAddress = relay?.let { optText(it, "address") },
            mailboxKey = optText(json, "mailbox_key"),
            maxLabels = json.optInt("max_labels", MailboxLabels.DEFAULT_MAX_LABELS).coerceIn(1, 128),
            maxWaitMs = maxWaitMs,
            labels = labels,
        )
    }

    fun formatWait(ms: Long): String {
        val seconds = (ms / 1000L).coerceAtLeast(1L)
        return when {
            seconds % 86_400L == 0L -> {
                val days = seconds / 86_400L
                if (days == 1L) "1 day" else "$days days"
            }
            seconds % 3_600L == 0L -> {
                val hours = seconds / 3_600L
                if (hours == 1L) "1 hour" else "$hours hours"
            }
            seconds % 60L == 0L -> {
                val mins = seconds / 60L
                if (mins == 1L) "1 minute" else "$mins minutes"
            }
            else -> "$seconds s"
        }
    }

    fun summaryLines(view: MailboxAccountView): List<String> {
        if (!view.configured) return listOf("No offline mailbox configured yet.")
        val lines = ArrayList<String>()
        lines.add(if (view.redeemed) "Mailbox account active (invite redeemed)" else "Mailbox configured from settings")
        view.relayId?.let { lines.add("Relay ${SavedMessages.shortId(FeedText.clean(it, 64))}") }
        view.relayAddress?.let { lines.add("Address ${FeedText.clean(it, 64)}") }
        view.mailboxKey?.let { lines.add("Pickup key ${SavedMessages.shortId(FeedText.clean(it, 128))}") }
        lines.add("Labels used: ${view.labels.size} / ${view.maxLabels}")
        view.maxWaitMs?.let { lines.add("Relay hold cap: ${formatWait(it)}") }
        return lines
    }
}

/** What the owner is shown before joining or leaving a mailbox (PENDING S-25). */
object MailboxChoice {
    /**
     * The relay a parsed invite names (`mailbox_invite_parse`), in the same form as the mailbox status
     * shows it afterwards, so the owner can compare it with what the relay's owner said.
     */
    fun redeemText(parsed: JSONObject): String {
        val relay = SavedMessages.shortId(FeedText.clean(parsed.optString("relay_id"), 64))
        val address = parsed.optString("address").takeIf { !parsed.isNull("address") && it.isNotEmpty() }
            ?.let { "Address ${FeedText.clean(it, 64)}" }
            ?: "No address: the relay is found through route discovery"
        return "This invite signs this phone up with the mailbox relay below. Continue only if it matches " +
            "what the relay's owner told you.\n\nRelay $relay\n$address\n\n" +
            "Messages held for you while you are offline will go to this relay."
    }

    const val LEAVE_WARNING = "Pathweft stops picking up from this mailbox and forgets it and its key. It removes " +
        "your labels at the relay if the relay answers within a few seconds; the relay keeps an empty account " +
        "until its owner removes it. Messages still waiting there are not picked up, and contacts using your " +
        "old labels will not reach you through it. Joining a mailbox again needs a new invite."

    fun leftSummary(result: JSONObject): String {
        val removed = result.optInt("labels_removed")
        val missed = result.optInt("labels_not_removed")
        return "Left the mailbox. Labels removed at the relay: $removed" +
            if (missed > 0) ". $missed could not be removed (the relay did not answer)." else "."
    }
}

data class MailboxLabelMapping(
    val relayKey: String,
    val contactLabels: Map<String, String>,
) {
    fun forRelay(activeRelayKey: String?): MailboxLabelMapping =
        if (!activeRelayKey.isNullOrEmpty() && activeRelayKey == relayKey) this
        else MailboxLabelMapping(activeRelayKey.orEmpty(), emptyMap())

    fun toJson(): String {
        val labelsJson = JSONObject()
        for ((contact, label) in contactLabels) {
            if (contact.isNotEmpty() && label.isNotEmpty()) labelsJson.put(contact, label)
        }
        return JSONObject()
            .put("relay_key", relayKey)
            .put("labels", labelsJson)
            .toString()
    }

    companion object {
        fun fromJson(raw: String?): MailboxLabelMapping {
            if (raw.isNullOrBlank()) return MailboxLabelMapping("", emptyMap())
            return try {
                val json = JSONObject(raw)
                val relayKey = if (json.isNull("relay_key")) "" else json.optString("relay_key", "")
                val labelsObj = json.optJSONObject("labels")
                val map = LinkedHashMap<String, String>()
                if (labelsObj != null) {
                    val keys = labelsObj.keys()
                    while (keys.hasNext()) {
                        val contact = keys.next()
                        val label = if (labelsObj.isNull(contact)) "" else labelsObj.optString(contact, "")
                        if (contact.isNotEmpty() && label.isNotEmpty()) map[contact] = label
                    }
                }
                MailboxLabelMapping(relayKey, map)
            } catch (_: Exception) {
                MailboxLabelMapping("", emptyMap())
            }
        }
    }
}

data class SyncPlan(
    val toRemove: List<String>,
    val toAdd: Map<String, String>,
    val droppedContacts: List<String>,
    val overCap: List<String>,
)

object MailboxLabels {
    const val DEFAULT_MAX_LABELS = 16

    fun initialLabelsForContacts(
        contacts: List<String>,
        existing: Map<String, String> = emptyMap(),
        maxLabels: Int = DEFAULT_MAX_LABELS,
        newUuid: () -> String = { UUID.randomUUID().toString() },
    ): Map<String, String> {
        val limit = maxLabels.coerceAtLeast(0)
        val out = LinkedHashMap<String, String>()
        val usedLabels = HashSet<String>()
        for (contact in contacts) {
            if (contact.isEmpty() || contact in out) continue
            if (out.size >= limit) break
            var label = existing[contact]?.takeIf { it.isNotEmpty() && it !in usedLabels }
            while (label == null || label in usedLabels) {
                label = newUuid()
            }
            usedLabels.add(label)
            out[contact] = label
        }
        return out
    }

    fun planSync(
        contacts: List<String>,
        mapped: Map<String, String>,
        relayLabels: Set<String>,
        maxLabels: Int = DEFAULT_MAX_LABELS,
        newUuid: () -> String = { UUID.randomUUID().toString() },
    ): SyncPlan {
        val distinctContacts = contacts.filter { it.isNotEmpty() }.distinct()
        val contactSet = distinctContacts.toSet()
        val dropped = ArrayList<String>()
        val toRemove = ArrayList<String>()
        for ((contactKey, label) in mapped) {
            if (contactKey !in contactSet) {
                dropped.add(contactKey)
                if (label in relayLabels) toRemove.add(label)
            }
        }
        val remainingLabels = (relayLabels - toRemove.toSet()).toMutableSet()
        var projectedCount = remainingLabels.size
        val toAdd = LinkedHashMap<String, String>()
        val overCap = ArrayList<String>()
        for (contactKey in distinctContacts) {
            val existing = mapped[contactKey]?.takeIf { it.isNotEmpty() }
            if (existing != null && existing in remainingLabels) continue
            if (projectedCount < maxLabels) {
                var candidate = existing?.takeIf { it !in remainingLabels }
                while (candidate == null || candidate in remainingLabels) {
                    candidate = newUuid()
                }
                remainingLabels.add(candidate)
                toAdd[contactKey] = candidate
                projectedCount++
            } else {
                overCap.add(contactKey)
            }
        }
        return SyncPlan(
            toRemove = toRemove,
            toAdd = toAdd,
            droppedContacts = dropped,
            overCap = overCap,
        )
    }

    fun applyRedeemResult(assigned: Map<String, String>, relayLabels: Set<String>): Map<String, String> =
        assigned.filterValues { it in relayLabels }

    fun withoutLabel(contactLabels: Map<String, String>, label: String): Map<String, String> =
        contactLabels.filterValues { it != label }

    fun contactForLabel(label: String, contactLabels: Map<String, String>): String? =
        contactLabels.entries.firstOrNull { it.value == label }?.key
}

/**
 * The deposit label this phone issued to each contact lives in the node since the 4 December 2026
 * follow-ups to E-14: the node removes a blocked contact's label itself and retries until the relay
 * answers. This object holds the pure rules for talking to it: reading the node's map (keyed by
 * contact node ID) and the one-off hand-over of the map older builds kept in app preferences.
 */
object MailboxLabelStore {
    /** The node's `contact_labels` as node ID to label. */
    fun parseNodeMap(result: JSONObject?): Map<String, String> {
        val array = result?.optJSONArray("contact_labels") ?: return emptyMap()
        val out = LinkedHashMap<String, String>()
        for (index in 0 until array.length()) {
            val item = array.optJSONObject(index) ?: continue
            val contact = item.optString("contact", "")
            val label = item.optString("label", "")
            if (contact.isNotEmpty() && label.isNotEmpty()) out[contact] = label
        }
        return out
    }

    /** Labels the relay still has to remove (a blocked contact's), as the node reports them. */
    fun parsePending(result: JSONObject?): List<String> {
        val array = result?.optJSONArray("pending_removals") ?: return emptyList()
        return (0 until array.length()).mapNotNull { array.optString(it, "").takeIf { label -> label.isNotEmpty() } }
    }

    /** The map by contact public key, for the screens: only contacts whose node ID is known. */
    fun byKey(byId: Map<String, String>, keyToId: Map<String, String>): Map<String, String> {
        val out = LinkedHashMap<String, String>()
        for ((key, id) in keyToId) byId[id]?.let { out[key] = it }
        return out
    }

    /** `contact_labels` for `mailbox_redeem` and `mailbox_import_contact_labels`. */
    fun entriesJson(byId: Map<String, String>): JSONArray {
        val array = JSONArray()
        for ((contact, label) in byId) array.put(JSONObject().put("contact", contact).put("label", label))
        return array
    }

    sealed class HandOver {
        /** Nothing saved by an older build. */
        object None : HandOver()
        /** The saved map belongs to another relay, or holds nothing usable: delete it. */
        object Discard : HandOver()
        /** No mailbox account is active yet: keep the saved map for later. */
        object Wait : HandOver()
        /** Give these entries (node ID to label) to the node, then delete the saved map. */
        data class Send(val byId: Map<String, String>) : HandOver()
    }

    /**
     * What to do with the map an older build kept in preferences ([raw]) once the node runs.
     * [activeRelayKey] is the redeemed account's relay key (null when there is none), [keyToId]
     * turns the saved contact keys into node IDs; keys that are no longer contacts are dropped.
     */
    fun handOver(raw: String?, activeRelayKey: String?, keyToId: Map<String, String>): HandOver {
        if (raw.isNullOrBlank()) return HandOver.None
        if (activeRelayKey.isNullOrEmpty()) return HandOver.Wait
        val mapping = MailboxLabelMapping.fromJson(raw)
        if (mapping.relayKey != activeRelayKey) return HandOver.Discard
        val byId = LinkedHashMap<String, String>()
        for ((key, label) in mapping.contactLabels) keyToId[key]?.let { byId[it] = label }
        return if (byId.isEmpty()) HandOver.Discard else HandOver.Send(byId)
    }
}
