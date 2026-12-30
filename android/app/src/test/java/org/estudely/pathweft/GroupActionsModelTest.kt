package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.w3c.dom.Element
import java.io.File
import java.util.Locale
import javax.xml.parsers.DocumentBuilderFactory

/** The texts of `res/values/group_actions.xml`, read as Android would format them. */
internal object GroupActionsXmlTexts : GroupActionsTexts {
    private val strings = HashMap<String, String>()

    init {
        val root = DocumentBuilderFactory.newInstance().newDocumentBuilder().parse(File("src/main/res/values/group_actions.xml")).documentElement
        for (index in 0 until root.childNodes.length) {
            val node = root.childNodes.item(index) as? Element ?: continue
            if (node.tagName == "string") strings[node.getAttribute("name")] = node.textContent.replace("\\n", "\n")
        }
    }

    fun has(name: String) = name in strings

    override fun text(id: GroupActionsMsg, vararg args: Any): String =
        String.format(Locale.ENGLISH, strings.getValue(groupActionsTextName(id)), *args)
}

/** What a person can do about a group and its members (D-62, E-66), and what each question says. */
class GroupActionsModelTest {
    private val texts = GroupActionsXmlTexts
    private val group = "1".repeat(64)
    private val me = "a".repeat(64)
    private val bob = "b".repeat(64)
    private val carol = "c".repeat(64)
    private val dave = "d".repeat(64)

    private fun member(id: String, role: String = "member", label: String? = null, exchange: String? = "routed") =
        GroupsUse.Member(id, role, label, me, exchange, null)

    private fun detail(vararg members: GroupsUse.Member, ownerIsMember: Boolean = true) = GroupsUse.Detail(
        group, "Lake trip", AppAccessProtocol.CHAT_CHANNEL, ownerIsMember, members.toList(), emptyList(), 0, 0, 0, 0, 0, null)

    @Test fun everyTextHasItsEntryInTheResources() {
        for (id in GroupActionsMsg.values()) assertTrue(id.name, texts.has(groupActionsTextName(id)))
        assertEquals(GroupActionsMsg.values().toSet(), GROUP_ACTIONS_STRINGS.keys)
    }

    @Test fun whoCanLeave() {
        val admin = member(me, "admin", exchange = "self")
        assertEquals(GroupLeave.ALONE, GroupActionsModel.leave(detail(admin), me))
        assertEquals(GroupLeave.ONLY_ADMIN, GroupActionsModel.leave(detail(admin, member(bob)), me))
        assertEquals(GroupLeave.CAN_LEAVE, GroupActionsModel.leave(detail(admin, member(bob, "admin")), me))
        assertEquals(GroupLeave.CAN_LEAVE, GroupActionsModel.leave(detail(member(me, exchange = "self"), member(bob, "admin")), me))
        assertEquals(GroupLeave.NOT_MEMBER, GroupActionsModel.leave(detail(member(bob, "admin"), ownerIsMember = false), me))
        assertTrue(GroupActionsModel.offersLeave(GroupLeave.CAN_LEAVE))
        assertTrue("the only admin is told why not", GroupActionsModel.offersLeave(GroupLeave.ONLY_ADMIN))
        assertFalse(GroupActionsModel.offersLeave(GroupLeave.ALONE))
        assertFalse(GroupActionsModel.offersLeave(GroupLeave.NOT_MEMBER))
    }

    @Test fun anAdminPromotesAndRemovesAnybodyButThemselvesAndAnybodyBlocksAMemberWhoIsNotAContact() {
        val shown = detail(member(me, "admin", exchange = "self"), member(bob), member(carol, "admin"), member(dave))
        val pinned = setOf(bob)
        fun of(id: String, blocked: Set<String> = emptySet()) =
            GroupActionsModel.memberActions(shown, me, shown.members.single { it.id == id }, pinned, blocked)
        assertEquals(emptyList<GroupMemberAction>(), of(me))
        assertEquals("a contact is blocked from their page", listOf(GroupMemberAction.PROMOTE, GroupMemberAction.REMOVE), of(bob))
        assertEquals("an admin is not made an admin again", listOf(GroupMemberAction.REMOVE, GroupMemberAction.BLOCK), of(carol))
        assertEquals(listOf(GroupMemberAction.PROMOTE, GroupMemberAction.REMOVE, GroupMemberAction.UNBLOCK), of(dave, setOf(dave)))
        // Not an admin: only the block.
        val plain = detail(member(me, exchange = "self"), member(bob, "admin"), member(dave))
        assertEquals(listOf(GroupMemberAction.BLOCK), GroupActionsModel.memberActions(plain, me, plain.members[2], pinned, emptySet()))
        assertEquals(emptyList<GroupMemberAction>(), GroupActionsModel.memberActions(plain, me, plain.members[1], setOf(bob), emptySet()))
        // After leaving nobody can be removed, but a member who is not a contact can still be blocked.
        val left = detail(member(bob, "admin", exchange = "inactive"), member(dave, exchange = "inactive"), ownerIsMember = false)
        assertEquals(listOf(GroupMemberAction.BLOCK), GroupActionsModel.memberActions(left, me, left.members[1], pinned, emptySet()))
    }

