package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test

/** Row text, state names, confirmations and the node's answers as the Groups screens read them. */
class GroupsUseTest {
    @Test fun retainedInvitationExplainsHistoryExitAndConflicts() {
        val preview = JSONObject()
        val row = JSONObject().put("group", group).put("offer", event).put("phase", "ready").put("preview", preview)
        fun read() = GroupsUse.parseInvitations(JSONArray().put(row)).single()
        assertNull(GroupsUse.returnNote(read()))
        for ((exit, text) in listOf("removed" to "You were removed", "left" to "You left")) {
            preview.put("former", exit)
            assertTrue(GroupsUse.returnNote(read())!!.contains("keeps your earlier messages"))
            assertTrue(GroupsUse.reviewMessage(read(), emptyMap()).startsWith(text))
        }
        row.put("phase", "declined")
        preview.put("reason", "group_store_full")
        assertEquals("This phone's copy of the group is full, so it cannot take this invitation.", GroupsUse.phaseText(read()))
        preview.put("reason", "retained_history_conflicts")
        assertFalse(GroupsUse.canAccept(read()))
        assertTrue(GroupsUse.phaseText(read()).contains("forget the group"))
    }

    @Test fun addedBackNoticeUsesTheResolvedGroupStatus() {
        assertFalse(GroupsUse.parseDetail(showJson(), null).addedBack)
        assertTrue(GroupsUse.parseDetail(showJson().put("owner_added_back", true), null).addedBack)
    }

    @Test fun aboutLineFollowsMembershipAndReturnStatus() {
        val show = showJson()
        fun line() = GroupsUse.aboutLine(GroupsUse.parseDetail(show, null))
        assertNull(line())
        show.put("owner_added_back", true)
        assertEquals(R.string.group_detail_added_back, line())
        show.put("owner_is_member", false)
        assertEquals(R.string.group_detail_not_member, line())
        show.put("channel", AppAccessProtocol.CHAT_CHANNEL)
        assertEquals(R.string.group_actions_not_member, line())
    }

    private val group = "1".repeat(64)
    private val me = "a".repeat(64)
    private val bob = "b".repeat(64)
    private val carol = "c".repeat(64)
    private val carolNew = "d".repeat(64)
    private val event = "e".repeat(64)

    private fun capacityJson(places: Int = 3, pending: Int = 1, closed: Int = 0) = JSONObject()
        .put("group_places", JSONObject().put("used", places).put("limit", 16))
        .put("pending_invitations", JSONObject().put("used", pending).put("limit", 8))
        .put("closed_invitations", JSONObject().put("used", closed).put("limit", 8))

    private fun showJson(): JSONObject = JSONObject()
        .put("group", group).put("name", "Chat group").put("channel", "org.example.chat").put("owner_is_member", true)
        .put("members", JSONArray()
            .put(JSONObject().put("member", me).put("role", "admin").put("label", "").put("introduced_by", me)
                .put("exchange", "self"))
            .put(JSONObject().put("member", bob).put("role", "member").put("label", "Bob").put("introduced_by", me)
                .put("exchange", "routed"))
            .put(JSONObject().put("member", carolNew).put("role", "member").put("label", "").put("introduced_by", bob)
                .put("exchange", "key_not_approved")
                .put("key", JSONObject().put("old", carol).put("new", carolNew).put("event", event).put("state", "pending"))))
        .put("counts", JSONObject().put("stored", 5).put("accepted", 5).put("rejected", 0).put("waiting", 2).put("missing", 1))
        .put("key_changes", JSONObject().put("pending", 1).put("approved", 0).put("rejected", 0).put("verified", 0))
        .put("members_without_route", 0)
        .put("capacity", capacityJson())
        .put("reports", JSONArray()
            .put(JSONObject().put("report", "log_gap").put("missing", "f".repeat(64)))
            .put(JSONObject().put("report", "conflict").put("conflict_index", 0))
            .put(JSONObject().put("report", "rejected_event")))

