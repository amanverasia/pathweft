package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject

/**
 * Platform-independent presentation and grouping rules for personal contact blocking (E-14).
 * Kept in plain Kotlin so row formatting, sorting, and summaries are verified on the JVM.
 */
internal object ContactBlocks {
    data class Entry(
        val id: String,
        val key: String?,
        val name: String?,
        val blocked: Boolean,
        val hasMailboxLabel: Boolean,
    )

    data class Sections(
        val active: List<Entry>,
        val blocked: List<Entry>,
    )

    fun parseBlockedIds(response: JSONObject): Set<String> {
        val target = response.optJSONObject("result") ?: response
        val array = target.optJSONArray("blocked") ?: JSONArray()
        val out = LinkedHashSet<String>()
        for (index in 0 until array.length()) {
            if (!array.isNull(index)) {
                val id = array.optString(index, "").trim()
                if (id.isNotEmpty()) out.add(id)
            }
        }
        return out
    }

    /**
     * [blockedNames] names a blocked node ID that is not a contact: the name they had in the group where the person
     * blocked them (E-66; kept by [GroupActionsNames]). Without one such a person is shown by the start of the ID.
     */
    fun buildSections(
        pinned: List<ContactChoices.Entry>,
        blockedIds: Set<String>,
        names: Map<String, String>,
        mailboxLabels: Map<String, String>,
        blockedNames: Map<String, String> = GroupActionsNames.known,
    ): Sections {
        val active = ArrayList<Entry>()
        val blocked = ArrayList<Entry>()
        val seenIds = HashSet<String>()
        for (item in pinned) {
            val id = item.id ?: continue
            if (!seenIds.add(id)) continue
            val cleanName = names[item.key]?.let { FeedText.clean(it, FeedText.MAX_NAME) }?.takeIf { it.isNotEmpty() }
            val hasLabel = !mailboxLabels[item.key].isNullOrEmpty()
            val entry = Entry(
                id = id,
                key = item.key,
                name = cleanName,
                blocked = id in blockedIds,
                hasMailboxLabel = hasLabel,
            )
            if (entry.blocked) blocked.add(entry) else active.add(entry)
        }
        for (blockedId in blockedIds) {
            if (blockedId !in seenIds) {
                blocked.add(
                    Entry(
                        id = blockedId,
                        key = null,
                        name = blockedNames[blockedId]?.let { FeedText.clean(it, FeedText.MAX_NAME) }?.takeIf { it.isNotEmpty() },
                        blocked = true,
                        hasMailboxLabel = false,
                    ),
                )
            }
        }
        val order = compareBy<Entry>({ it.name == null }, { it.name?.lowercase() ?: "" }, { it.id })
        return Sections(
            active = active.sortedWith(order),
            blocked = blocked.sortedWith(order),
        )
    }

    /** Somebody who is not a contact (a blocked group member, or a contact who was deleted) is never called "Contact". */
    fun displayName(entry: Entry): String = when {
        entry.name != null -> "${entry.name} · ${SavedMessages.shortId(entry.id)}"
        entry.key == null -> SavedMessages.shortId(entry.id)
        else -> "Contact ${SavedMessages.shortId(entry.id)}"
    }

    fun describeActive(entry: Entry): String {
        val hint = if (entry.hasMailboxLabel) "Tap to block · mailbox label active" else "Tap to block"
        return "${displayName(entry)}\n$hint"
    }

    fun describeBlocked(entry: Entry): String {
        val lines = mutableListOf(
            displayName(entry),
            if (entry.key == null) "Not a contact · blocked: their messages in groups you share are hidden here"
            else "Blocked · messages dropped with no receipt",
        )
        if (entry.hasMailboxLabel) {
            lines += "Mailbox label is being removed at your relay; the node keeps trying until it answers"
        }
        lines += "Tap to unblock"
        return lines.joinToString("\n")
    }

    fun blockConfirmMessage(entry: Entry): String = if (entry.key == null) {
        // Not a contact: only their messages in groups reach this phone (E-66, tested in the node).
        "Messages of ${displayName(entry)} in your groups are hidden on this phone while they are blocked, also the ones " +
            "already here. What arrives while they are blocked stays hidden, also after you unblock them. They are not told " +
            "and stay in the group."
    } else buildString {
        append("Future messages from ${displayName(entry)} will be dropped before any app sees them, with no receipt.")
        if (entry.hasMailboxLabel) {
            append("\n\nTheir mailbox deposit label will also be removed at your relay so it stops holding copies from them.")
        }
        append("\n\nMessages you saved to send to them that are still waiting will be cancelled, and sending to them is refused while they are blocked.")
        append("\n\nMessages already in your inbox stay untouched. You can unblock them later. To reach them over the internet again, you will need a new invite.")
    }

    fun unblockConfirmMessage(entry: Entry): String = buildString {
        append("Allow messages from ${displayName(entry)} again?")
        if (entry.key == null) {
            append("\n\nThey are not your contact. If you share a group, their messages there show here again, also the ")
            append("earlier ones; what arrived while they were blocked stays hidden. For personal messages, add their card or exchange a new internet invite.")
        } else if (entry.hasMailboxLabel) {
            append("\n\nTheir old mailbox deposit label is being removed and is never used again. Sync mailbox labels after unblocking to give them a new one.")
        }
    }

    fun blockResultSummary(result: JSONObject): String {
        val label = when {
            result.optBoolean("mailbox_label_removed", false) ->
                "Their mailbox deposit label was removed at the relay."
            result.optBoolean("mailbox_label_pending", false) ->
                "The node keeps trying to remove their mailbox deposit label at the relay until it answers."
            else -> "Their future messages will be dropped with no receipt."
        }
        val cancelled = result.optInt("cancelled_messages", 0)
        val cancelNote = when {
            cancelled > 0 -> " $cancelled waiting message${if (cancelled == 1) "" else "s"} to them ${if (cancelled == 1) "was" else "were"} cancelled."
            else -> ""
        }
        return "Contact blocked. $label$cancelNote"
    }

    fun unblockResultSummary(result: JSONObject): String {
        val sync = result.optJSONObject("mailbox_sync")
        if (sync != null) {
            return "Contact unblocked. Synced mailbox labels (${sync.optInt("added")} added, ${sync.optInt("removed")} removed)."
        }
        if (!result.isNull("mailbox_label_sync_error") && result.optString("mailbox_label_sync_error", "").isNotEmpty()) {
            val detail = FeedText.clean(result.optString("mailbox_label_sync_error", ""), 120)
            return "Contact unblocked. Mailbox labels could not be synced now ($detail)."
        }
        return "Contact unblocked."
    }

    fun blockedContactKeys(pinned: List<ContactChoices.Entry>, blockedIds: Set<String>): Set<String> =
        pinned.mapNotNull { entry ->
            val id = entry.id
            if (id != null && id in blockedIds) entry.key else null
        }.toSet()

    fun activeContactKeys(settingsContacts: List<String>, blockedKeys: Set<String>): List<String> =
        settingsContacts.filter { it !in blockedKeys }

    fun contactKeyForId(pinned: List<ContactChoices.Entry>, contactId: String): String? =
        pinned.firstOrNull { it.id == contactId }?.key
}