    @Test fun eachQuestionSaysWhatHappensAndWhatDoesNot() {
        val remove = GroupActionsModel.ask(GroupMemberAction.REMOVE, "Ravi", "Lake trip", GroupActionsTold.TOLD, texts)
        assertEquals("Remove Ravi from Lake trip?", remove.title)
        assertTrue(remove.message, remove.message.startsWith("Ravi and everyone else in the group see that you removed them."))
        assertTrue(remove.message, remove.message.contains("stays on their phone"))
        assertEquals("Remove", remove.confirm)
        // This phone does not tell somebody who is no contact, nor a blocked contact while blocked; since E-70 (D-65) a
        // member who is their contact passes the removal on (node tests a_blocked_contact_who_is_removed_… in
        // group_member_actions.rs, and group_removal_notice.rs).
        val passedOn = "A member who is their contact passes it on when their phones meet. Until then, or if no member " +
            "is their contact, Ravi’s phone still shows them in the group."
        val stranger = GroupActionsModel.ask(GroupMemberAction.REMOVE, "Ravi", "Lake trip", GroupActionsTold.NOT_CONTACT, texts)
        assertEquals(remove.title, stranger.title)
        for (fact in listOf("Everyone else in the group sees that you removed Ravi.", "no longer reaches the group",
                "Ravi is not your contact, so your phone cannot tell them. $passedOn", "stays on their phone")) {
            assertTrue(fact, stranger.message.contains(fact))
        }
        assertFalse(stranger.message, stranger.message.contains("Ravi and everyone else"))
        assertFalse(stranger.message, stranger.message.contains("not told"))
        val blocked = GroupActionsModel.ask(GroupMemberAction.REMOVE, "Ravi", "Lake trip", GroupActionsTold.BLOCKED, texts)
        assertTrue(blocked.message, blocked.message.contains(
            "You blocked Ravi, so your phone does not tell them while they are blocked. $passedOn"))
        assertFalse(blocked.message, blocked.message.contains("not your contact"))
        assertFalse(blocked.message, blocked.message.contains("not told"))
        assertEquals(GroupActionsTold.TOLD, GroupActionsModel.told(contact = true, blocked = false))
        assertEquals(GroupActionsTold.BLOCKED, GroupActionsModel.told(contact = true, blocked = true))
        assertEquals(GroupActionsTold.NOT_CONTACT, GroupActionsModel.told(contact = false, blocked = true))
        assertEquals(GroupActionsTold.NOT_CONTACT, GroupActionsModel.told(contact = false, blocked = false))
        // The member's menu names them exactly ("Ravi · 1a2b…"); its questions use the short name, which fits a title.
        val block = GroupActionsModel.ask(GroupMemberAction.BLOCK, "Ravi", "Lake trip", GroupActionsTold.NOT_CONTACT, texts)
        assertEquals("Block Ravi?", block.title)
        // Exactly what the node does (node test a_blocked_member_who_is_not_a_contact_is_hidden_here_and_not_told).
        for (fact in listOf("hidden on this phone", "also the ones already here", "stays hidden, also after you unblock",
                "Ravi is not told and stays in the group", "can still reach Ravi through the other members")) {
            assertTrue(fact, block.message.contains(fact))
        }
        val unblock = GroupActionsModel.ask(GroupMemberAction.UNBLOCK, "Ravi", "Lake trip", GroupActionsTold.NOT_CONTACT, texts)
        assertTrue(unblock.message, unblock.message.contains("show here again, also the earlier ones"))
        assertTrue(unblock.message, unblock.message.contains("while Ravi was blocked stays hidden"))
        assertEquals("Remove Ravi from the group", GroupActionsModel.label(GroupMemberAction.REMOVE, "Ravi", texts))
        assertEquals("Block Ravi", GroupActionsModel.label(GroupMemberAction.BLOCK, "Ravi", texts))
        assertEquals("Ravi is blocked. Their messages are hidden here.", GroupActionsModel.done(GroupMemberAction.BLOCK, "Ravi", texts))
    }

    /** Only what the group's rules let an admin do (pathweft-core `admin_only` and the retract rule), and who sees it. */
    @Test fun makingSomebodyAnAdminSaysWhatAnAdminCanDo() {
        val ask = GroupActionsModel.ask(GroupMemberAction.PROMOTE, "Ravi", "Lake trip", GroupActionsTold.TOLD, texts)
        assertEquals("Make Ravi an admin?", ask.title)
        for (fact in listOf("invite people", "remove members", "make others admins or take that away again",
                "retract anybody’s message", "Ravi could then also remove you", "Everyone in the group, Ravi too, sees",
                "This app cannot take it back")) {
            assertTrue(fact, ask.message.contains(fact))
        }
        assertEquals("Make admin", ask.confirm)
        assertEquals("Make Ravi an admin", GroupActionsModel.label(GroupMemberAction.PROMOTE, "Ravi", texts))
        assertEquals("Ravi is an admin now.", GroupActionsModel.done(GroupMemberAction.PROMOTE, "Ravi", texts))
    }

