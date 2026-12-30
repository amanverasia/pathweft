package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject

/** A scanned URL or old invite text as the pathweft:internet-invite/1/ text the native commands take. */
internal fun canonicalInviteText(text: String): String? {
    val trimmed = text.trim()
    if (trimmed.isEmpty() || trimmed.length > MAX_PASTED_CHARS) return null
    if (trimmed.startsWith(InviteLink.PREFIX)) return InviteLink.parse(trimmed)?.inviteText
    return InviteLink.fromInvite(null, trimmed)?.inviteText
}

/** The invite link in a pasted/scanned text, keeping the claimed name of a link or message. */
internal fun inviteLinkFromText(text: String): InviteLink? {
    val trimmed = text.trim()
    if (trimmed.isEmpty() || trimmed.length > MAX_PASTED_CHARS) return null
    InviteLink.parse(trimmed)?.let { return it }
    InviteLink.inMessage(trimmed)?.let { return it }
    return canonicalInviteText(trimmed)?.let { InviteLink.fromInvite(null, it) }
}

/** The name that may be saved for a contact: only a name the person typed or saw and confirmed in the field. */
internal object PairNames {
    fun safeNameToSave(
        typedName: String?,
        publicKey: String,
        savedContacts: List<String>,
        names: Map<String, String>,
        ownName: String?,
    ): String? {
        val label = Contacts.label(typedName.orEmpty()) ?: return null
        if (inviteNameConflict(savedContacts, names, publicKey, label) != null) return null
        if (inviteOwnNameClash(label, ownName)) return null
        return label
    }

    /** The request screen's field is the only source; a claimed invite name is never a fallback. */
    fun requestApprovedName(fieldText: String?, savedName: String?): String? =
        Contacts.label(fieldText.orEmpty()) ?: savedName
}

/** One completed local pairing kept in memory only, so the node's pair_saved removal does not hide it. */
internal data class RecentCompleted(
    val contact: String,
    val publicKey: String,
    val name: String?,
    val alsoInternet: Boolean,
    val role: String? = null,
    val kind: String? = null,
) {
    fun toOutgoing(): PairOutgoing = PairOutgoing(
        state = "completed", inviteId = "", publicKey = publicKey, contact = contact, name = name, code = "",
        sessionId = null, matchCode = null, digitsVisible = false, digitsRemainingMs = 0,
        alsoInternet = alsoInternet, checkingCanFallback = false, checkingExpired = false,
        contactSaved = false, reqHashCount = 0, expiresInMs = 0,
        farApart = kind == "internet_finished",
    )

    override fun toString(): String = "RecentCompleted(alsoInternet=$alsoInternet, redacted)"
}

internal object CompletedPairs {
    fun add(current: List<RecentCompleted>, details: JSONObject): List<RecentCompleted> {
        val publicKey = details.optString("public_key")
        val contact = details.optString("contact")
        val name = details.optString("name").takeIf { it.isNotEmpty() }
        if (publicKey.isEmpty() && contact.isEmpty()) return current
        val row = RecentCompleted(contact, publicKey, name, details.optBoolean("also_internet", false),
            details.optString("role").takeIf { it.isNotEmpty() }, details.optString("kind").takeIf { it.isNotEmpty() })
        val next = current.filterNot { it.publicKey == publicKey && publicKey.isNotEmpty() || it.contact == contact && contact.isNotEmpty() }
        return (next + row).takeLast(8)
    }

    /** Native completed rows plus those kept in memory, never the dismissed ones. */
    fun merge(
        status: PairStatus?,
        recent: List<RecentCompleted>,
        hidden: Set<String>,
    ): List<PairOutgoing> {
        val rows = buildList {
            addAll(status?.completed.orEmpty())
            addAll(recent.map { it.toOutgoing() })
        }
        val seen = HashSet<String>()
        return rows.filter { row ->
            val id = row.publicKey.ifEmpty { row.contact }
            id !in hidden && id.isNotEmpty() && seen.add(id)
        }
    }

    fun dismiss(current: List<RecentCompleted>, publicKey: String): List<RecentCompleted> =
        current.filterNot { it.publicKey == publicKey }
}

/** Connected for a far-apart request may only be shown while the person is still a saved, unblocked contact. */
internal object FinishingGate {
    fun canShowConnected(sections: ContactBlocks.Sections?, publicKey: String, contact: String?): Boolean {
        if (sections == null || publicKey.isEmpty()) return false
        if (sections.blocked.any { it.key == publicKey || (contact != null && contact.isNotEmpty() && it.id == contact) }) return false
        return sections.active.any { it.key == publicKey && (contact == null || contact.isEmpty() || it.id == contact) }
    }
}

/** Badges shown on the contact list and the person page while a contact is finishing. */
internal data class ContactFlowStatus(
    val oneSided: Boolean = false,
    val finishing: Boolean = false,
    val waitingForPhone: Boolean = false,
) {
    val any: Boolean get() = oneSided || finishing || waitingForPhone
}

internal object ContactFlow {
    fun status(
        publicKey: String?,
        contactId: String?,
        legacyMarks: Map<String, String>,
        pairStatus: PairStatus?,
    ): ContactFlowStatus {
        val key = publicKey?.takeIf { it.isNotEmpty() }
        val id = contactId?.takeIf { it.isNotEmpty() }
        fun matches(rowKey: String, rowContact: String) =
            (key != null && rowKey == key) || (id != null && rowContact == id)
        val finishing = pairStatus?.finishing?.any { matches(it.publicKey, it.contact) } == true
        val waiting = pairStatus?.finishingInternet?.any { matches(it.publicKey, it.contact) } == true
        val oneSided = OneSidedMarks.isOneSided(key, id, legacyMarks, pairStatus?.oneSided.orEmpty())
        return ContactFlowStatus(oneSided, finishing, waiting)
    }
}

/**
 * The legacy 0.3.26 card's "Also reach over the internet" switch: on when Internet is on here,
 * off otherwise until the person turns Internet on; turning it off stops internet for that person.
 */
internal class AddInternetSwitch(internetOn: Boolean) {
    var internetOnNow = internetOn
        private set
    var on = internetOn
        private set

    enum class Toggle { APPLIED, NEEDS_TURN_ON }
    enum class AfterAdd { NOTHING, REVOKE_AFTER_ADD }
    enum class TextKind { ON, OFF }
    val textKind: TextKind get() = if (internetOnNow) TextKind.ON else TextKind.OFF

    fun toggle(requested: Boolean): Toggle {
        if (requested && !internetOnNow) return Toggle.NEEDS_TURN_ON
        on = requested
        return Toggle.APPLIED
    }

    fun turnedOn() {
        internetOnNow = true
        on = true
    }

    fun afterAdd(): AfterAdd = if (!on && internetOnNow) AfterAdd.REVOKE_AFTER_ADD else AfterAdd.NOTHING
}