    private fun keyRow(oldBlocked: Boolean = false, newBlocked: Boolean = false, state: String = "pending") = JSONObject()
        .put("group", group).put("old", carol).put("new", carolNew).put("event", event).put("state", state)
        .put("current", true).put("introduced_by", bob).put("verification_code", "11111 22222 33333 44444 55555 66666")
        .put("old_verification_code", "66666 55555 44444 33333 22222 11111")
        .put("old_blocked", oldBlocked).put("new_blocked", newBlocked)

    @Test fun theCapacityLineShowsPlacesPendingAndClosedInvitationsAgainstTheirLimits() {
        val capacity = GroupsUse.parseCapacity(capacityJson(5, 2, 8))!!
        assertEquals("Group places used: 5 of 16 · Pending invitations: 2 of 8 · Closed invitations: 8 of 8",
            GroupsUse.capacityLine(capacity))
        // Older files can put a node above the limit: the real number is shown and said to be over.
        assertEquals("Group places used: 18 of 16 (over the limit) · Pending invitations: 0 of 8 · Closed invitations: 0 of 8",
            GroupsUse.capacityLine(GroupsUse.parseCapacity(capacityJson(18, 0, 0))!!))
        assertNull(GroupsUse.parseCapacity(null))
        assertNull(GroupsUse.parseCapacity(JSONObject().put("group_places", JSONObject().put("used", 1).put("limit", 16))))
    }

    @Test fun theListRowsComeFromTheListWithTheirSignedNamesAndCounts() {
        val named = JSONObject().put("group", group).put("name", "Chat group").put("owner_is_member", true)
            .put("key_changes_pending", 1).put("missing", 1)
        val unnamed = JSONObject().put("group", bob).put("name", JSONObject.NULL).put("owner_is_member", false)
            .put("key_changes_pending", 0).put("missing", 0)
        val overview = GroupsUse.parseOverview(JSONObject()
            .put("capacity", capacityJson())
            .put("groups", JSONArray().put(unnamed).put(named))
            .put("invitations", JSONArray()))
        // Named groups first; a row without a name is listed last and says so.
        assertEquals(listOf("Chat group", null), overview.groups.map { it.name })
        assertEquals(1, overview.groups[0].keyChangesPending)
        assertEquals(1, overview.groups[0].missing)
        assertEquals("Chat group\nID 111111111111… · You are a member\n1 key change needs your decision",
            GroupsUse.describeGroup(overview.groups[0]))
        assertEquals("Group (name not available)\nID bbbbbbbbbbbb… · You are not a member",
            GroupsUse.describeGroup(overview.groups[1]))
        assertEquals("Chat group\nID 111111111111… · You are a member\n2 key changes need your decision",
            GroupsUse.describeGroup(overview.groups[0].copy(keyChangesPending = 2)))
        assertEquals("Group places used: 3 of 16 · Pending invitations: 1 of 8 · Closed invitations: 0 of 8",
            GroupsUse.capacityLine(overview.capacity!!))
    }

    @Test fun theRefusedOfferCountIsReadWhenReportedAndShowsNoSender() {
        val counted = GroupsUse.parseOverview(JSONObject().put("groups", JSONArray()).put("refused", 2))
        assertEquals(2, counted.refusedOffers)
        assertNull(GroupsUse.parseOverview(JSONObject().put("groups", JSONArray())).refusedOffers)
        assertEquals("0 offers have been refused automatically since the network started",
            GroupsUse.refusedOffersLine(0))
        assertEquals("1 offer has been refused automatically since the network started",
            GroupsUse.refusedOffersLine(1))
        assertEquals("2 offers have been refused automatically since the network started",
            GroupsUse.refusedOffersLine(2))
    }