    @Test fun leavingAsksFirstAndTheOnlyAdminIsToldWhyNot() {
        val chat = GroupActionsModel.askLeave(GroupLeave.CAN_LEAVE, "Lake trip", null, texts)!!
        assertEquals("Leave Lake trip?", chat.title)
        assertTrue(chat.message, chat.message.startsWith("The others in the group see that you left."))
        assertTrue(chat.message, chat.message.contains("The chat stays on this phone, to read, until you forget the group."))
        assertEquals("Leave", chat.confirm)
        val app = GroupActionsModel.askLeave(GroupLeave.CAN_LEAVE, "Weather", "Weather Notes", texts)!!
        assertTrue(app.message, app.message.contains("Weather Notes can’t use the group any more"))
        val only = GroupActionsModel.askLeave(GroupLeave.ONLY_ADMIN, "Lake trip", null, texts)!!
        assertEquals("You can’t leave yet", only.title)
        assertTrue(only.message, only.message.contains("only admin of Lake trip"))
        assertTrue("it says how", only.message.contains("Make another member an admin first"))
        assertNull(GroupActionsModel.askLeave(GroupLeave.ALONE, "Lake trip", null, texts))
        assertNull(GroupActionsModel.askLeave(GroupLeave.NOT_MEMBER, "Lake trip", null, texts))
    }

    @Test fun deletingAContactAsksFirstAndSaysWhatStays() {
        val ask = GroupActionsModel.askDeleteContact("Anna", texts)
        assertEquals("Delete Anna?", ask.title)
        for (fact in listOf("Anna leaves your contacts.", "the messages that still wait for Anna are deleted",
                "Anna is not told", "Groups you share keep Anna as a member", "an invitation between you that still waits ends",
                "Apps lose their access to Anna.",
                "add Anna again later from their card")) {
            assertTrue(fact, ask.message.contains(fact))
        }
        assertEquals("Delete", ask.confirm)
    }

    @Test fun anInvitationWithoutADirectLinkWaitsUntilThePhonesMeet() {
        fun network(vararg rows: JSONObject) = JSONObject().put("people", JSONArray(rows.toList()))
        fun path(vararg hops: Int, over: String = "bluetooth") =
            JSONObject().put("over", over).put("hops", JSONArray(hops.toList()))
        assertEquals(true, GroupActionsModel.directPath(network(JSONObject().put("id", bob).put("path", path(1, 1))), bob))
        assertEquals(false, GroupActionsModel.directPath(network(JSONObject().put("id", bob).put("path", path(2, 2))), bob))
        assertEquals(false, GroupActionsModel.directPath(network(JSONObject().put("id", bob).put("path", path(1, 3))), bob))
        assertEquals(false, GroupActionsModel.directPath(network(JSONObject().put("id", bob)), bob))
        assertNull("a route set by hand: not known (an invitation takes no route of the app's)",
            GroupActionsModel.directPath(network(JSONObject().put("id", bob).put("path", JSONObject().put("over", "fixed"))), bob))
        assertNull(GroupActionsModel.directPath(network(JSONObject().put("id", carol).put("path", path(1, 1))), bob))
        assertNull(GroupActionsModel.directPath(null, bob))

        // An answer from before E-74 has one `invitation`, without its offer.
        val waiting = GroupActionsModel.parseInvitations(JSONObject().put("invitation",
            JSONObject().put("contact", bob).put("phase", "outbound").put("direct", false))).single()
        assertEquals(GroupActionsInvitation(bob, "outbound", false), waiting)
        // No member or offer counts here, so no far-away hint: the plain meet line stands alone.
        assertEquals("Your invitation to Anna waits until your phone and Anna’s phone meet. An invitation goes only " +
            "straight from one phone to the other, not through other devices.", GroupActionsModel.invitationText("outbound", false, "Anna", texts))
        assertTrue(GroupActionsModel.invitationText("outbound", true, "Anna", texts).startsWith("Your invitation to Anna waits to reach their phone."))
        assertTrue("not known: no claim about a link",
            GroupActionsModel.invitationText("outbound", null, "Anna", texts).startsWith("Your invitation to Anna waits to reach"))
        assertEquals("Your invitation to Anna reached their phone. They see it in Chats and on the Network screen.",
            GroupActionsModel.invitationText("delivered", null, "Anna", texts))
        assertTrue("whom it invites is not known", GroupActionsModel.invitationText("outbound", false, null, texts)
            .startsWith("Your invitation waits to reach them."))
        assertTrue(GroupActionsModel.invitationText("delivered", null, null, texts).startsWith("Your invitation reached them."))
        assertEquals(emptyList<GroupActionsInvitation>(), GroupActionsModel.parseInvitations(JSONObject()))
        assertEquals(emptyList<GroupActionsInvitation>(), GroupActionsModel.parseInvitations(null))
        assertEquals(emptyList<GroupActionsInvitation>(), GroupActionsModel.parseInvitations(JSONObject().put("invitation",
            JSONObject().put("contact", "x").put("phase", "outbound"))))
        assertEquals(emptyList<GroupActionsInvitation>(), GroupActionsModel.parseInvitations(JSONObject().put("invitation",
            JSONObject().put("contact", bob))))
    }

