package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject

/*
 * What a person can do about a group and its members (D-62, E-66): leave a group, remove a member (admins only),
 * block or unblock a member who is not their contact, what a group's page says about an invitation that waits, and
 * the plain parts of deleting a contact. Each action asks first, in plain words of what happens and what does not.
 * No Android types: GroupDetailActivity and GroupActionsDialogs draw and ask, GroupActionsModelTest checks every case.
 * The texts are in res/values/group_actions.xml ("group_actions_" and the entry's name in lower case).
 */

internal enum class GroupActionsMsg {
    MEMBER_ACTIONS, PROMOTE, REMOVE, BLOCK, UNBLOCK,
    PROMOTE_TITLE, PROMOTE_MESSAGE, PROMOTE_ACTION, PROMOTED,
    REMOVE_TITLE, REMOVE_MESSAGE, REMOVE_MESSAGE_BLOCKED, REMOVE_MESSAGE_NOT_CONTACT, REMOVE_ACTION, REMOVED,
    BLOCK_TITLE, BLOCK_MESSAGE, BLOCK_ACTION, BLOCKED,
    UNBLOCK_TITLE, UNBLOCK_MESSAGE, UNBLOCK_ACTION, UNBLOCKED,
    LEAVE, LEAVE_TITLE, LEAVE_MESSAGE, LEAVE_MESSAGE_APP, LEAVE_ACTION, LEFT, ONLY_ADMIN_TITLE, ONLY_ADMIN_MESSAGE,
    NOT_MEMBER, MEMBER_BLOCKED, INVITE_WAITS_TO_MEET, INVITE_WAITS_TO_MEET_NEARBY, INVITE_ON_ITS_WAY, INVITE_WAITS, INVITE_REACHED, INVITE_REACHED_SOMEONE,
    INVITE_INTERNET, INVITE_FAR_HINT, INVITE_NEEDS_UPDATE, INVITE_TOO_LONG, INVITE_REACHED_INTERNET, INTERNET_OFF,
    INVITE_FULL_TITLE, INVITE_GROUP_FULL, INVITE_MEMBERS_FULL, INVITE_PHONE_FULL, INVITE_ALREADY_TITLE, INVITE_ALREADY,
    CHAT_LEFT,
    DELETE_CONTACT_TITLE, DELETE_CONTACT_MESSAGE, DELETE_CONTACT_ACTION, DELETE_CONTACT_DONE,
    DELETE_CONTACT_OFF, DELETE_CONTACT_GONE, DELETE_CONTACT_UNSAVED, BUSY,
}

internal fun groupActionsTextName(id: GroupActionsMsg): String = "group_actions_" + id.name.lowercase()

internal interface GroupActionsTexts {
    fun text(id: GroupActionsMsg, vararg args: Any): String
}

/** What can be done about one member of a group, in the order of the member's menu. */
internal enum class GroupMemberAction { PROMOTE, REMOVE, BLOCK, UNBLOCK }

/**
 * Whether a member learns from this phone that they were removed. Only a contact who is not blocked gets the group's
 * copy (the outbox and its owed mark); a blocked contact gets none while blocked; somebody who is no contact gets the
 * node's one notice only over a group route set by hand, which the app never sets (D-32, D-33). Since E-70 (D-65)
 * every member who is the removed person's contact passes the removal on when their phones meet, so the questions
 * for BLOCKED and NOT_CONTACT say who tells them instead. Node tests in group_member_actions.rs and
 * group_removal_notice.rs.
 */
internal enum class GroupActionsTold { TOLD, BLOCKED, NOT_CONTACT }

/** A question before anything happens: its title, what happens and what does not, and the word of its button. */
internal data class GroupActionsAsk(val title: String, val message: String, val confirm: String)