    @Test fun groupNamesFromOtherPeopleAreShownAsCleanPlainText() {
        val hostile = "Fake‮\nname\u0007" + "x".repeat(200)
        val row = GroupsUse.parseOverview(JSONObject().put("groups", JSONArray().put(
            JSONObject().put("group", group).put("name", hostile).put("owner_is_member", true)
                .put("key_changes_pending", 1).put("missing", 3)))).groups.single()
        assertEquals(3, row.missing)
        val name = row.name!!
        assertFalse(name.contains('\n') || name.contains('‮') || name.contains('\u0007'))
        assertTrue(name.length <= GroupsUse.NAME_CAP + 1)
        assertEquals(1, GroupsUse.describeGroup(row).lines().filter { it.startsWith("Fake") }.size)
    }

    /** E-74: every invitation this device sent that still waits is listed, with its offer; closed ones and received ones are not. */
    @Test fun everyOutstandingInviteIsListedInGroupDetails() {
        val history = JSONArray().put(JSONObject().put("offer", "o0").put("outbound", true).put("phase", "published"))
            .put(JSONObject().put("offer", "o1").put("outbound", false).put("phase", "joined"))
        val show = showJson().put("invitations", history)
        assertEquals(emptyList<GroupsUse.PendingInvite>(), GroupsUse.parseDetail(show, null).pendingInvites)
        val first = JSONObject().put("offer", "o2").put("outbound", true).put("phase", "outbound")
        history.put(first)
        assertEquals(listOf(GroupsUse.PendingInvite("o2", "outbound")), GroupsUse.parseDetail(show, null).pendingInvites)
        val second = JSONObject().put("offer", "o3").put("outbound", true).put("phase", "delivered")
        history.put(second).put(JSONObject().put("offer", "o4").put("outbound", false).put("phase", "ready"))
        assertEquals(listOf(GroupsUse.PendingInvite("o2", "outbound"), GroupsUse.PendingInvite("o3", "delivered")),
            GroupsUse.parseDetail(show, null).pendingInvites)
        first.put("phase", "declined")
        second.put("phase", "expired")
        assertEquals(emptyList<GroupsUse.PendingInvite>(), GroupsUse.parseDetail(show, null).pendingInvites)
        assertEquals("an older answer without the list", emptyList<GroupsUse.PendingInvite>(),
            GroupsUse.parseDetail(showJson(), null).pendingInvites)
    }

    @Test fun theDetailReadsMembersGapsAndKeyChangesAndSaysZeroGapsProveNothing() {
        val detail = GroupsUse.parseDetail(showJson(), JSONArray().put(keyRow()))
        assertEquals("Chat group", detail.name)
        assertEquals("org.example.chat", detail.channel)
        assertEquals(3, detail.members.size)
        assertEquals(1, detail.missing)
        assertEquals(2, detail.waiting)
        assertEquals(1, detail.conflicts)
        assertEquals(1, detail.rejected)
        assertEquals(
            "Known log gaps: 1. The log refers to 1 event it does not hold. Another member may supply them.\n" +
                "2 events wait for a missing earlier event.\n1 conflict row in the log.\n1 rejected event in the log.",
            GroupsUse.gapsText(detail))
        val clean = GroupsUse.parseDetail(showJson().put("counts", JSONObject().put("missing", 0).put("waiting", 0)), null)
        assertEquals("Known log gaps: 0. Zero known gaps does not prove the history is complete.",
            GroupsUse.gapsText(clean.copy(conflicts = 0, rejected = 0)))
        assertEquals(1, detail.keyChanges.size)
        assertEquals(3, detail.capacity!!.places.used)
        assertEquals(1, detail.capacity!!.pendingInvitations.used)
    }

    @Test fun aMemberRowShowsRoleExchangeStateWhoIntroducedThemAndWhetherTheyAreAContact() {
        val detail = GroupsUse.parseDetail(showJson(), null)
        val names = mapOf(bob to "Bobby")
        fun text(index: Int, pinned: Set<String> = emptySet()) =
            GroupsUse.describeMember(detail.members[index], detail.members, pinned, names)
        assertEquals("aaaaaaaaaaaa… · admin\nThis device", text(0))
        // Bob has a label in the group; he is a pinned contact here.
        assertEquals("Bob · bbbbbbbbbbbb… · member\nA route is set\nPinned contact", text(1, setOf(bob)))
        assertEquals("Bob · bbbbbbbbbbbb… · member\nA route is set\nGroup member, not a contact · Introduced by aaaaaaaaaaaa…", text(1))
        // The replacement waits for the owner; it was introduced by Bob, the member with a label.
        assertEquals(
            "dddddddddddd… · member\nWaiting for your decision on their new key\n" +
                "Group member, not a contact · Introduced by Bob\nKey change: pending: needs your decision",
            text(2))
    }