    /** 5C (A11): the node's internet fields are read from each invitation row and from the contact's network row. */
    @Test fun theInternetFieldsOfAnInvitationAreRead() {
        val sent = GroupActionsModel.parseInvitations(JSONObject().put("invitations", JSONArray()
            .put(JSONObject().put("offer", "o1").put("contact", bob).put("phase", "outbound").put("direct", false)
                .put("lane", "internet").put("internet_reachable", true).put("internet_proof_too_long", false))
            .put(JSONObject().put("offer", "o2").put("contact", carol).put("phase", "outbound")
                .put("lane", "nearby").put("internet_proof_too_long", true))
            .put(JSONObject().put("offer", "o3").put("contact", dave).put("phase", "outbound"))))
        assertEquals(GroupActionsInvitation(bob, "outbound", false, "o1", "internet", true, false), sent[0])
        assertEquals(GroupActionsInvitation(carol, "outbound", null, "o2", "nearby", null, true), sent[1])
        assertEquals("an older node names no lane", GroupActionsInvitation(dave, "outbound", null, "o3"), sent[2])
        fun network(row: JSONObject) = JSONObject().put("people", JSONArray().put(row))
        assertEquals(true, GroupActionsModel.internetReachable(network(JSONObject().put("id", bob).put("internet_reachable", true)), bob))
        assertEquals(false, GroupActionsModel.internetReachable(network(JSONObject().put("id", bob)), bob))
        assertNull(GroupActionsModel.internetReachable(network(JSONObject().put("id", carol).put("internet_reachable", true)), bob))
        assertNull(GroupActionsModel.internetReachable(null, bob))
    }

    /** 5C (A10, A11): the line for an invitation over the internet, one too long for it, and the far-away hint. */
    @Test fun anInvitationLineSaysWhichLaneItTakes() {
        fun sent(lane: String? = null, reachable: Boolean? = null, tooLong: Boolean = false) =
            GroupActionsInvitation(bob, "outbound", false, "o1", lane, reachable, tooLong)
        val internet = "Your invitation to Anna goes through internet relays. It can take a while: both phones need to be " +
            "online for a few exchanges before Anna can accept it."
        assertEquals(internet, GroupActionsModel.invitationText("outbound", false, "Anna", texts, sent("internet", true)))
        assertEquals("the lane counts even when their phone is near", internet,
            GroupActionsModel.invitationText("outbound", true, "Anna", texts, sent("internet", true)))
        assertEquals("reached over the internet, accepting can still take a while",
            "Your invitation to Anna reached their phone. They see it in Chats. Over the internet it can take a while before they can accept it.",
            GroupActionsModel.invitationText("delivered", null, "Anna", texts, sent("internet", true)))
        assertTrue("reached nearby keeps its line",
            GroupActionsModel.invitationText("delivered", null, "Anna", texts, sent("nearby")).startsWith("Your invitation to Anna reached their phone. They see it in Chats and"))
        val tooLong = "This group’s history is too long to send over the internet. Your invitation to Anna goes when your phones meet."
        assertEquals(tooLong, GroupActionsModel.invitationText("outbound", false, "Anna", texts, sent("nearby", true, tooLong = true)))
        assertTrue("their phone being near wins over too long",
            GroupActionsModel.invitationText("outbound", true, "Anna", texts, sent("nearby", true, tooLong = true))
                .startsWith("Your invitation to Anna waits to reach their phone."))
        assertTrue("too long only matters for an internet contact",
            GroupActionsModel.invitationText("outbound", false, "Anna", texts, sent("nearby", null, tooLong = true))
                .startsWith("Your invitation to Anna waits until your phone and Anna’s phone meet."))
        val hint = "If Anna is far away, connect with them over the internet (Add a person → We’re far apart). " +
            "The invitation then goes through internet relays."
        val far = GroupActionsModel.invitationText("outbound", false, "Anna", texts, sent("nearby"), internetGroups = true, internetRoom = true)
        assertTrue(far, far.startsWith("Your invitation to Anna waits until your phone and Anna’s phone meet nearby.") && far.endsWith("\n\n$hint"))
        assertFalse("no hint before groups can use the internet (D-87)",
            GroupActionsModel.invitationText("outbound", false, "Anna", texts, sent("nearby"), internetGroups = false, internetRoom = true).contains(hint))
        assertTrue("this build offers internet groups", GroupsUse.INTERNET_GROUPS)
        assertFalse("no hint for an internet contact",
            GroupActionsModel.invitationText("outbound", false, "Anna", texts, sent("nearby", true), internetGroups = true, internetRoom = true).contains(hint))
        assertFalse("no hint when the history is too long for the internet anyway",
            GroupActionsModel.invitationText("outbound", false, "Anna", texts, sent("nearby", null, tooLong = true), internetGroups = true, internetRoom = true).contains(hint))
        assertFalse("no hint when their phone is near",
            GroupActionsModel.invitationText("outbound", true, "Anna", texts, sent("nearby"), internetGroups = true, internetRoom = true).contains(hint))
    }

