package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** The Groups page and the page of one group in the new look: what each row says, in which order, with which dot. */
class GroupPagesModelTest {
    private val group = "1".repeat(64)
    private val me = "a".repeat(64)
    private val bob = "b".repeat(64)
    private val carol = "c".repeat(64)
    private val dave = "d".repeat(64)
    private val now = 1_765_000_000_000L
    private val texts = ChatsXmlTexts

    private fun invitation(phase: String, outbound: Boolean = false, name: String? = "Lake trip", inviter: String? = bob) =
        GroupsUse.Invitation(group, "offer-$phase", "peer", inviter, "12345", "event", outbound, phase, now + 3_600_000L,
            name, AppAccessProtocol.CHAT_CHANNEL, listOf(me, bob))

    @Test fun anInvitationSaysItsStateWhoInvitesAndWhenItEnds() {
        val lines = GroupPagesModel.invitations(listOf(invitation("ready")), mapOf(bob to "Bob"), now, texts).single()
        assertEquals("Lake trip", lines.title)
        assertEquals(listOf("Ready: waiting for your decision", "From Bob · ${SavedMessages.shortId(bob)}",
            GroupsUse.expiryText(now + 3_600_000L, now)), lines.lines)
        assertTrue(lines.canDecide)
        assertTrue(lines.description, lines.description.startsWith("Lake trip. Ready: waiting for your decision. From Bob"))
    }

    @Test fun aSentInvitationSaysToWhomAndCannotBeDecidedHere() {
        // For a sent invitation the node's row names the invited contact.
        val sent = GroupPagesModel.invitations(listOf(invitation("delivered", outbound = true, name = null)), mapOf(bob to "Bob"), now,
            texts, groupNames = mapOf(group to "Lake trip")).single()
        assertEquals("Lake trip", sent.title)
        assertEquals(listOf("Sent: delivered, waiting for an answer", "To Bob · ${SavedMessages.shortId(bob)}",
            GroupsUse.expiryText(now + 3_600_000L, now)), sent.lines)
        assertFalse(sent.canDecide)
        // Without the invited contact's ID nobody is named.
        val unknown = GroupPagesModel.invitations(listOf(invitation("outbound", outbound = true, inviter = null)), emptyMap(), now, texts).single()
        assertEquals(2, unknown.lines.size)
    }

    @Test fun anInvitationWithoutANameIsCalledByItsShortId() {
        val unnamed = GroupPagesModel.invitations(listOf(invitation("collecting", name = null, inviter = null)), emptyMap(), now, texts).single()
        assertEquals("Group ${SavedMessages.shortId(group)}", unnamed.title)
        assertTrue(unnamed.lines.contains("From an unknown device"))
        assertTrue("collecting can still be declined", unnamed.canDecide)
    }

    @Test fun eachGroupSaysWhetherTheOwnerIsInItAndWhatWaits() {
        val rows = GroupPagesModel.groups(listOf(
            GroupsUse.GroupRow(group, "Lake trip", true, 0, 0),
            GroupsUse.GroupRow(bob, null, false, 2, 0),
            GroupsUse.GroupRow(carol, "Weather", true, 1, 0)), texts)
        assertEquals(GroupLine(group, "Lake trip", "You are a member", false, "Lake trip. You are a member."), rows[0])
        assertEquals("Group (name not available)", rows[1].name)
        assertEquals("You are not a member · 2 key changes need your decision", rows[1].text)
        assertTrue(rows[1].attention)
        assertEquals("You are a member · 1 key change needs your decision", rows[2].text)
        assertEquals("Weather. You are a member. 1 key change needs your decision.", rows[2].description)
    }