/** Whether the person can leave a group. */
internal enum class GroupLeave {
    /** Not a member (left or removed): there is nothing to leave, the group can only be forgotten. */
    NOT_MEMBER,
    /** The only member. The group's rules refuse a leave of its last admin; forgetting it is the way. */
    ALONE,
    /** The only admin, with others in the group: a group always keeps one admin, so the node refuses the leave. */
    ONLY_ADMIN,
    CAN_LEAVE,
}

/**
 * An invitation this phone sent for a group and that waits for an answer: whom it invites, its phase (`outbound`:
 * not on the other phone yet; `delivered`), and whether that person's phone is next to this one now. [direct] is
 * null when it is not known. [offer] is null in the one `invitation` of an answer from before E-74. 5C (A11): [lane]
 * is the lane of the last request ("internet" or "nearby", null from an older node); [internetReachable] says that an
 * invitation to them can go over the internet (null when not asked); [proofTooLong] that the group's history is too
 * long for that (A10). 5E: [internetNeedsUpdate] that they are an internet contact whose side does not advertise
 * internet groups yet (an old app, or an update that has not reached us).
 */
internal data class GroupActionsInvitation(
    val contact: String, val phase: String, val direct: Boolean?, val offer: String? = null,
    val lane: String? = null, val internetReachable: Boolean? = null, val proofTooLong: Boolean = false,
    val internetNeedsUpdate: Boolean = false,
)

/** The line on a group's page for one invitation that waits (E-74), by its offer; [person] is null when not known. */
internal data class GroupInviteLine(val offer: String, val person: String?, val text: String)

internal object GroupActionsModel {
    fun leave(detail: GroupsUse.Detail, owner: String): GroupLeave {
        val me = detail.members.firstOrNull { it.id == owner }
        if (!detail.ownerIsMember || me == null) return GroupLeave.NOT_MEMBER
        if (detail.members.size == 1) return GroupLeave.ALONE
        if (me.role == "admin" && detail.members.count { it.role == "admin" } == 1) return GroupLeave.ONLY_ADMIN
        return GroupLeave.CAN_LEAVE
    }

    /**
     * What the person can do about [member] from its row: an admin makes a member who is not an admin yet an admin and
     * removes anybody but themselves (only while a member); anybody blocks or unblocks a member who is not their
     * contact. A contact is blocked from their own page, and this phone's own row has nothing.
     */
    fun memberActions(
        detail: GroupsUse.Detail, owner: String, member: GroupsUse.Member, pinned: Set<String>, blocked: Set<String>,
    ): List<GroupMemberAction> {
        if (member.id == owner || member.exchange == "self") return emptyList()
        val actions = mutableListOf<GroupMemberAction>()
        val admin = detail.ownerIsMember && detail.members.any { it.id == owner && it.role == "admin" }
        if (admin && member.role != "admin") actions += GroupMemberAction.PROMOTE
        if (admin) actions += GroupMemberAction.REMOVE
        if (member.id !in pinned) actions += if (member.id in blocked) GroupMemberAction.UNBLOCK else GroupMemberAction.BLOCK
        return actions
    }

    fun label(action: GroupMemberAction, name: String, texts: GroupActionsTexts): String = texts.text(when (action) {
        GroupMemberAction.PROMOTE -> GroupActionsMsg.PROMOTE
        GroupMemberAction.REMOVE -> GroupActionsMsg.REMOVE
        GroupMemberAction.BLOCK -> GroupActionsMsg.BLOCK
        GroupMemberAction.UNBLOCK -> GroupActionsMsg.UNBLOCK
    }, name)

    /** Whether a member is told of their removal from this phone: see [GroupActionsTold]. */
    fun told(contact: Boolean, blocked: Boolean): GroupActionsTold = when {
        contact && !blocked -> GroupActionsTold.TOLD
        contact -> GroupActionsTold.BLOCKED
        else -> GroupActionsTold.NOT_CONTACT
    }