    /** E-74: one line for each invitation that waits, named where the person is known, ordered by name. */
    @Test fun everyInvitationThatWaitsHasItsOwnLine() {
        val result = JSONObject().put("invitations", JSONArray()
            .put(JSONObject().put("offer", "o-ravi").put("contact", bob).put("phase", "outbound").put("direct", false))
            .put(JSONObject().put("offer", "o-anna").put("contact", carol).put("phase", "delivered"))
            .put(JSONObject().put("offer", "o-bad").put("contact", "x").put("phase", "outbound")))
            // The list wins over the older single field.
            .put("invitation", JSONObject().put("contact", dave).put("phase", "outbound"))
        val sent = GroupActionsModel.parseInvitations(result)
        assertEquals(listOf(GroupActionsInvitation(bob, "outbound", false, "o-ravi"), GroupActionsInvitation(carol, "delivered", null, "o-anna")), sent)
        val names = mapOf(bob to "Ravi", carol to "Anna", dave to "Dev")
        val name = { id: String -> names.getValue(id) }
        val waiting = listOf(GroupsUse.PendingInvite("o-ravi", "outbound"), GroupsUse.PendingInvite("o-anna", "delivered"),
            GroupsUse.PendingInvite("o-unknown", "outbound"))
        val lines = GroupActionsModel.waitingLines(waiting, sent, name, texts)
        assertEquals(listOf("o-anna", "o-ravi", "o-unknown"), lines.map { it.offer })
        assertEquals(listOf("Anna", "Ravi", null), lines.map { it.person })
        assertTrue(lines[0].text, lines[0].text.startsWith("Your invitation to Anna reached their phone."))
        assertTrue(lines[1].text, lines[1].text.startsWith("Your invitation to Ravi waits until your phone and Ravi’s phone meet."))
        assertTrue("an invitation whose person is not known still has its line", lines[2].text.startsWith("Your invitation waits to reach them."))
        // The group's own list says which wait: a sent one it no longer lists has no line.
        assertEquals(listOf("o-ravi"), GroupActionsModel.waitingLines(waiting.take(1), sent, name, texts).map { it.offer })
        assertEquals(emptyList<GroupInviteLine>(), GroupActionsModel.waitingLines(emptyList(), sent, name, texts))
        // The one invitation of an older answer names no offer: it is taken for the one that waits, only when one waits.
        val older = GroupActionsModel.parseInvitations(JSONObject().put("invitation",
            JSONObject().put("contact", dave).put("phase", "outbound").put("direct", true)))
        val one = GroupActionsModel.waitingLines(waiting.take(1), older, name, texts).single()
        assertTrue(one.text, one.text.startsWith("Your invitation to Dev waits to reach their phone."))
        assertEquals(listOf(null, null), GroupActionsModel.waitingLines(waiting.take(2), older, name, texts).map { it.person })
    }

    /** E-74: the picker leaves out the people who are in the group, who are blocked, and who have an invitation that waits. */
    @Test fun thePickerLeavesOutMembersBlockedPeopleAndPeopleAlreadyInvited() {
        val erin = "e".repeat(64)
        val shown = detail(member(me, "admin", exchange = "self"), member(bob))
        val sent = listOf(GroupActionsInvitation(carol, "outbound", false, "o1"), GroupActionsInvitation(dave, "delivered", null, "o2"))
        assertEquals(setOf(erin), GroupActionsModel.invitable(setOf(bob, carol, dave, erin), emptySet(), shown, sent))
        assertEquals(emptySet<String>(), GroupActionsModel.invitable(setOf(bob, carol, dave, erin), setOf(erin), shown, sent))
        assertEquals("nothing waits", setOf(carol, dave, erin), GroupActionsModel.invitable(setOf(bob, carol, dave, erin), emptySet(), shown, emptyList()))
    }

