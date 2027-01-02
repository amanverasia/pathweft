package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject
import java.time.Instant
import java.time.ZoneOffset
import java.time.format.DateTimeFormatter

/**
 * What the Groups screens show, from the node's own answers (E-7 part 2c). Plain Kotlin, so the row text, the state
 * names and the confirmation wording are tested on the JVM. Names, labels and group names come from other people:
 * they are cleaned with [FeedText.clean] before they are shown. The node's rows are the only source of facts.
 */
internal object GroupsUse {
    /** Display cap for a group name or member label. It is only a screen limit, not a protocol limit. */
    const val NAME_CAP = 64
    /** The device clock counts as set from this time on (1 January 2025), as for the node's own timers. */
    private const val CLOCK_FLOOR_MS = 1_735_689_600_000L

    data class Place(val used: Int, val limit: Int)
    data class Capacity(val places: Place, val pendingInvitations: Place, val closedInvitations: Place)

    data class GroupRow(
        val id: String,
        val name: String?,
        val ownerIsMember: Boolean,
        val keyChangesPending: Int,
        val missing: Int,
    )

    data class Invitation(
        val group: String,
        val offer: String,
        val peerKey: String,
        val inviterId: String?,
        val inviterCode: String?,
        val addEventId: String?,
        val outbound: Boolean,
        val phase: String,
        val expiresMs: Long,
        val name: String?,
        val channel: String?,
        val members: List<String>,
        val former: String? = null,
        val reason: String? = null,
    )

    data class Overview(
        val capacity: Capacity?,
        val groups: List<GroupRow>,
        val invitations: List<Invitation>,
        val refusedOffers: Int?,
    )

    data class Member(
        val id: String,
        val role: String,
        val label: String?,
        val introducedBy: String?,
        val exchange: String?,
        val keyState: String?,
    )

    data class KeyChange(
        val group: String,
        val old: String,
        val new: String,
        val event: String,
        val state: String,
        val introducedBy: String?,
        val newCode: String?,
        val oldCode: String?,
        val oldBlocked: Boolean,
        val newBlocked: Boolean,
    )

    /** An invitation this device sent for the group that waits for an answer: its offer and phase (`outbound`, `delivered`). */
    data class PendingInvite(val offer: String, val phase: String)

    data class Detail(
        val id: String,
        val name: String?,
        val channel: String?,
        val ownerIsMember: Boolean,
        val members: List<Member>,
        val keyChanges: List<KeyChange>,
        val missing: Int,
        val waiting: Int,
        val conflicts: Int,
        val rejected: Int,
        val membersWithoutRoute: Int,
        val capacity: Capacity?,
        /** Every invitation this device sent for the group that waits; a group can have several (E-74). */
        val pendingInvites: List<PendingInvite> = emptyList(),
        val addedBack: Boolean = false,
    )

    fun aboutLine(detail: Detail): Int? = when {
        !detail.ownerIsMember && detail.channel == AppAccessProtocol.CHAT_CHANNEL -> R.string.group_actions_not_member
        !detail.ownerIsMember -> R.string.group_detail_not_member
        detail.addedBack -> R.string.group_detail_added_back
        else -> null
    }

    private fun clean(value: String?): String? =
        value?.let { FeedText.clean(it, NAME_CAP) }?.takeIf { it.isNotEmpty() }

    private fun text(row: JSONObject, key: String): String? =
        if (row.isNull(key)) null else row.optString(key, "").takeIf { it.isNotEmpty() }

    private fun place(json: JSONObject?, key: String): Place? =
        json?.optJSONObject(key)?.let { Place(it.optInt("used"), it.optInt("limit")) }

    /** The `capacity` object of `group show` and of the node status's `group_network`. Null when it is not there. */
    fun parseCapacity(json: JSONObject?): Capacity? {
        val places = place(json, "group_places") ?: return null
        val pending = place(json, "pending_invitations") ?: return null
        val closed = place(json, "closed_invitations") ?: return null
        return Capacity(places, pending, closed)
    }

    private fun placeText(label: String, place: Place): String =
        if (place.used > place.limit) "$label: ${place.used} of ${place.limit} (over the limit)"
        else "$label: ${place.used} of ${place.limit}"

    fun capacityLine(capacity: Capacity): String = listOf(
        placeText("Group places used", capacity.places),
        placeText("Pending invitations", capacity.pendingInvitations),
        placeText("Closed invitations", capacity.closedInvitations),
    ).joinToString(" · ")