    /**
     * The question before [action], with the member's [short] name ("Anna"): it follows the member's menu, whose title
     * names them exactly ("Anna · 1a2b…"), and a dialog's title has room for two lines only (text 2.0 at 320 dp).
     * [told]: whether they learn of a removal from this phone.
     */
    fun ask(action: GroupMemberAction, short: String, group: String, told: GroupActionsTold, texts: GroupActionsTexts): GroupActionsAsk = when (action) {
        // What the group's rules let an admin do (pathweft-core group: add, remove, promote and demote are for admins;
        // an admin also retracts anybody's message), so that nobody is made an admin without knowing what it means.
        GroupMemberAction.PROMOTE -> GroupActionsAsk(texts.text(GroupActionsMsg.PROMOTE_TITLE, short),
            texts.text(GroupActionsMsg.PROMOTE_MESSAGE, short), texts.text(GroupActionsMsg.PROMOTE_ACTION))
        GroupMemberAction.REMOVE -> GroupActionsAsk(texts.text(GroupActionsMsg.REMOVE_TITLE, short, group),
            texts.text(when (told) {
                GroupActionsTold.TOLD -> GroupActionsMsg.REMOVE_MESSAGE
                GroupActionsTold.BLOCKED -> GroupActionsMsg.REMOVE_MESSAGE_BLOCKED
                GroupActionsTold.NOT_CONTACT -> GroupActionsMsg.REMOVE_MESSAGE_NOT_CONTACT
            }, short),
            texts.text(GroupActionsMsg.REMOVE_ACTION))
        GroupMemberAction.BLOCK -> GroupActionsAsk(texts.text(GroupActionsMsg.BLOCK_TITLE, short),
            texts.text(GroupActionsMsg.BLOCK_MESSAGE, short), texts.text(GroupActionsMsg.BLOCK_ACTION))
        GroupMemberAction.UNBLOCK -> GroupActionsAsk(texts.text(GroupActionsMsg.UNBLOCK_TITLE, short),
            texts.text(GroupActionsMsg.UNBLOCK_MESSAGE, short), texts.text(GroupActionsMsg.UNBLOCK_ACTION))
    }

    /** What is said after the action was done. */
    fun done(action: GroupMemberAction, name: String, texts: GroupActionsTexts): String = texts.text(when (action) {
        GroupMemberAction.PROMOTE -> GroupActionsMsg.PROMOTED
        GroupMemberAction.REMOVE -> GroupActionsMsg.REMOVED
        GroupMemberAction.BLOCK -> GroupActionsMsg.BLOCKED
        GroupMemberAction.UNBLOCK -> GroupActionsMsg.UNBLOCKED
    }, name)

    /**
     * The question before leaving [group]. [app] is the name of the app that keeps a group of another app, null for
     * a group of the built-in chat, whose chat stays readable after leaving. The only admin is told why leaving is not
     * possible yet (the button is then only "OK"); the only member and a non-member get no question (no button).
     */
    fun askLeave(state: GroupLeave, group: String, app: String?, texts: GroupActionsTexts): GroupActionsAsk? = when (state) {
        GroupLeave.CAN_LEAVE -> GroupActionsAsk(texts.text(GroupActionsMsg.LEAVE_TITLE, group),
            if (app == null) texts.text(GroupActionsMsg.LEAVE_MESSAGE) else texts.text(GroupActionsMsg.LEAVE_MESSAGE_APP, app),
            texts.text(GroupActionsMsg.LEAVE_ACTION))
        GroupLeave.ONLY_ADMIN -> GroupActionsAsk(texts.text(GroupActionsMsg.ONLY_ADMIN_TITLE),
            texts.text(GroupActionsMsg.ONLY_ADMIN_MESSAGE, group), "")
        GroupLeave.ALONE, GroupLeave.NOT_MEMBER -> null
    }

    /** "Leave group" is offered to a member who is not alone in the group. */
    fun offersLeave(state: GroupLeave): Boolean = state == GroupLeave.CAN_LEAVE || state == GroupLeave.ONLY_ADMIN