    /**
     * E-74: only an invitation this phone sent for this group that still waits leaves a person out (NodeController reads
     * these rows): one that closed, one of another group and one sent to this phone do not.
     */
    @Test fun aClosedInvitationOrOneOfAnotherGroupHidesNobody() {
        val other = "2".repeat(64)
        fun row(peer: String, phase: String, group: String = this.group, outbound: Boolean = true) = JSONObject()
            .put("group", group).put("offer", "o-$peer-$phase").put("peer", peer).put("outbound", outbound).put("phase", phase)
        val rows = JSONArray(listOf(row("p-bob", "outbound"), row("p-carol", "delivered"), row("p-dave", "declined"),
            row("p-dave", "expired"), row("p-dave", "stale"), row("p-dave", "published"), row("p-erin", "outbound", other),
            row("p-frank", "ready", outbound = false)))
        assertEquals(listOf("p-bob", "p-carol"), GroupActionsModel.waitingSent(group, rows).map { it.getString("peer") })
        assertEquals(listOf("p-erin"), GroupActionsModel.waitingSent(other, rows).map { it.getString("peer") })
        assertEquals(emptyList<JSONObject>(), GroupActionsModel.waitingSent(group, null))
        // So Dave, whose invitations closed, and Erin, invited to another group, are offered again.
        val erin = "e".repeat(64)
        val sent = listOf(GroupActionsInvitation(bob, "outbound", false, "o1"), GroupActionsInvitation(carol, "delivered", null, "o2"))
        assertEquals(setOf(dave, erin), GroupActionsModel.invitable(setOf(bob, carol, dave, erin), emptySet(),
            detail(member(me, "admin", exchange = "self")), sent))
    }

    /** E-74 review L1: at the confirm, an invitation to the same person or a limit that came meanwhile is said, not sent. */
    @Test fun theConfirmRefusesAPersonInvitedMeanwhileAndAGroupThatFilledMeanwhile() {
        val shown = detail(member(me, "admin", exchange = "self"))
        val sent = listOf(GroupActionsInvitation(bob, "outbound", false, "o1"))
        val already = GroupActionsModel.refuseInvite(shown, sent, bob, "Ravi", 4, 25, texts)!!
        assertEquals("Ravi is invited already", already.title)
        assertEquals("Your invitation to Ravi waits. You can invite them again once they decline it or it expires.", already.message)
        assertNull(GroupActionsModel.refuseInvite(shown, sent, carol, "Anna", 4, 25, texts))
        val full = shown.copy(pendingInvites = List(4) { GroupsUse.PendingInvite("o$it", "outbound") })
        assertTrue(GroupActionsModel.refuseInvite(full, sent, carol, "Anna", 4, 25, texts)!!.message
            .startsWith("Waiting invitations in this group: 4 of 4"))
    }

    /**
     * E-74: at the group's four, its 25 places (members and waiting invitations) or the phone's eight, Invite says why
     * instead of sending a request the node refuses.
     */
    @Test fun invitingSaysWhenTheGroupOrThePhoneHasAsManyWaitingAsItCan() {
        fun waitingIn(count: Int, used: Int = count, members: Int = 1) = detail(member(me, "admin", exchange = "self"),
            *Array(members - 1) { member("%064x".format(it + 1)) }).copy(
            pendingInvites = List(count) { GroupsUse.PendingInvite("o$it", "outbound") },
            capacity = GroupsUse.Capacity(GroupsUse.Place(2, 16), GroupsUse.Place(used, 8), GroupsUse.Place(0, 8)))
        assertNull(GroupActionsModel.inviteFull(waitingIn(3), 4, 25, texts))
        val group = GroupActionsModel.inviteFull(waitingIn(4), 4, 25, texts)!!
        assertEquals("You can’t invite more yet", group.title)
        assertTrue(group.message, group.message.startsWith("Waiting invitations in this group: 4 of 4"))
        assertTrue(group.message, group.message.contains("when someone answers or an invitation expires"))
        // The eight of the phone also count invitations to it and those of other groups.
        val phone = GroupActionsModel.inviteFull(waitingIn(1, used = 8), 4, 25, texts)!!
        assertTrue(phone.message, phone.message.startsWith("Waiting invitations on this phone: 8 of 8"))
        assertNull(GroupActionsModel.inviteFull(waitingIn(1, used = 7), 4, 25, texts))
        // Members and waiting invitations together fill a group's 25 places (an add beyond them would push nobody in).
        assertNull(GroupActionsModel.inviteFull(waitingIn(0, members = 24), 4, 25, texts))
        val places = GroupActionsModel.inviteFull(waitingIn(1, members = 24), 4, 25, texts)!!
        assertTrue(places.message, places.message.startsWith("Members and waiting invitations in this group: 25 of 25, all the places a group has."))
        assertTrue("the group's four first", GroupActionsModel.inviteFull(waitingIn(4, members = 22), 4, 25, texts)!!
            .message.startsWith("Waiting invitations in this group"))
        // The limits as the node says them; one it did not report is left to the node.
        assertNull(GroupActionsModel.inviteFull(waitingIn(4, used = 4), null, 25, texts))
        assertNull(GroupActionsModel.inviteFull(waitingIn(1, members = 24), 4, null, texts))
        assertTrue(GroupActionsModel.inviteFull(waitingIn(4, used = 8), null, null, texts)!!.message.startsWith("Waiting invitations on this phone"))
        assertTrue(GroupActionsModel.inviteFull(waitingIn(2), 2, 25, texts)!!.message.startsWith("Waiting invitations in this group: 2 of 2"))
        assertNull("no capacity reported", GroupActionsModel.inviteFull(waitingIn(1).copy(capacity = null), 4, 25, texts))
    }