    fun parseOverview(result: JSONObject): Overview {
        val rows = result.optJSONArray("groups") ?: JSONArray()
        val groups = List(rows.length()) { index ->
            val row = rows.getJSONObject(index)
            GroupRow(row.getString("group"), clean(text(row, "name")), row.optBoolean("owner_is_member"),
                row.optInt("key_changes_pending"), row.optInt("missing"))
        }.sortedWith(compareBy({ it.name == null }, { it.name?.lowercase() ?: "" }, { it.id }))
        val refused = if (result.has("refused")) result.optInt("refused") else null
        return Overview(parseCapacity(result.optJSONObject("capacity")), groups,
            parseInvitations(result.optJSONArray("invitations")), refused)
    }

    fun parseInvitations(rows: JSONArray?): List<Invitation> {
        rows ?: return emptyList()
        return List(rows.length()) { index ->
            val row = rows.getJSONObject(index)
            val preview = row.optJSONObject("preview")
            val members = preview?.optJSONArray("members")
            Invitation(
                group = row.getString("group"),
                offer = row.getString("offer"),
                peerKey = row.optString("peer", ""),
                inviterId = text(row, "inviter_id"),
                inviterCode = text(row, "inviter_code"),
                addEventId = text(row, "add_event_id"),
                outbound = row.optBoolean("outbound"),
                phase = row.optString("phase", ""),
                expiresMs = row.optLong("expires_ms"),
                former = preview?.let { text(it, "former") },
                reason = preview?.let { text(it, "reason") },
                name = preview?.let { clean(text(it, "name")) },
                channel = preview?.let { clean(text(it, "channel")) },
                members = List(members?.length() ?: 0) { members!!.getString(it) },
            )
        }.sortedWith(compareBy({ it.expiresMs }, { it.offer }))
    }

    // ----- the list ------------------------------------------------------------------------------------------

    fun describeGroup(row: GroupRow): String {
        val lines = mutableListOf(
            row.name ?: "Group (name not available)",
            "ID ${SavedMessages.shortId(row.id)} · " + if (row.ownerIsMember) "You are a member" else "You are not a member",
        )
        if (row.keyChangesPending > 0) {
            lines += if (row.keyChangesPending == 1) "1 key change needs your decision"
            else "${row.keyChangesPending} key changes need your decision"
        }
        return lines.joinToString("\n")
    }

    /** The one-number refused-offer count the node keeps (D-38); it says nothing about any sender. */
    fun refusedOffersLine(count: Int): String =
        if (count == 1) "1 offer has been refused automatically since the network started"
        else "$count offers have been refused automatically since the network started"

    /** The owner request for Accept or Decline; Accept carries the add event ID the review displayed. */
    fun decisionPayload(operation: String, invitation: Invitation): JSONObject {
        val payload = JSONObject().put("group", invitation.group).put("offer", invitation.offer)
        if (operation == "group_invite_accept" && invitation.addEventId != null) {
            payload.put("add_event_id", invitation.addEventId)
        }
        return payload
    }

    // ----- the detail ----------------------------------------------------------------------------------------

    /** Reads the first `group show` page, with every page's `reports` rows joined, and the rows of `group keys`. */
    fun parseDetail(show: JSONObject, keys: JSONArray?): Detail {
        val members = show.optJSONArray("members") ?: JSONArray()
        val reports = show.optJSONArray("reports") ?: JSONArray()
        var conflicts = 0
        var rejected = 0
        for (index in 0 until reports.length()) {
            val row = reports.getJSONObject(index)
            when (row.optString("report")) {
                "conflict" -> if (showsAsConflict(row)) conflicts++
                "rejected_event" -> rejected++
            }
        }
        val counts = show.optJSONObject("counts")
        val changes = keys ?: JSONArray()
        val invitations = show.optJSONArray("invitations") ?: JSONArray()
        val pending = (0 until invitations.length()).map { invitations.getJSONObject(it) }
            .filter { it.optBoolean("outbound") && it.optString("phase") in WAITING_PHASES }
            .map { PendingInvite(it.optString("offer"), it.optString("phase")) }
        return Detail(
            id = show.getString("group"),
            name = clean(text(show, "name")),
            channel = clean(text(show, "channel")),
            ownerIsMember = show.optBoolean("owner_is_member"),
            members = List(members.length()) { index ->
                val row = members.getJSONObject(index)
                Member(
                    id = row.getString("member"),
                    role = row.optString("role", "member"),
                    label = clean(text(row, "label")),
                    introducedBy = text(row, "introduced_by"),
                    exchange = text(row, "exchange"),
                    keyState = row.optJSONObject("key")?.let { text(it, "state") },
                )
            },
            // Only an introduction that is current in the log can be decided; older decisions are history.
            keyChanges = (0 until changes.length()).map { changes.getJSONObject(it) }
                .filter { it.optBoolean("current") }
                .map { row ->
                    KeyChange(
                        group = row.getString("group"), old = row.getString("old"), new = row.getString("new"),
                        event = row.getString("event"), state = row.optString("state", "pending"),
                        introducedBy = text(row, "introduced_by"), newCode = text(row, "verification_code"),
                        oldCode = text(row, "old_verification_code"),
                        oldBlocked = row.optBoolean("old_blocked"), newBlocked = row.optBoolean("new_blocked"),
                    )
                },
            missing = counts?.optInt("missing") ?: 0,
            waiting = counts?.optInt("waiting") ?: 0,
            conflicts = conflicts,
            rejected = rejected,
            membersWithoutRoute = show.optInt("members_without_route"),
            capacity = parseCapacity(show.optJSONObject("capacity")),
            pendingInvites = pending,
            addedBack = show.optBoolean("owner_added_back"),
        )
    }