    fun askDeleteContact(name: String, texts: GroupActionsTexts) = GroupActionsAsk(
        texts.text(GroupActionsMsg.DELETE_CONTACT_TITLE, name), texts.text(GroupActionsMsg.DELETE_CONTACT_MESSAGE, name),
        texts.text(GroupActionsMsg.DELETE_CONTACT_ACTION))

    // ----- the invitations that wait ---------------------------------------------------------------------------------

    /**
     * The `invitations` that NodeController.groupDetail adds, one for each open invitation this phone sent for the
     * group (E-74), or, in an answer without that list, its one `invitation`.
     */
    fun parseInvitations(result: JSONObject?): List<GroupActionsInvitation> {
        val rows = result?.optJSONArray("invitations") ?: return listOfNotNull(invitation(result?.optJSONObject("invitation")))
        return (0 until rows.length()).mapNotNull { invitation(rows.optJSONObject(it)) }
    }

    /**
     * The rows of a `group_invitations` answer that are invitations this phone sent for [group] and that still wait
     * (`outbound` or `delivered`): one that closed (published, declined, expired, stale), one of another group and one
     * sent to this phone are left out, so the person of a closed one can be invited again (E-74).
     */
    fun waitingSent(group: String, rows: JSONArray?): List<JSONObject> =
        (0 until (rows?.length() ?: 0)).mapNotNull { rows!!.optJSONObject(it) }.filter {
            it.optString("group") == group && it.optBoolean("outbound") && it.optString("phase") in GroupsUse.WAITING_PHASES
        }

    private fun invitation(row: JSONObject?): GroupActionsInvitation? {
        row ?: return null
        val contact = row.optString("contact").takeIf { AppAccessProtocol.isValidNodeId(it) } ?: return null
        val phase = row.optString("phase").takeIf { it.isNotEmpty() } ?: return null
        val direct = if (row.has("direct") && !row.isNull("direct")) row.optBoolean("direct") else null
        val reachable = if (row.has("internet_reachable") && !row.isNull("internet_reachable")) row.optBoolean("internet_reachable") else null
        return GroupActionsInvitation(
            contact, phase, direct, row.optString("offer").takeIf { it.isNotEmpty() },
            lane = row.optString("lane").takeIf { it.isNotEmpty() }, internetReachable = reachable,
            proofTooLong = row.optBoolean("internet_proof_too_long"),
            internetNeedsUpdate = row.optBoolean("internet_needs_update"),
        )
    }

    /**
     * One line for each invitation this phone sent for the group that waits (E-74: up to four in a group). [waiting]
     * (from `group show`) says which wait and in what phase; [sent] says whom each invites and whether their phone is
     * next to this one, and [name] names that person. An invitation whose person is not known gets a line without a
     * name. Ordered by name, so that the lines keep their places when the page reads them again.
     */
    fun waitingLines(
        waiting: List<GroupsUse.PendingInvite>, sent: List<GroupActionsInvitation>, name: (String) -> String,
        texts: GroupActionsTexts, internetChatOn: Boolean = true, internetContact: (String) -> Boolean = { false },
        internetGroups: Boolean = GroupsUse.INTERNET_GROUPS, memberCount: Int? = null,
    ): List<GroupInviteLine> {
        // The one invitation of an older answer names no offer: it is the one that waits when only one waits.
        val older = sent.singleOrNull()?.takeIf { it.offer == null && waiting.size == 1 }
        // The node refuses the internet lane unless members + this offer + the offers ahead of it
        // fit in MOST_INTERNET_GROUP_MEMBERS. Its order (delivered, then sent over the internet,
        // then expiry and offer id) is not in these rows, so every other waiting offer counts as
        // ahead here: the hint then shows only when the lane is open under either counting.
        val internetRoom = memberCount != null &&
            memberCount + waiting.size <= GroupPagesModel.MOST_INTERNET_GROUP_MEMBERS
        return waiting.map { pending ->
            val invitation = sent.firstOrNull { it.offer == pending.offer } ?: older
            val person = invitation?.let { name(it.contact) }
            GroupInviteLine(pending.offer, person,
                invitationText(pending.phase, invitation?.direct, person, texts, invitation, internetGroups = internetGroups,
                    internetChatOn = internetChatOn, internetContact = invitation?.let { internetContact(it.contact) } == true,
                    internetRoom = internetRoom))
        }.sortedWith(compareBy({ it.person == null }, { it.person?.lowercase() }, { it.offer }))
    }