    @Test fun theLineBelowTheNameSaysWhoIsInReach() {
        assertNull(GroupPagesModel.reach(null, texts))
        assertEquals(ReachLine("Only you so far", Ink.SOFT), GroupPagesModel.reach(GroupReach(0, 0, emptyList()), texts))
        assertEquals(ReachLine("Nobody in reach right now", Ink.WAIT), GroupPagesModel.reach(GroupReach(3, 0, emptyList()), texts))
        assertEquals(ReachLine("2 of 3 members in reach", Ink.LIVE), GroupPagesModel.reach(GroupReach(3, 2, emptyList()), texts))
        assertEquals(ReachLine("1 of 1 member in reach", Ink.LIVE), GroupPagesModel.reach(GroupReach(1, 1, emptyList()), texts))
    }

    private fun detail(): GroupsUse.Detail = GroupsUse.parseDetail(JSONObject()
        .put("group", group).put("name", "Lake trip").put("channel", AppAccessProtocol.CHAT_CHANNEL).put("owner_is_member", true)
        .put("members", JSONArray()
            .put(JSONObject().put("member", dave).put("role", "member").put("label", "").put("introduced_by", bob).put("exchange", "no_route"))
            .put(JSONObject().put("member", bob).put("role", "admin").put("label", "Bob").put("introduced_by", me).put("exchange", "routed"))
            .put(JSONObject().put("member", me).put("role", "admin").put("label", "").put("introduced_by", me).put("exchange", "self"))
            .put(JSONObject().put("member", carol).put("role", "member").put("label", "").put("introduced_by", me).put("exchange", "blocked")
                .put("key", JSONObject().put("state", "pending")))), JSONArray())

    @Test fun membersWithTheirDotsThisPhoneFirst() {
        val reach = GroupReach(3, 1, listOf(GroupReach.Member(bob, true, true, "bluetooth"), GroupReach.Member(dave, false, false, null)))
        val lines = GroupPagesModel.members(detail(), me, reach, setOf(bob, carol), mapOf(carol to "Carol"), texts)
        // Bob is a contact without a name of the owner's: his label is only an admin's word, so the ID's start follows.
        val bobName = "Bob · ${SavedMessages.shortId(bob)}"
        assertEquals(listOf("You", bobName, "Carol", SavedMessages.shortId(dave)), lines.map { it.name })
        val you = lines[0]
        assertTrue(you.self)
        assertNull("no dot for this phone", you.dot)
        assertEquals("Admin · This phone", you.text)
        assertEquals("Admin · In reach · Bluetooth", lines[1].text)
        assertEquals(true, lines[1].dot)
        assertEquals(ChatsModel.sentences(bobName, "Admin", "In reach", "Bluetooth"), lines[1].description)
        // Blocked: said as it is; the answer had no row for Carol, so no dot.
        assertEquals("Blocked by you. They still get your group messages. · Key change: pending: needs your decision", lines[2].text)
        assertNull(lines[2].dot)
        assertTrue(lines[2].attention)
        assertEquals("No path right now · Not a contact, introduced by Bob", lines[3].text)
        assertEquals(false, lines[3].dot)
    }

    @Test fun withoutAReachAnswerMembersKeepTheExchangeStateAndHaveNoDot() {
        val lines = GroupPagesModel.members(detail(), me, null, setOf(bob), emptyMap(), texts)
        assertTrue(lines.all { it.dot == null })
        assertEquals("Admin · A route is set", lines.single { it.id == bob }.text)
        assertEquals("No direct route yet · Not a contact, introduced by Bob", lines.single { it.id == dave }.text)
        assertEquals("Blocked by you. They still get your group messages. · Not a contact, introduced by you · Key change: pending: needs your decision",
            lines.single { it.id == carol }.text)
    }

    @Test fun theAppThatKeepsAGroup() {
        assertEquals("Chat, built in (com.pathweft.app)", GroupPagesModel.app(AppAccessProtocol.CHAT_CHANNEL, null, texts))
        assertEquals("Weather Notes (org.example.weather)", GroupPagesModel.app("org.example.weather", "Weather Notes", texts))
        assertEquals("org.example.weather", GroupPagesModel.app("org.example.weather", null, texts))
        assertEquals("org.example.weather", GroupPagesModel.app("org.example.weather", "org.example.weather", texts))
        assertEquals("Not known", GroupPagesModel.app(null, null, texts))
    }