    /**
     * Whether groups can use internet chat in this build (D-87): on from 0.3.14, together with the node's internet
     * groups setting. When the node has it off, group payloads are refused there; this flag decides only what the
     * group pages suggest, so the two are turned on and off in the same release.
     */
    const val INTERNET_GROUPS = true

    /** The phases of an invitation this device sent that still waits: not on the other device yet, or delivered there. */
    val WAITING_PHASES = setOf("outbound", "delivered")

    /**
     * Whether a `conflict` row of `group show` counts as a conflict on the group's page. Not a row of a fork made only of
     * accepted adds by one admin (D-67, E-74): several invitations open at once in one group give such adds, each citing
     * the membership of the moment it was offered. The node reports them as `author_fork`, as the spec does for any two
     * events of one author made at the same time, and marks every row of that fork `accepted_adds_only`. Adds unite, so
     * nothing is lost. Every other conflict row counts as before, also every row from a node without the field.
     */
    fun showsAsConflict(row: JSONObject): Boolean =
        !(row.optString("kind") == "author_fork" && row.opt("accepted_adds_only") == true)

    /** A person in the group: the label they were added with, or the short form of the node ID. */
    fun who(id: String, members: List<Member>, pinnedNames: Map<String, String>): String {
        members.firstOrNull { it.id == id }?.label?.let { return it }
        pinnedNames[id]?.let { clean(it) }?.let { return it }
        return SavedMessages.shortId(id)
    }

    fun exchangeText(exchange: String?): String = when (exchange) {
        null -> "Exchange state not reported"
        "self" -> "This device"
        "blocked" -> "Blocked by you. They can still receive your group messages."
        "key_not_approved" -> "Waiting for your decision on their new key"
        "routed" -> "A route is set"
        "no_route" -> "No direct route yet"
        "needs_protected_links" -> "Needs Protected Links on both devices"
        "inactive" -> "Not active: you are not a member"
        else -> "Exchange state: ${FeedText.clean(exchange, 32)}"
    }

    fun keyStateText(state: String?): String? = when (state) {
        null -> null
        "pending" -> "pending: needs your decision"
        "approved" -> "approved by you for this group"
        "rejected" -> "rejected by you"
        "verified" -> "verified: you pinned this exact identity"
        else -> FeedText.clean(state, 32)
    }

    /**
     * One member row: who, role, the exchange state exactly as `group show` reports it, and where the member came
     * from. A member who is not a pinned contact shows "Introduced by" until the owner pins the exact identity.
     */
    fun describeMember(member: Member, all: List<Member>, pinned: Set<String>, pinnedNames: Map<String, String>): String {
        val lines = mutableListOf(buildString {
            append(member.label ?: SavedMessages.shortId(member.id))
            if (member.label != null) append(" · ${SavedMessages.shortId(member.id)}")
            append(" · ${member.role}")
        })
        lines += exchangeText(member.exchange)
        if (member.exchange != "self") {
            val by = member.introducedBy?.let { who(it, all, pinnedNames) }
            lines += when {
                member.id in pinned -> "Pinned contact"
                by != null -> "Group member, not a contact · Introduced by $by"
                else -> "Group member, not a contact"
            }
        }
        keyStateText(member.keyState)?.let { lines += "Key change: $it" }
        return lines.joinToString("\n")
    }

