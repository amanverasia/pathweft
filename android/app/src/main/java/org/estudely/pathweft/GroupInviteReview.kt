package org.estudely.pathweft

/**
 * What the open review window of one group invitation shows at a moment (E-143 c, E-141). The window is opened while
 * the invitation can still be `collecting`; it follows the invitation by its group and offer, never another one, and
 * shows the Join button only when the same invitation is `ready`. Plain Kotlin, checked on the JVM.
 *
 * Names, group names, app labels and claimed names come from other people or other apps: they are cleaned with
 * [FeedText.clean] (the same cleaning the chat list uses) before they are shown.
 */
internal object GroupInviteReview {
    const val TITLE = "Invitation"

    /** Plain words while Pathweft still gets the signed invitation from the other phone. */
    const val COLLECTING = "Pathweft is still getting the invitation from the other phone. " +
        "Keep this window open; it will update when the invitation is ready."

    /** The invitation left the node's list while the window was open. */
    const val GONE = "This invitation is no longer available."

    const val DETAILS = "Details"

    /**
     * What joining really means today: the group log lists this phone as a member, so other members see it there and
     * can send group messages to it. They see the owner's name only if they saved it as a contact; this phone's
     * claimed name is not carried into the group. The original "see your name" sentence would therefore be false.
     */
    const val JOIN_SENTENCE = "If you join, the people in this group can see that you are a member and can write to you there."

    /** Closed phases: the window says so and offers only Back. */
    private val ENDED = setOf("declined", "needs_admin", "stale", "expired", "joined")

    /**
     * Everything the window shows before Details opens. [details] is today's full technical text, unchanged. [message]
     * is the plain text before Details, for tests and screen readers.
     */
    data class Plan(
        val name: String? = null,
        val invites: String? = null,
        val app: String? = null,
        val members: String? = null,
        val sentence: String,
        val details: String? = null,
        val canAccept: Boolean,
        val canDecline: Boolean,
    ) {
        val message: String
            get() = listOfNotNull(name, invites, app, members, sentence)
                .filter { it.isNotBlank() }.joinToString("\n")
        val hasDetails: Boolean get() = !details.isNullOrEmpty()
    }

    fun key(invitation: GroupsUse.Invitation): String = "invitation:${invitation.group}:${invitation.offer}"

    private fun cleanName(value: String?, max: Int = GroupsUse.NAME_CAP): String? =
        value?.let { FeedText.clean(it, max) }?.takeIf { it.isNotEmpty() }

    private fun groupName(invitation: GroupsUse.Invitation): String =
        cleanName(invitation.name) ?: "Group (name not available)"

    private fun invitesLine(
        invitation: GroupsUse.Invitation,
        names: Map<String, String>,
        claimedName: String?,
    ): String {
        val saved = invitation.inviterId?.let { cleanName(names[it]) }
        if (saved != null) return "$saved invites you"
        val claimed = cleanName(claimedName)
        if (claimed != null) return "$claimed invites you (not in your contacts)"
        return "Someone not in your contacts invites you"
    }

    /** "For the app <label>" only for another app's group; Pathweft's own groups have no such line. */
    private fun appLine(invitation: GroupsUse.Invitation, appLabel: String?): String? {
        val channel = cleanName(invitation.channel) ?: return null
        if (channel == AppAccessProtocol.CHAT_CHANNEL) return null
        val label = cleanName(appLabel) ?: channel
        return "For the app $label"
    }

    private fun unknownPeople(count: Int): String =
        if (count == 1) "1 person you don't know" else "$count people you don't know"

    private fun joinNames(names: List<String>): String = when (names.size) {
        1 -> names[0]
        else -> names.dropLast(1).joinToString(", ") + " and " + names.last()
    }