    @Test fun aKeyChangeRowWithItsOwnButtonDoesNotSayTapToReview() {
        val change = GroupsUse.KeyChange(group, carol, dave, "e".repeat(64), "pending", bob, null, null, false, false)
        assertTrue(GroupsUse.describeKeyChange(change, emptyList(), emptyMap()).endsWith("Tap to approve or reject"))
        assertFalse(GroupsUse.describeKeyChange(change, emptyList(), emptyMap(), hint = false).contains("Tap"))
    }

    // The review of the Chats place (coordinator, 16 Dec 2026), items 2 to 4, and the blocked members of E-66.

    private fun member(id: String, exchange: String?, label: String? = null, role: String = "member") =
        GroupsUse.Member(id, role, label, me, exchange, null)

    private fun detailOf(vararg members: GroupsUse.Member, ownerIsMember: Boolean = true) = GroupsUse.Detail(group, "Lake trip",
        AppAccessProtocol.CHAT_CHANNEL, ownerIsMember, members.toList(), emptyList(), 0, 0, 0, 0, 0, null)

    /** Item 2: the words of reach replace only the states about reaching; every other state keeps its words. */
    @Test fun reachReplacesOnlyTheStatesAboutReachingAMember() {
        val reach = GroupReach(3, 3, listOf(GroupReach.Member(bob, true, true, "bluetooth"),
            GroupReach.Member(carol, true, true, "bluetooth"), GroupReach.Member(dave, true, true, "bluetooth")))
        val shown = detailOf(member(me, "self", role = "admin"), member(bob, "needs_protected_links"),
            member(carol, "key_not_approved"), member(dave, "routed"))
        val lines = GroupPagesModel.members(shown, me, reach, setOf(bob, carol, dave), emptyMap(), texts).associateBy { it.id }
        assertEquals("Needs Protected Links on both devices", lines.getValue(bob).text)
        assertNull("no dot beside words that are not about reach", lines.getValue(bob).dot)
        assertEquals("Waiting for your decision on their new key", lines.getValue(carol).text)
        assertNull(lines.getValue(carol).dot)
        assertEquals("In reach · Bluetooth", lines.getValue(dave).text)
        assertEquals(true, lines.getValue(dave).dot)
    }

    @Test fun reachedMembersNameEveryConnectionType() {
        val e = "e".repeat(64)
        val f = "f".repeat(64)
        val g = "0".repeat(64)
        val h = "2".repeat(64)
        val shown = detailOf(
            member(me, "self"),
            member(bob, "routed"),
            member(carol, "routed"),
            member(dave, "routed"),
            member(e, "routed"),
            member(f, "routed"),
            member(g, "routed"),
            member(h, "routed"),
        )
        val reach = GroupReach(7, 7, listOf(
            GroupReach.Member(bob, true, true, "lan"),
            GroupReach.Member(carol, true, true, "direct_wifi", "wifi_aware"),
            GroupReach.Member(dave, true, true, "direct_wifi", "wifi_direct"),
            GroupReach.Member(e, true, true, "direct_wifi"),
            GroupReach.Member(f, false, true, "fixed"),
            GroupReach.Member(g, true, true, "other"),
            GroupReach.Member(h, true, true, null),
        ))
        val lines = GroupPagesModel.members(shown, me, reach, setOf(bob, carol, dave, e, g, h), emptyMap(), texts).associateBy { it.id }
        assertEquals("In reach · Same Wi-Fi", lines.getValue(bob).text)
        assertEquals("In reach · Wi-Fi Aware", lines.getValue(carol).text)
        assertEquals("In reach · Wi-Fi Direct", lines.getValue(dave).text)
        assertEquals("In reach · Direct Wi-Fi", lines.getValue(e).text)
        assertEquals("In reach · Fixed route · Not a contact, introduced by you", lines.getValue(f).text)
        assertEquals("In reach · Another connection", lines.getValue(g).text)
        assertEquals("In reach", lines.getValue(h).text)
    }