    /**
     * Whether [contact]'s phone is next to this one now, from the `result` of `{"command":"network","contact":…}`:
     * true for a path of exactly one hop (`[1, 1]`: a neighbour that proved on its own link to be them), false for any
     * other path, which goes through other devices, as an invitation never does. Null when that is not known: no row for
     * them, or a route set by hand, which shows no hops and which an invitation does not take (the node takes a route
     * for an invitation only when the route names the invitee, and the app's routes never do).
     */
    fun directPath(network: JSONObject?, contact: String): Boolean? {
        val people = network?.optJSONArray("people") ?: return null
        for (index in 0 until people.length()) {
            val row = people.optJSONObject(index) ?: continue
            if (row.optString("id") != contact) continue
            val path = row.optJSONObject("path") ?: return false
            if (path.optString("over") == "fixed") return null
            val hops = path.optJSONArray("hops") ?: return false
            return hops.length() == 2 && hops.optInt(0) == 1 && hops.optInt(1) == 1
        }
        return null
    }

    /**
     * Whether an invitation to [contact] can go over the internet, from the `result` of
     * `{"command":"network","contact":…}` (5C, A11): the node marks their row `internet_reachable` only when it can.
     * Null when there is no row for them.
     */
    fun internetReachable(network: JSONObject?, contact: String): Boolean? {
        val people = network?.optJSONArray("people") ?: return null
        for (index in 0 until people.length()) {
            val row = people.optJSONObject(index) ?: continue
            if (row.optString("id") == contact) return row.optBoolean("internet_reachable")
        }
        return null
    }

    /**
     * Whether [contact] is an internet contact whose side does not advertise internet group work yet (an old app,
     * or an update that has not reached us), from the `result` of
     * `{"command":"network","contact":…}` (5E): the node marks their row `internet_needs_update`. Null when there is
     * no row for them.
     */
    fun internetNeedsUpdate(network: JSONObject?, contact: String): Boolean? {
        val people = network?.optJSONArray("people") ?: return null
        for (index in 0 until people.length()) {
            val row = people.optJSONObject(index) ?: continue
            if (row.optString("id") == contact) return row.optBoolean("internet_needs_update")
        }
        return null
    }