    /**
     * What the proof says about the people in the group. The engine's proof member list already contains this phone
     * (the signed add admits it), so [ownId] is left out here. Saved contact names come first; everyone else is only
     * counted, because their name is not known on this phone.
     */
    private fun membersLine(members: List<String>, names: Map<String, String>, ownId: String?): String {
        if (members.isEmpty()) return "The people in this group are not known yet."
        val others = members.filter { ownId == null || it != ownId }
        if (others.isEmpty()) return "No one else is in this group."
        val saved = others.mapNotNull { id -> cleanName(names[id]) }
        val unknown = others.size - saved.size
        val total = others.size
        val head = if (total == 1) "1 person is in this group" else "$total people are in this group"
        val body = when {
            unknown == 0 -> joinNames(saved)
            saved.isEmpty() -> unknownPeople(unknown)
            else -> saved.joinToString(", ") + ", and " + unknownPeople(unknown)
        }
        return "$head: $body"
    }

    private fun phaseSentence(invitation: GroupsUse.Invitation): String {
        when (invitation.reason) {
            "group_store_full" -> return "This phone's copy of the group is full, so it cannot take this invitation."
            "already_member" -> return "You are already a member of this group."
            "retained_history_conflicts" ->
                return "This phone has different history for this group, so ask for a new invitation after removing the group from this phone."
        }
        return when (invitation.phase) {
            "collecting" -> COLLECTING
            "ready" -> JOIN_SENTENCE
            "accepted" -> "You accepted, and this phone joins after the person who invited you confirms."
            "declined" -> "You declined this invitation."
            "needs_admin" -> "You declined, but you are still listed in this group, so someone who manages it has to remove you."
            "stale" -> "This invitation is out of date, so ask the inviter for a new one."
            "expired" -> "This invitation has expired."
            "joined" -> "You have joined this group."
            "outbound" -> "This invitation is saved on this phone and is waiting to reach the contact."
            "delivered" -> "This invitation was sent and is waiting for an answer."
            "published" -> "This invitation was sent, and the inviter published the add."
            else -> "Pathweft does not know what state this invitation is in."
        }
    }

    private fun plainPlan(invitation: GroupsUse.Invitation, canAccept: Boolean, canDecline: Boolean) = Plan(
        sentence = phaseSentence(invitation),
        canAccept = canAccept,
        canDecline = canDecline,
    )

    /**
     * [invitation] is the invitation with the reviewed group and offer right now, or null when it is gone. [appLabel]
     * is the name Android gives the app that keeps the group, when it is installed and known. [ownId] is this phone's
     * node ID, so the proof's own entry can be left out of the member line. [claimedName] is any name already known
     * for a non-contact inviter (for example from a pairing row).
     */
    fun plan(
        invitation: GroupsUse.Invitation?,
        names: Map<String, String>,
        appLabel: String? = null,
        ownId: String? = null,
        claimedName: String? = null,
    ): Plan = when {
        invitation == null -> Plan(sentence = GONE, canAccept = false, canDecline = false)
        invitation.phase == "collecting" -> Plan(
            sentence = COLLECTING,
            canAccept = false,
            canDecline = GroupsUse.canDecline(invitation),
        )
        invitation.phase in ENDED -> plainPlan(invitation, canAccept = false, canDecline = false)
        invitation.phase == "ready" -> Plan(
            name = groupName(invitation),
            invites = invitesLine(invitation, names, claimedName),
            app = appLine(invitation, appLabel),
            members = membersLine(invitation.members, names, ownId),
            sentence = JOIN_SENTENCE,
            details = GroupsUse.reviewMessage(invitation, names, appLabel),
            canAccept = GroupsUse.canAccept(invitation),
            canDecline = GroupsUse.canDecline(invitation),
        )
        invitation.phase == "accepted" -> Plan(
            name = groupName(invitation),
            invites = invitesLine(invitation, names, claimedName),
            app = appLine(invitation, appLabel),
            members = membersLine(invitation.members, names, ownId),
            sentence = phaseSentence(invitation),
            details = GroupsUse.reviewMessage(invitation, names, appLabel),
            canAccept = false,
            canDecline = GroupsUse.canDecline(invitation),
        )
        else -> plainPlan(invitation, GroupsUse.canAccept(invitation), GroupsUse.canDecline(invitation))
    }
}