    @Test fun everyExchangeStateTheNodeReportsHasPlainWording() {
        val states = listOf("self", "blocked", "key_not_approved", "routed", "no_route", "needs_protected_links", "inactive")
        val texts = states.map { GroupsUse.exchangeText(it) }
        assertEquals(states.size, texts.toSet().size)
        assertTrue(texts.none { it.contains('_') })
        assertEquals("Exchange state: something_new", GroupsUse.exchangeText("something_new"))
        assertEquals("Exchange state not reported", GroupsUse.exchangeText(null))
        assertEquals("verified: you pinned this exact identity", GroupsUse.keyStateText("verified"))
        assertEquals("approved by you for this group", GroupsUse.keyStateText("approved"))
        assertEquals("rejected by you", GroupsUse.keyStateText("rejected"))
        assertNull(GroupsUse.keyStateText(null))
    }

    @Test fun aKeyChangeShowsBothCodesAndWhoProposedItAndTheDecisionNamesItsLimits() {
        val change = GroupsUse.parseDetail(showJson(), JSONArray().put(keyRow())).keyChanges.single()
        val members = GroupsUse.parseDetail(showJson(), null).members
        assertEquals(
            "Key change: cccccccccccc… → dddddddddddd…\nState: pending: needs your decision\nIntroduced by Bob\n" +
                "Verification code of the new identity: 11111 22222 33333 44444 55555 66666\n" +
                "Verification code of the old identity: 66666 55555 44444 33333 22222 11111\nTap to approve or reject",
            GroupsUse.describeKeyChange(change, members, emptyMap()))
        val message = GroupsUse.decisionMessage(change)
        assertTrue(message.contains("this exact change in this group only"))
        assertTrue(message.contains("no contact, no other group and no block"))
        assertTrue(message.contains("not asked again"))
        assertFalse(message.contains("blocked the old"))
    }

    @Test fun rowsThatAreNoLongerCurrentAreHistoryAndAreNotOfferedForADecision() {
        val old = keyRow(state = "rejected").put("current", false)
        assertTrue(GroupsUse.parseDetail(showJson(), JSONArray().put(old)).keyChanges.isEmpty())
    }

    @Test fun aBlockedOldIdentityIsShownAndTheNewOneCanBeBlockedAsASeparateAction() {
        fun change(oldBlocked: Boolean, newBlocked: Boolean) =
            GroupsUse.parseDetail(showJson(), JSONArray().put(keyRow(oldBlocked, newBlocked))).keyChanges.single()
        val members = GroupsUse.parseDetail(showJson(), null).members
        val plain = change(false, false)
        assertFalse(GroupsUse.canBlockNew(plain))
        val oldBlocked = change(true, false)
        assertTrue(GroupsUse.canBlockNew(oldBlocked))
        assertTrue(GroupsUse.describeKeyChange(oldBlocked, members, emptyMap()).contains("You blocked the old identity."))
        assertTrue(GroupsUse.decisionMessage(oldBlocked)
            .contains("Approving or rejecting does not block the new one. You can block it separately."))
        // Once the new one is blocked too, the offer goes away and the row says so.
        val both = change(true, true)
        assertFalse(GroupsUse.canBlockNew(both))
        assertTrue(GroupsUse.describeKeyChange(both, members, emptyMap()).contains("You blocked the new identity."))
        // A blocked new identity alone offers nothing: only a blocked predecessor asks (D-24 item 4).
        assertFalse(GroupsUse.canBlockNew(change(false, true)))
        assertTrue(GroupsUse.blockNewMessage(oldBlocked).contains("separate from your decision"))
    }

