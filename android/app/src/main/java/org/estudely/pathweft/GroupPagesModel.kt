package org.estudely.pathweft

/*
 * What the two group pages show in the new look (D-56): "Groups" (invitations, joining with a reference, every group
 * on this phone, also those of other apps) and one group (who is in it and in reach, key changes, the facts). The
 * facts come from the node's own answers through GroupsUse, whose detailed wording stays; this file orders them and
 * adds the short texts of the new look from `res/values/chats.xml`. No Android types.
 */

/** One invitation: the group, what state it is in, and whether the owner can decide it here. */
internal data class InvitationLine(val key: String, val title: String, val lines: List<String>, val canDecide: Boolean, val description: String)

/** One group on this phone. [attention] marks a key change that needs the owner. */
internal data class GroupLine(val id: String, val name: String, val text: String, val attention: Boolean, val description: String)

/** One member of a group. [dot] is null when nothing is known about their reach, and for this phone. */
internal data class MemberLine(
    val id: String, val name: String, val text: String, val dot: Boolean?, val self: Boolean, val attention: Boolean,
    val description: String,
)

/** The line below a group's name: who is in reach, in the colour of that state. */
internal data class ReachLine(val text: String, val ink: Ink)

internal object GroupPagesModel {
    /**
     * The core's internet group limit: at most 8 members, this phone included
     * (`group_members(...).len() <= 8` in `crates/pathweft-node/src/node/internet.rs`, `internet_group`).
     */
    const val MOST_INTERNET_GROUP_MEMBERS = 8

    /**
     * [groupNames] are the names of the groups on this phone: a sent invitation carries no preview of its own. For a
     * sent invitation the node's row names the invited contact where an incoming one names the inviter.
     */
    fun invitations(
        invitations: List<GroupsUse.Invitation>, names: Map<String, String>, nowMs: Long, texts: ChatsTexts,
        groupNames: Map<String, String> = emptyMap(), appNames: Map<String, String> = emptyMap(),
    ): List<InvitationLine> = invitations.map { invitation ->
        val title = invitation.name ?: groupNames[invitation.group] ?: texts.text(ChatsMsg.GROUP_CALLED, SavedMessages.shortId(invitation.group))
        val person = GroupsUse.inviterLabel(invitation, names)
        val channel = invitation.channel?.takeIf { it != AppAccessProtocol.CHAT_CHANNEL }
        val lines = listOfNotNull(
            GroupsUse.phaseText(invitation),
            GroupsUse.returnNote(invitation),
            texts.text(if (invitation.outbound) ChatsMsg.INVITATION_TO else ChatsMsg.INVITATION_FROM, person)
                .takeIf { !invitation.outbound || invitation.inviterId != null },
            channel?.let { texts.text(ChatsMsg.INVITATION_APP, app(it, appNames[it], texts)) },
            GroupsUse.expiryText(invitation.expiresMs, nowMs),
        )
        InvitationLine(GroupInviteReview.key(invitation), title, lines, GroupsUse.canDecide(invitation),
            ChatsModel.sentences(title, *lines.toTypedArray()))
    }

    fun groups(groups: List<GroupsUse.GroupRow>, texts: ChatsTexts): List<GroupLine> = groups.map { row ->
        val name = row.name ?: texts.text(ChatsMsg.GROUP_NO_NAME)
        val parts = mutableListOf(texts.text(if (row.ownerIsMember) ChatsMsg.GROUP_MEMBER else ChatsMsg.GROUP_NOT_MEMBER))
        if (row.keyChangesPending > 0) parts += texts.plural(ChatsPlural.KEY_CHANGES, row.keyChangesPending, row.keyChangesPending)
        GroupLine(row.id, name, parts.joinToString(" · "), row.keyChangesPending > 0, ChatsModel.sentences(name, *parts.toTypedArray()))
    }