    /** E-66 review L2: a deletion is saved before its settings change and finished, or dropped, when the app starts again. */
    @Test fun aSavedDeletionIsFinishedWhenItsContactLeftTheSettingsAndDroppedWhenTheyAreThere() {
        val memory = mutableMapOf<String, String>()
        var failWrites = false
        val store = object : KeyValueStore {
            override fun getString(key: String, default: String?): String? = memory[key] ?: default
            override fun putString(key: String, value: String): Boolean = !failWrites && memory.put(key, value).let { true }
            override fun putStrings(entries: Map<String, String>): Boolean = !failWrites && memory.putAll(entries).let { true }
        }
        val deletions = GroupActionsDeletions(store)
        assertEquals(emptyMap<String, String>(), deletions.pending())
        assertTrue(deletions.begin(bob, "key-b"))
        assertTrue(deletions.begin(carol, "key-c"))
        // Read again from what was saved, as after a stop of the app.
        assertEquals(mapOf(bob to "key-b", carol to "key-c"), GroupActionsDeletions(store).pending())
        // Carol is in the settings again: her deletion never got there (or she was added again), and is dropped.
        assertEquals(mapOf(bob to "key-b") to setOf(carol), deletions.split(setOf(carol), setOf("key-x")))
        // Also when her key is there but could not be read as an ID.
        assertEquals(mapOf(bob to "key-b") to setOf(carol), deletions.split(emptySet(), setOf("key-c")))
        assertEquals(mapOf(bob to "key-b", carol to "key-c") to emptySet<String>(), deletions.split(emptySet(), emptySet()))
        assertTrue(deletions.done(carol))
        assertTrue(deletions.done(bob))
        assertTrue("ending one that is not saved is no failure", deletions.done(bob))
        assertEquals(emptyMap<String, String>(), deletions.pending())
        failWrites = true
        assertFalse("a deletion that cannot be saved does not go on", deletions.begin(bob, "key-b"))
        memory["deleting"] = "not json"
        assertEquals(emptyMap<String, String>(), deletions.pending())
    }

    @Test fun aDeletedContactLeavesTheSettingsWithItsFixedRouteAndNothingElseChanges() {
        val settings = JSONObject().put("name", "Android").put("relay", true).put("discovery", false)
            .put("contacts", JSONArray().put("key-a").put("key-b"))
            .put("routes", JSONArray().put(JSONObject().put("destination", bob).put("via", "10.0.0.2:4000"))
                .put(JSONObject().put("destination", carol).put("via", "10.0.0.3:4000")))
        val next = GroupActionsModel.settingsWithoutContact(settings, "key-b", bob)
        assertEquals(JSONArray().put("key-a").toString(), next.getJSONArray("contacts").toString())
        assertEquals(1, next.getJSONArray("routes").length())
        assertEquals(carol, next.getJSONArray("routes").getJSONObject(0).getString("destination"))
        assertEquals("Android", next.getString("name"))
        assertFalse(next.getBoolean("discovery"))
        assertEquals("the saved settings are not changed in place", 2, settings.getJSONArray("contacts").length())
        // Settings without routes keep having none.
        assertFalse(GroupActionsModel.settingsWithoutContact(JSONObject().put("contacts", JSONArray().put("key-b")), "key-b", bob).has("routes"))
    }