    /**
     * The line below "Invite a person" for one invitation in [phase], to [person] (null when not known). Nearby,
     * membership goes only straight between two phones, so while it has not reached them (`outbound`) and their phone is
     * not next to this one ([direct] false) it says that it waits until the two phones meet. 5C (A11): one whose last
     * request went over the internet ([sent]'s lane) says so; one to an internet contact whose group history is too long
     * for the internet says that it goes when they meet; and once groups can use the internet ([internetGroups],
     * D-87) the "meet" line for somebody who is not connected over the internet says how to reach them from afar.
     */
    fun invitationText(
        phase: String, direct: Boolean?, person: String?, texts: GroupActionsTexts, sent: GroupActionsInvitation? = null,
        internetGroups: Boolean = GroupsUse.INTERNET_GROUPS, internetChatOn: Boolean = true, internetContact: Boolean = false,
        internetRoom: Boolean = false,
    ): String = when {
        phase == "delivered" && person != null && sent?.lane == "internet" -> texts.text(GroupActionsMsg.INVITE_REACHED_INTERNET, person)
        phase == "delivered" && person != null -> texts.text(GroupActionsMsg.INVITE_REACHED, person)
        phase == "delivered" -> texts.text(GroupActionsMsg.INVITE_REACHED_SOMEONE)
        person == null -> texts.text(GroupActionsMsg.INVITE_WAITS)
        sent?.lane == "internet" -> texts.text(GroupActionsMsg.INVITE_INTERNET, person)
        direct == true -> texts.text(GroupActionsMsg.INVITE_ON_ITS_WAY, person)
        sent?.proofTooLong == true && sent.internetReachable == true -> texts.text(GroupActionsMsg.INVITE_TOO_LONG, person)
        // Connecting would not help an invitation whose history is too long for the internet anyway. An internet
        // contact (reachable) gets no hint: they are already reachable that way. One whose app may be too old is told
        // that instead, and when this phone's internet chat is off, how to turn it on (5C-2, 5E). "Turn on" only for
        // somebody we have an internet connection with: without a binding it cannot help, so the hint stays. The
        // far-away hint itself only when the group still fits the internet lane ([internetRoom], from
        // waitingLines' member and offer counts); without room the plain meet line stands alone.
        direct == false && internetGroups && sent?.internetReachable != true && sent?.proofTooLong != true -> when {
            sent?.internetNeedsUpdate == true ->
                texts.text(GroupActionsMsg.INVITE_WAITS_TO_MEET, person) + "\n\n" + texts.text(GroupActionsMsg.INVITE_NEEDS_UPDATE, person)
            !internetChatOn && internetContact ->
                texts.text(GroupActionsMsg.INVITE_WAITS_TO_MEET, person) + "\n\n" + texts.text(GroupActionsMsg.INTERNET_OFF)
            internetRoom ->
                texts.text(GroupActionsMsg.INVITE_WAITS_TO_MEET_NEARBY, person) + "\n\n" + texts.text(GroupActionsMsg.INVITE_FAR_HINT, person)
            else -> texts.text(GroupActionsMsg.INVITE_WAITS_TO_MEET, person)
        }
        direct == false -> texts.text(GroupActionsMsg.INVITE_WAITS_TO_MEET, person)
        else -> texts.text(GroupActionsMsg.INVITE_ON_ITS_WAY, person)
    }

    /**
     * Whom "Invite a person" offers: the [contacts] who are not [blocked], not in the group and have no invitation to it
     * that waits ([sent]); the node refuses a second invitation of one person to one group (E-74).
     */
    fun invitable(contacts: Set<String>, blocked: Set<String>, detail: GroupsUse.Detail, sent: List<GroupActionsInvitation>): Set<String> =
        contacts - blocked - detail.members.map { it.id }.toSet() - sent.map { it.contact }.toSet()

    /**
     * Why "Invite a person" cannot send one more invitation now, or null when it can (E-74), in the node's order: the
     * group has as many waiting as one group may have ([groupLimit], the node's `group_limit`), its members and waiting
     * invitations fill it ([memberLimit], the node's `member_limit`; an add beyond it would push nobody in), or this
     * phone keeps as many as it can (`pending_invitations` of the group's capacity, which also counts the invitations
     * to this phone and those of other groups). A limit the node did not report (null) is left to the node. The node
     * refuses each; the page says so instead of sending a request that fails.
     */
    fun inviteFull(detail: GroupsUse.Detail, groupLimit: Int?, memberLimit: Int?, texts: GroupActionsTexts): GroupActionsAsk? {
        val waiting = detail.pendingInvites.size
        val taken = detail.members.size + waiting
        val phone = detail.capacity?.pendingInvitations
        val message = when {
            groupLimit != null && groupLimit > 0 && waiting >= groupLimit -> texts.text(GroupActionsMsg.INVITE_GROUP_FULL, waiting, groupLimit)
            memberLimit != null && memberLimit > 0 && taken >= memberLimit -> texts.text(GroupActionsMsg.INVITE_MEMBERS_FULL, taken, memberLimit)
            phone != null && phone.limit > 0 && phone.used >= phone.limit -> texts.text(GroupActionsMsg.INVITE_PHONE_FULL, phone.used, phone.limit)
            else -> return null
        }
        return GroupActionsAsk(texts.text(GroupActionsMsg.INVITE_FULL_TITLE), message, "")
    }