    @Test fun forgettingAGroupSaysThereIsNoUndo() {
        val message = GroupsUse.forgetMessage("Chat group")
        assertTrue(message.contains("There is no undo."))
        assertTrue(message.contains("Chat group"))
        assertTrue(GroupsUse.forgetMessage(null).contains("There is no undo."))
    }

    private fun invitationJson(phase: String = "ready", outbound: Boolean = false, preview: Any? = JSONObject()
        .put("name", "Chat group").put("channel", "org.example.chat").put("members", JSONArray().put(me).put(bob))) =
        JSONObject().put("group", group).put("offer", "00000000-0000-4000-8000-000000000001").put("peer", "9".repeat(128))
            .put("inviter_id", bob).put("inviter_code", "12345 12345 12345 12345 12345 12345")
            .put("add_event_id", event)
            .put("outbound", outbound).put("phase", phase).put("expires_ms", 1_800_000_000_000L)
            .put("preview", preview ?: JSONObject.NULL)

    @Test fun anInvitationReadsTheProofPreviewAndAddEventIdOnlyWhenPresent() {
        val ready = GroupsUse.parseInvitations(JSONArray().put(invitationJson())).single()
        assertEquals("Chat group", ready.name)
        assertEquals(event, ready.addEventId)
        assertEquals(listOf(me, bob), ready.members)
        val collecting = GroupsUse.parseInvitations(JSONArray().put(invitationJson("collecting", preview = null))).single()
        assertNull(collecting.name)
        assertEquals(emptyList<String>(), collecting.members)
        assertTrue(GroupsUse.describeInvitation(collecting, emptyMap(), 1_790_000_000_000L).startsWith("Group 111111111111…"))
        // An older node sends no add_event_id: the row still parses and the review leaves the line out.
        val old = invitationJson().apply { remove("add_event_id") }
        val oldRow = GroupsUse.parseInvitations(JSONArray().put(old)).single()
        assertNull(oldRow.addEventId)
        assertFalse(GroupsUse.reviewMessage(oldRow, emptyMap()).contains("Add event ID"))
    }

    @Test fun invitationRowsSayStateInviterAndExpiryInPlainWords() {
        val names = mapOf(bob to "Bobby")
        val now = 1_799_000_000_000L
        val ready = GroupsUse.parseInvitations(JSONArray().put(invitationJson())).single()
        assertEquals(
            "Chat group\nReady: waiting for your decision\nFrom Bobby · bbbbbbbbbbbb…\n" +
                "expires in 11 days (2027-01-15 08:00 UTC)\nTap to review",
            GroupsUse.describeInvitation(ready, names, now))
        val phases = mapOf(
            "collecting" to "Collecting the proof from the inviter",
            "accepted" to "You accepted: waiting for the inviter to confirm",
            "declined" to "Declined",
            "needs_admin" to "Declined, but you are still listed: another admin must remove you",
            "stale" to "Out of date: ask the inviter for a new invitation",
            "expired" to "Expired",
            "joined" to "Joined",
        )
        for ((phase, text) in phases) {
            val row = GroupsUse.parseInvitations(JSONArray().put(invitationJson(phase))).single()
            assertEquals(phase, text, GroupsUse.phaseText(row))
        }
        // The node's other phases are not turned into guesses.
        val odd = GroupsUse.parseInvitations(JSONArray().put(invitationJson("brand_new"))).single()
        assertEquals("State: brand_new", GroupsUse.phaseText(odd))
        // A row for a device nobody can name is still shown.
        val unknown = GroupsUse.parseInvitations(JSONArray().put(invitationJson().apply { remove("inviter_id") })).single()
        assertTrue(GroupsUse.describeInvitation(unknown, names, now).contains("From an unknown device"))
    }