    fun gapsText(detail: Detail): String {
        val lines = mutableListOf<String>()
        lines += if (detail.missing == 0) {
            "Known log gaps: 0. Zero known gaps does not prove the history is complete."
        } else {
            "Known log gaps: ${detail.missing}. The log refers to ${detail.missing} " +
                (if (detail.missing == 1) "event" else "events") + " it does not hold. Another member may supply them."
        }
        if (detail.waiting > 0) {
            lines += "${detail.waiting} " + (if (detail.waiting == 1) "event waits" else "events wait") + " for a missing earlier event."
        }
        if (detail.conflicts > 0) lines += "${detail.conflicts} conflict " + (if (detail.conflicts == 1) "row" else "rows") + " in the log."
        if (detail.rejected > 0) lines += "${detail.rejected} rejected " + (if (detail.rejected == 1) "event" else "events") + " in the log."
        return lines.joinToString("\n")
    }

    /** [hint] adds "Tap to approve or reject", for a row that is itself the button. */
    fun describeKeyChange(change: KeyChange, members: List<Member>, pinnedNames: Map<String, String>, hint: Boolean = true): String {
        val lines = mutableListOf(
            "Key change: ${SavedMessages.shortId(change.old)} → ${SavedMessages.shortId(change.new)}",
            "State: ${keyStateText(change.state)}",
        )
        change.introducedBy?.let { lines += "Introduced by ${who(it, members, pinnedNames)}" }
        change.newCode?.let { lines += "Verification code of the new identity: $it" }
        change.oldCode?.let { lines += "Verification code of the old identity: $it" }
        if (change.oldBlocked) lines += "You blocked the old identity."
        if (change.newBlocked) lines += "You blocked the new identity."
        if (hint) lines += "Tap to approve or reject"
        return lines.joinToString("\n")
    }

    fun decisionMessage(change: KeyChange): String = buildString {
        append("The group log replaced ${SavedMessages.shortId(change.old)} with ${SavedMessages.shortId(change.new)}. ")
        append("Compare the verification code of the new identity with the person in person or by a voice call.")
        change.newCode?.let { append("\n\nNew identity: $it") }
        change.oldCode?.let { append("\nOld identity: $it") }
        append("\n\nApproving applies to this exact change in this group only. It changes no contact, no other group and no block. ")
        append("Rejecting is kept and is not asked again, but you can still approve it later.")
        if (change.oldBlocked) {
            append("\n\nYou blocked the old identity. Approving or rejecting does not block the new one. ")
            append("You can block it separately.")
        }
    }

    /** D-24 item 4, D-28 item 4: offered only when the old identity is blocked and the new one is not yet. */
    fun canBlockNew(change: KeyChange): Boolean = change.oldBlocked && !change.newBlocked

    fun blockNewMessage(change: KeyChange): String =
        "Future messages from ${SavedMessages.shortId(change.new)} will be dropped before any app sees them, with no receipt. " +
            "This is separate from your decision about the key change. You can unblock them later in Contacts."

    fun forgetMessage(name: String?): String =
        "Delete this group's file, saved routes, key decisions and reservation marks from this device and free its place? " +
            "There is no undo." + (name?.let { "\n\nGroup: $it" } ?: "")

    // ----- invitations ---------------------------------------------------------------------------------------

    fun returnNote(invitation: Invitation): String? =
        if (canAccept(invitation) && invitation.former in setOf("removed", "left"))
            "You were in this group before. Accepting adds you again and keeps your earlier messages here."
        else null

    fun phaseText(invitation: Invitation): String {
        if (invitation.reason == "group_store_full")
            return "This phone's copy of the group is full, so it cannot take this invitation."
        if (invitation.reason == "already_member") return "You are already a member of this group."
        if (invitation.reason == "retained_history_conflicts")
            return "This phone's copy of the group disagrees with the inviter's. To join again, forget the group here and ask for a new invitation."
        val text = when (invitation.phase) {
            "collecting" -> "Collecting the proof from the inviter"
            "ready" -> "Ready: waiting for your decision"
            "accepted" -> "You accepted: waiting for the inviter to confirm"
            "declined" -> "Declined"
            "needs_admin" -> "Declined, but you are still listed: another admin must remove you"
            "stale" -> "Out of date: ask the inviter for a new invitation"
            "expired" -> "Expired"
            "joined" -> "Joined"
            "outbound" -> "Saved here, waiting to reach the contact"
            "delivered" -> "Sent: delivered, waiting for an answer"
            "published" -> "Sent: the inviter published the add"
            else -> "State: ${FeedText.clean(invitation.phase, 32)}"
        }
        return if (invitation.outbound && invitation.phase !in setOf("outbound", "delivered", "published")) "Sent by this device: $text" else text
    }