    /**
     * At the confirm of an invitation to [contact] ([name] in short): why it cannot go now, or null when it can (E-74
     * review L1). The page reads the group again while the picker and the question are open, so [detail] and [sent]
     * are the latest: an invitation to the same person that came meanwhile, or a limit reached meanwhile, is said
     * instead of sending a request the node refuses.
     */
    fun refuseInvite(
        detail: GroupsUse.Detail, sent: List<GroupActionsInvitation>, contact: String, name: String, groupLimit: Int?,
        memberLimit: Int?, texts: GroupActionsTexts,
    ): GroupActionsAsk? = if (sent.any { it.contact == contact }) {
        GroupActionsAsk(texts.text(GroupActionsMsg.INVITE_ALREADY_TITLE, name), texts.text(GroupActionsMsg.INVITE_ALREADY, name), "")
    } else {
        inviteFull(detail, groupLimit, memberLimit, texts)
    }

    // ----- deleting a contact ------------------------------------------------------------------------------------------

    /**
     * The saved node settings without the contact [key] (node ID [id]): it leaves `contacts`, and a fixed route to it
     * leaves `routes`, because that route was only for reaching them. Everything else stays as it is.
     */
    fun settingsWithoutContact(settings: JSONObject, key: String, id: String): JSONObject {
        val next = JSONObject(settings.toString())
        val contacts = next.optJSONArray("contacts") ?: JSONArray()
        next.put("contacts", JSONArray(List(contacts.length()) { contacts.optString(it) }.filter { it.isNotEmpty() && it != key }))
        next.optJSONArray("routes")?.let { routes ->
            next.put("routes", JSONArray(List(routes.length()) { routes.optJSONObject(it) }
                .filter { it != null && it.optString("destination") != id }))
        }
        return next
    }
}

/**
 * Deleted contacts whose last steps have not all run yet (E-66 review L2), by node ID with their key. One is saved
 * before the settings change and ends when everything after it is done, so that a stop of the app in between cannot
 * leave their app access, name or mailbox label behind: NodeController finishes what is left when it starts again.
 */
internal class GroupActionsDeletions(private val store: KeyValueStore) {
    @Synchronized fun pending(): Map<String, String> {
        val saved = try { JSONObject(store.getString(KEY, "{}") ?: "{}") } catch (_: Exception) { JSONObject() }
        return saved.keys().asSequence().associateWith { saved.optString(it) }.filterValues { it.isNotEmpty() }
    }

    /** False when it could not be saved; then the deletion does not go on. */
    @Synchronized fun begin(id: String, key: String): Boolean = save(pending() + (id to key))

    @Synchronized fun done(id: String): Boolean = id !in pending() || save(pending() - id)

    /**
     * The saved deletions to finish and the ones to drop, given the contacts in the saved settings by node ID ([ids])
     * and as saved ([keys]): one whose contact is there, by either, never got to its settings change, or they were
     * added again since, and stays a contact. Both are asked, so that a key that could not be read is no deletion.
     */
    fun split(ids: Set<String>, keys: Set<String>): Pair<Map<String, String>, Set<String>> {
        val (drop, finish) = pending().entries.partition { (id, key) -> id in ids || key in keys }
        return finish.associate { it.key to it.value } to drop.map { it.key }.toSet()
    }

    private fun save(entries: Map<String, String>): Boolean = store.putString(KEY, JSONObject(entries as Map<*, *>).toString())

    private companion object {
        const val KEY = "deleting"
    }
}