    @Test fun expiryIsRelativeWithASetClockAndExactWithoutOne() {
        val expires = 1_800_000_000_000L
        assertEquals("expires in 3 days (2027-01-15 08:00 UTC)", GroupsUse.expiryText(expires, expires - 3 * 86_400_000L - 5))
        assertEquals("expires in 47 h 59 min (2027-01-15 08:00 UTC)", GroupsUse.expiryText(expires, expires - 2 * 86_400_000L + 60_000L))
        assertEquals("expires in 5 min (2027-01-15 08:00 UTC)", GroupsUse.expiryText(expires, expires - 5 * 60_000L))
        assertEquals("expires in 1 min (2027-01-15 08:00 UTC)", GroupsUse.expiryText(expires, expires - 10_000L))
        assertEquals("expired 2027-01-15 08:00 UTC", GroupsUse.expiryText(expires, expires))
        assertEquals("expires 2027-01-15 08:00 UTC (this device's clock is not set)", GroupsUse.expiryText(expires, 5_000L))
    }

    @Test fun acceptSendsTheDisplayedAddEventId() {
        val ready = GroupsUse.parseInvitations(JSONArray().put(invitationJson())).single()
        val accept = GroupsUse.decisionPayload("group_invite_accept", ready)
        assertEquals(group, accept.getString("group"))
        assertEquals(ready.offer, accept.getString("offer"))
        assertEquals(event, accept.getString("add_event_id"))
        val decline = GroupsUse.decisionPayload("group_invite_decline", ready)
        assertFalse(decline.has("add_event_id"))
        // An older node row has no add_event_id, so Accept sends none and keeps the old behaviour.
        val old = GroupsUse.parseInvitations(JSONArray().put(invitationJson().apply { remove("add_event_id") })).single()
        assertFalse(GroupsUse.decisionPayload("group_invite_accept", old).has("add_event_id"))
    }

    @Test fun onlyAnIncomingOfferThatIsReadyCanBeAcceptedAndOpenOnesCanBeDeclined() {
        fun row(phase: String, outbound: Boolean = false) = GroupsUse.parseInvitations(JSONArray().put(invitationJson(phase, outbound))).single()
        assertTrue(GroupsUse.canAccept(row("ready")))
        for (phase in listOf("collecting", "accepted", "declined", "needs_admin", "stale", "expired", "joined")) {
            assertFalse(phase, GroupsUse.canAccept(row(phase)))
        }
        for (phase in listOf("collecting", "ready", "accepted")) assertTrue(phase, GroupsUse.canDecline(row(phase)))
        for (phase in listOf("declined", "needs_admin", "stale", "expired", "joined")) assertFalse(phase, GroupsUse.canDecline(row(phase)))
        // Sending invitations is for apps and the desktop: nothing outgoing can be decided here.
        for (phase in listOf("outbound", "delivered", "published", "ready")) assertFalse(phase, GroupsUse.canDecide(row(phase, outbound = true)))
        assertEquals("Sent by this device: Declined", GroupsUse.phaseText(row("declined", outbound = true)))
    }

    @Test fun theReviewNamesTheGroupInviterAddAndMembersBeforeConfirming() {
        val ready = GroupsUse.parseInvitations(JSONArray().put(invitationJson())).single()
        val message = GroupsUse.reviewMessage(ready, mapOf(bob to "Bobby"))
        assertTrue(message.contains("Group: Chat group"))
        assertTrue(message.contains("App channel: org.example.chat"))
        assertTrue(message.contains("Invited by: Bobby · bbbbbbbbbbbb…"))
        assertTrue(message.contains("Add event ID: $event"))
        assertTrue(message.contains("Verification code of the inviter: 12345 12345 12345 12345 12345 12345"))
        assertTrue(message.contains("Bobby · bbbbbbbbbbbb… adds this device to the group"))
        assertTrue(message.contains("Members as of the proof (2): aaaaaaaaaaaa…, bbbbbbbbbbbb…"))
        assertTrue(message.contains("This device joins after the inviter confirms the add"))
        assertTrue(message.contains("a signed leave is sent"))
    }
}