    /** "2 of 3 members in reach", "Nobody in reach right now", "Only you so far"; null when nothing is known. */
    fun reach(reach: GroupReach?, texts: ChatsTexts): ReachLine? = when {
        reach == null -> null
        reach.total == 0 -> ReachLine(texts.text(ChatsMsg.GROUP_ONLY_YOU), Ink.SOFT)
        // Nobody nearby but somebody by internet: not "Nobody in reach right now".
        reach.inReach == 0 && reach.byInternet > 0 ->
            ReachLine(texts.plural(ChatsPlural.MEMBERS_BY_INTERNET, reach.byInternet, reach.byInternet), Ink.LIVE)
        reach.inReach == 0 -> ReachLine(texts.text(ChatsMsg.GROUP_NOBODY_IN_REACH), Ink.WAIT)
        // Some nearby and some only by internet: the same counts as the chat header.
        reach.byInternet > 0 -> ReachLine(texts.text(ChatsMsg.MEMBERS_IN_REACH_INTERNET, reach.inReach, reach.total, reach.byInternet), Ink.LIVE)
        else -> ReachLine(texts.plural(ChatsPlural.MEMBERS_IN_REACH, reach.total, reach.inReach, reach.total), Ink.LIVE)
    }

    /** A line under the group's facts; [internetSettings] makes it open Settings → Internet chat. */
    data class GroupNote(val text: String, val internetSettings: Boolean = false)

    /**
     * The notes about internet delivery that apply (5E): the group is too large for it, or this phone's internet chat
     * is off while a member is an internet contact. A note that does not apply is not shown. With [internetGroups]
     * false (D-87) nothing is suggested at all.
     */
    fun internetNotes(
        detail: GroupsUse.Detail, reach: GroupReach?, internet: InternetModel, texts: ChatsTexts,
        actionsTexts: GroupActionsTexts, internetGroups: Boolean = GroupsUse.INTERNET_GROUPS,
        blocked: Set<String> = emptySet(),
    ): List<GroupNote> {
        // Before groups can use the internet (D-87) nothing about it is suggested, as in invitationText.
        if (!internetGroups) return emptyList()
        val notes = mutableListOf<GroupNote>()
        if (reach?.internetOverLimit == true) notes += GroupNote(texts.text(ChatsMsg.GROUP_INTERNET_LIMIT))
        // "Turn on" only when it can help: the person is a member, the group is within the core's limit (this phone
        // included, so the count is every member row), internet delivery is not over the limit, and a member who is
        // an internet contact is not blocked.
        val boundUnblocked = detail.ownerIsMember && reach?.internetOverLimit != true &&
            detail.members.size <= MOST_INTERNET_GROUP_MEMBERS && detail.members.any {
                it.exchange != "blocked" && it.id !in blocked && internet.bound(it.id)
            }
        if (!internet.enabled && boundUnblocked)
            notes += GroupNote(actionsTexts.text(GroupActionsMsg.INTERNET_OFF), internetSettings = true)
        return notes
    }

    /**
     * Every member, this phone first, then by name. With a `group_reach` answer a member whose exchange state is about
     * reaching them (`routed`, `no_route`, or not reported) gets a dot, and the text says whether they are in reach;
     * every other state keeps its own words (for example "Needs Protected Links on both devices", the reason a member
     * gets no group copies), and gets no dot. Pass [reach] only while the person is a member: the node then reports
     * `inactive` for everybody. [blocked] are the node IDs the person blocked; a blocked member who is not a contact
     * is said in [actionsTexts]' words, because only their group messages reach this phone (E-66).
     */
    fun members(
        detail: GroupsUse.Detail, owner: String, reach: GroupReach?, pinned: Set<String>, pinnedNames: Map<String, String>,
        texts: ChatsTexts, blocked: Set<String> = emptySet(), actionsTexts: GroupActionsTexts? = null,
    ): List<MemberLine> = detail.members.map { member ->
        val self = member.id == owner || member.exchange == "self"
        val name = if (self) texts.text(ChatsMsg.MEMBER_YOU) else memberName(member, pinned, pinnedNames)
        val aboutReach = !self && member.exchange in REACH_STATES
        val memberReach = if (aboutReach) reach?.member(member.id) else null
        val reached = memberReach?.inReach
        val isBlocked = !self && (member.exchange == "blocked" || member.id in blocked)
        // A member reached only by internet relay is not nearby: no dot claims a nearby path for them (5E).
        val internetRelay = !self && !isBlocked && reached == false && reach?.internetOverLimit != true &&
            memberReach?.internet == "reachable"
        val parts = mutableListOf<String>()
        if (member.role == "admin") parts += texts.text(ChatsMsg.MEMBER_ADMIN)
        when {
            self -> parts += texts.text(ChatsMsg.MEMBER_THIS_PHONE)
            isBlocked && member.id !in pinned && actionsTexts != null -> parts += actionsTexts.text(GroupActionsMsg.MEMBER_BLOCKED)
            isBlocked -> parts += texts.text(ChatsMsg.MEMBER_BLOCKED)
            reached == true -> {
                parts += texts.text(ChatsMsg.MEMBER_IN_REACH)
                memberReach.over?.let { parts += linkLabel(it, memberReach.transport, texts) }
            }
            reached == false -> parts += when {
                // A nearby path always wins (D-77). Internet labels only when the node sent them (5E), and the
                // needs-update one only while the group is within the internet limit.
                internetRelay -> texts.text(ChatsMsg.LINK_INTERNET)
                reach?.internetOverLimit != true && memberReach.internet == "needs_update" -> texts.text(ChatsMsg.MEMBER_NEEDS_UPDATE)
                else -> texts.text(ChatsMsg.MEMBER_NO_PATH)
            }
            else -> parts += GroupsUse.exchangeText(member.exchange)
        }
        if (!self && member.id !in pinned) {
            val by = member.introducedBy?.takeIf { it != owner }?.let { GroupsUse.who(it, detail.members, pinnedNames) }
            parts += when {
                member.introducedBy == owner -> texts.text(ChatsMsg.MEMBER_INTRODUCED_BY_YOU)
                by != null -> texts.text(ChatsMsg.MEMBER_INTRODUCED, by)
                else -> texts.text(ChatsMsg.MEMBER_NOT_CONTACT)
            }
        }
        GroupsUse.keyStateText(member.keyState)?.let { parts += texts.text(ChatsMsg.MEMBER_KEY, it) }
        val attention = member.keyState == "pending" || member.exchange == "key_not_approved"
        MemberLine(member.id, name, parts.joinToString(" · "), reached.takeIf { !isBlocked && !internetRelay }, self, attention,
            ChatsModel.sentences(name, *parts.toTypedArray()))
    }.sortedWith(compareBy({ !it.self }, { it.name.lowercase() }, { it.id }))