    /** Item 2: after leaving, the node reports `inactive` for everybody, and no reach answer can give a dot. */
    @Test fun aGroupThePersonLeftSaysSoForEveryMemberWithoutDots() {
        val shown = detailOf(member(bob, "inactive", label = "Bob", role = "admin"), member(dave, "inactive"), ownerIsMember = false)
        val reach = GroupReach(2, 2, listOf(GroupReach.Member(bob, true, true, "lan"), GroupReach.Member(dave, false, true, "lan")))
        for (given in listOf(null, reach)) {
            val lines = GroupPagesModel.members(shown, me, given, setOf(bob), mapOf(bob to "Bobby"), texts)
            assertTrue(lines.all { it.dot == null })
            assertEquals("Admin · Not active: you are not a member", lines.single { it.id == bob }.text)
            assertTrue(lines.single { it.id == dave }.text.startsWith("Not active: you are not a member"))
        }
    }

    /** Item 3: the owner's own name for a contact; otherwise the label with the start of the ID; never a label alone. */
    @Test fun memberNamesNeverPassALabelOffAsSomebodyElse() {
        val anna = "e".repeat(64)
        val names = mapOf(bob to "Bob", anna to "Anna")
        val pinned = setOf(bob, anna, carol)
        // A contact named by the owner is shown by that name, also when an admin labelled them otherwise.
        assertEquals("Bob", GroupPagesModel.memberName(member(bob, "routed", label = "Robert"), pinned, names))
        // A contact the owner did not name: the label and the start of the ID.
        assertEquals("Carol · ${SavedMessages.shortId(carol)}", GroupPagesModel.memberName(member(carol, "routed", label = "Carol"), pinned, names))
        // Somebody who is no contact but was labelled like a contact cannot pass as that contact.
        assertEquals("Anna · ${SavedMessages.shortId(dave)}", GroupPagesModel.memberName(member(dave, "no_route", label = "Anna"), pinned, names))
        assertEquals(SavedMessages.shortId(dave), GroupPagesModel.memberName(member(dave, "no_route"), pinned, names))
    }

    /** Item 4: only a pending key change asks for a decision; approved and rejected ones can still be changed. */
    @Test fun onlyAPendingKeyChangeWaitsForTheOwner() {
        fun change(state: String) = GroupsUse.KeyChange(group, carol, dave, "e".repeat(64), state, bob, null, null, false, false)
        assertTrue(GroupPagesModel.keyPending(change("pending")))
        assertFalse(GroupPagesModel.keyPending(change("approved")))
        assertFalse(GroupPagesModel.keyPending(change("rejected")))
    }

    /** E-66: a blocked member who is not a contact is said truthfully, also from the block list after leaving. */
    @Test fun aBlockedMemberWhoIsNotAContactIsHiddenNotStillServed() {
        val shown = detailOf(member(me, "self"), member(bob, "blocked"), member(dave, "blocked"))
        val lines = GroupPagesModel.members(shown, me, null, setOf(bob), emptyMap(), texts, setOf(bob, dave), GroupActionsXmlTexts)
            .associateBy { it.id }
        assertEquals("Blocked by you. They still get your group messages.", lines.getValue(bob).text)
        assertTrue(lines.getValue(dave).text, lines.getValue(dave).text.startsWith("Blocked by you. Their messages are hidden here."))
        val left = detailOf(member(dave, "inactive", role = "admin"), ownerIsMember = false)
        val after = GroupPagesModel.members(left, me, null, emptySet(), emptyMap(), texts, setOf(dave), GroupActionsXmlTexts).single()
        assertTrue(after.text, after.text.contains("Blocked by you. Their messages are hidden here."))
        assertNull(after.dot)
    }
}