    /** 5E: an internet contact who may need an app update, and this phone's internet chat being off, change only the hint. */
    @Test fun theFarAwayHintIsReplacedForAnOldAppOrInternetChatOff() {
        fun sent(reachable: Boolean? = null, needsUpdate: Boolean = false) =
            GroupActionsInvitation(bob, "outbound", false, "o1", "nearby", reachable, internetNeedsUpdate = needsUpdate)
        val meets = "Your invitation to Anna waits until your phone and Anna’s phone meet. An invitation goes only straight from one phone to the other, not through other devices."
        val nearby = "Your invitation to Anna waits until your phone and Anna’s phone meet nearby."
        val hint = "If Anna is far away, connect with them over the internet (Add a person → We’re far apart). " +
            "The invitation then goes through internet relays."
        val needs = "$meets\n\nYou can’t invite Anna over the internet yet. They may need to update Pathweft or turn on Internet in Settings."
        val off = "$meets\n\nTurn on Internet in Settings to reach members who are far away."
        assertEquals(needs, GroupActionsModel.invitationText("outbound", false, "Anna", texts, sent(needsUpdate = true), internetGroups = true))
        // "Turn on" only for somebody this phone has an internet connection with; without one it cannot help.
        assertEquals(off, GroupActionsModel.invitationText("outbound", false, "Anna", texts, sent(), internetGroups = true,
            internetChatOn = false, internetContact = true))
        assertEquals("$nearby\n\n$hint", GroupActionsModel.invitationText("outbound", false, "Anna", texts, sent(),
            internetGroups = true, internetChatOn = false, internetContact = false, internetRoom = true))
        // The turn-on note only when the person turned internet chat off: a waiting network, no relay or a starting
        // node still has it on (InternetModel.enabled), so the hint stays.
        for (state in listOf("waiting_network", "no_relay", "starting", "checking")) {
            val model = InternetModel(JSONObject().put("enabled", true).put("state", state))
            assertTrue(state, model.enabled)
            assertEquals("$nearby\n\n$hint",
                GroupActionsModel.invitationText("outbound", false, "Anna", texts, sent(), internetGroups = true,
                    internetChatOn = model.enabled, internetContact = true, internetRoom = true))
        }
        assertEquals(off, GroupActionsModel.invitationText("outbound", false, "Anna", texts, sent(), internetGroups = true,
            internetChatOn = InternetModel(JSONObject().put("enabled", false).put("state", "off")).enabled, internetContact = true))
        // The same per invitation through waitingLines: bound gets the note, not bound keeps the hint.
        val waiting = listOf(GroupsUse.PendingInvite("o1", "outbound"))
        val one = listOf(GroupActionsInvitation(bob, "outbound", false, "o1"))
        fun waitingLine(chatOn: Boolean, bound: Set<String>) =
            GroupActionsModel.waitingLines(waiting, one, { "Anna" }, texts, chatOn, { it in bound }, internetGroups = true, memberCount = 2).single().text
        assertEquals(off, waitingLine(false, setOf(bob)))
        assertEquals("$nearby\n\n$hint", waitingLine(false, emptySet()))
        assertEquals("$nearby\n\n$hint", waitingLine(true, setOf(bob)))
        assertEquals("$nearby\n\n$hint",
            GroupActionsModel.invitationText("outbound", false, "Anna", texts, sent(), internetGroups = true, internetChatOn = true, internetRoom = true))
        // An active internet contact gets no hint, and no "needs update" either.
        assertEquals(meets, GroupActionsModel.invitationText("outbound", false, "Anna", texts, sent(reachable = true), internetGroups = true))
        // The field absent, or groups not using the internet: the plain line. By default groups
        // use the internet now, so the hint follows the meet line.
        assertEquals(meets, GroupActionsModel.invitationText("outbound", false, "Anna", texts, sent(), internetGroups = false))
        // No counts known: no hint, even though groups use the internet by default.
        assertEquals(meets, GroupActionsModel.invitationText("outbound", false, "Anna", texts))
        // The network row is read for both marks.
        fun network(row: JSONObject) = JSONObject().put("people", JSONArray().put(row))
        assertEquals(true, GroupActionsModel.internetNeedsUpdate(network(JSONObject().put("id", bob).put("internet_needs_update", true)), bob))
        assertEquals(false, GroupActionsModel.internetNeedsUpdate(network(JSONObject().put("id", bob)), bob))
        assertNull(GroupActionsModel.internetNeedsUpdate(network(JSONObject().put("id", carol)), bob))
        assertNull(GroupActionsModel.internetNeedsUpdate(null, bob))
        // The confirmed invitation row carries the mark too.
        val parsed = GroupActionsModel.parseInvitations(JSONObject().put("invitations", JSONArray().put(
            JSONObject().put("offer", "o1").put("contact", bob).put("phase", "outbound").put("internet_needs_update", true)))).single()
        assertEquals(GroupActionsInvitation(bob, "outbound", null, "o1", internetNeedsUpdate = true), parsed)
    }

    /** The far-away hint only when members + this offer + the other waiting offers fit the internet lane (at most 8). */
    @Test fun theFarAwayHintNeedsRoomInTheGroup() {
        val meets = "Your invitation to Anna waits until your phone and Anna’s phone meet. An invitation goes only " +
            "straight from one phone to the other, not through other devices."
        val nearby = "Your invitation to Anna waits until your phone and Anna’s phone meet nearby."
        val hint = "If Anna is far away, connect with them over the internet (Add a person → We’re far apart). " +
            "The invitation then goes through internet relays."
        fun lines(offers: List<Pair<String, String>>, memberCount: Int?) =
            GroupActionsModel.waitingLines(
                offers.map { GroupsUse.PendingInvite(it.first, "outbound") },
                offers.map { GroupActionsInvitation(it.second, "outbound", false, it.first, "nearby") },
                { "Anna" }, texts, memberCount = memberCount).map { it.text }
        // A group of 8 has no room for this offer on the internet lane.
        assertEquals(listOf(meets), lines(listOf("o1" to bob), 8))
        // Seven members plus another open offer: every other waiting offer counts as ahead here.
        val two = lines(listOf("o1" to bob, "o2" to carol), 7)
        assertTrue(two.toString(), two.size == 2 && two.all { it == meets })
        // Seven members and no other offer: the hint shows, under the nearby first line.
        assertEquals(listOf("$nearby\n\n$hint"), lines(listOf("o1" to bob), 7))
        // Unknown member count: no hint.
        assertEquals(listOf(meets), lines(listOf("o1" to bob), null))
    }
}