    /** The exchange states that are about reaching a member, which the words of `group_reach` replace. */
    private val REACH_STATES = setOf(null, "routed", "no_route")

    private fun linkLabel(over: String, transport: String?, texts: ChatsTexts): String = when (connectionLink(over, transport)) {
        ConnectionLink.BLUETOOTH -> texts.text(ChatsMsg.LINK_BLUETOOTH)
        ConnectionLink.SAME_WIFI -> texts.text(ChatsMsg.LINK_SAME_WIFI)
        ConnectionLink.WIFI_AWARE -> texts.text(ChatsMsg.LINK_WIFI_AWARE)
        ConnectionLink.WIFI_DIRECT -> texts.text(ChatsMsg.LINK_WIFI_DIRECT)
        ConnectionLink.DIRECT_WIFI -> texts.text(ChatsMsg.LINK_DIRECT_WIFI)
        ConnectionLink.FIXED -> texts.text(ChatsMsg.LINK_FIXED)
        ConnectionLink.OTHER -> texts.text(ChatsMsg.LINK_OTHER)
    }

    /**
     * A member's name on the group's page: the name the person gave a contact, otherwise the label the member was added
     * with and the start of the ID ("Ravi · 1a2b…"), or only the start of the ID. A label is only what an admin
     * wrote, so a contact is never shown under it, and nobody under a contact's name.
     */
    fun memberName(member: GroupsUse.Member, pinned: Set<String>, pinnedNames: Map<String, String>): String {
        val short = SavedMessages.shortId(member.id)
        if (member.id in pinned) {
            pinnedNames[member.id]?.let { FeedText.clean(it, GroupsUse.NAME_CAP) }?.takeIf { it.isNotBlank() }?.let { return it }
        }
        return member.label?.let { "$it · $short" } ?: short
    }

    /** A key change asks for the person's decision only while it is pending; a decided one can still be changed. */
    fun keyPending(change: GroupsUse.KeyChange): Boolean = change.state == "pending"

    /** Which app keeps the group: the built-in chat, another app by its name if it is installed, or its channel. */
    fun app(channel: String?, label: String?, texts: ChatsTexts): String = when {
        channel == null -> texts.text(ChatsMsg.APP_UNKNOWN)
        channel == AppAccessProtocol.CHAT_CHANNEL -> texts.text(ChatsMsg.APP_CHAT, channel)
        label != null && label != channel -> texts.text(ChatsMsg.APP_NAMED, label, channel)
        else -> channel
    }
}