    /**
     * When an invitation ends. With a set device clock it says how long is left. With an unset clock it gives the
     * exact time in UTC, because "how long" cannot be known.
     */
    fun expiryText(expiresMs: Long, nowMs: Long): String {
        val exact = DateTimeFormatter.ofPattern("yyyy-MM-dd HH:mm 'UTC'").withZone(ZoneOffset.UTC)
            .format(Instant.ofEpochMilli(expiresMs))
        if (nowMs < CLOCK_FLOOR_MS) return "expires $exact (this device's clock is not set)"
        if (nowMs >= expiresMs) return "expired $exact"
        val minutes = (expiresMs - nowMs) / 60_000
        val left = when {
            minutes >= 2 * 24 * 60 -> "${minutes / (24 * 60)} days"
            minutes >= 60 -> "${minutes / 60} h ${minutes % 60} min"
            else -> "${maxOf(minutes, 1)} min"
        }
        return "expires in $left ($exact)"
    }

    fun inviterLabel(invitation: Invitation, pinnedNames: Map<String, String>): String {
        val id = invitation.inviterId
        val name = id?.let { pinnedNames[it] }?.let { clean(it) }
        return when {
            id == null -> "an unknown device"
            name != null -> "$name · ${SavedMessages.shortId(id)}"
            else -> SavedMessages.shortId(id)
        }
    }

    fun describeInvitation(invitation: Invitation, pinnedNames: Map<String, String>, nowMs: Long): String {
        val lines = mutableListOf(invitation.name ?: "Group ${SavedMessages.shortId(invitation.group)}")
        lines += phaseText(invitation)
        returnNote(invitation)?.let { lines += it }
        if (!invitation.outbound) lines += "From ${inviterLabel(invitation, pinnedNames)}"
        lines += expiryText(invitation.expiresMs, nowMs)
        if (canDecide(invitation)) lines += "Tap to review"
        return lines.joinToString("\n")
    }

    /** Only an incoming offer can be decided here: sending invitations is for apps and the desktop (D-6). */
    fun canAccept(invitation: Invitation): Boolean = !invitation.outbound && invitation.phase == "ready"

    fun canDecline(invitation: Invitation): Boolean =
        !invitation.outbound && invitation.phase in setOf("collecting", "ready", "accepted")

    fun canDecide(invitation: Invitation): Boolean = canAccept(invitation) || canDecline(invitation)

    /**
     * What the owner reads before confirming: the signed group name and channel, who invites, the exact add event ID
     * (this device joins, signed by the inviter) and the members as of the proof.
     */
    fun reviewMessage(invitation: Invitation, pinnedNames: Map<String, String>, appLabel: String? = null): String = buildString {
        when (invitation.former) {
            "removed" -> append("You were removed from this group.\n")
            "left" -> append("You left this group.\n")
        }
        append("Group: ${invitation.name ?: "not available yet"}\n")
        invitation.channel?.let { channel ->
            val label = if (channel == AppAccessProtocol.CHAT_CHANNEL) null else clean(appLabel)
            if (label != null && label != channel) append("App: $label ($channel)\n")
            else append("App channel: $channel\n")
        }
        append("Group ID: ${SavedMessages.shortId(invitation.group)}\n")
        invitation.addEventId?.let { append("Add event ID: $it\n") }
        append("Invited by: ${inviterLabel(invitation, pinnedNames)}\n")
        invitation.inviterCode?.let { append("Verification code of the inviter: $it\n") }
        append("\nThe add you are asked to accept: ${inviterLabel(invitation, pinnedNames)} adds this device to the group. ")
        append("The inviter's signature is kept private until you accept.")
        if (invitation.members.isNotEmpty()) {
            append("\n\nMembers as of the proof (${invitation.members.size}): ")
            append(invitation.members.joinToString(", ") { SavedMessages.shortId(it) })
        }
        append("\n\nAccepting saves your consent. This device joins after the inviter confirms the add. ")
        append("Declining closes the offer. If the inviter already added you, a signed leave is sent.")
    }

    /** The result line after import, accept or decline. */
    fun importResultText(result: JSONObject): String =
        "Invitation imported. The node now asks the inviter for the proof (offer ${SavedMessages.shortId(result.optString("offer"))})."
}
