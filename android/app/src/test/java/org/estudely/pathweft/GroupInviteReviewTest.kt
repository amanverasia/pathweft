package org.estudely.pathweft

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * E-143 (c) and E-141: the open review window follows the invitation's phase, acts only on the invitation shown, and
 * shows ordinary people the plain invitation first with today's full technical text behind Details.
 */
class GroupInviteReviewTest {
    private val group = "1".repeat(64)
    private val me = "a".repeat(64)
    private val sam = "b".repeat(64)
    private val alex = "c".repeat(64)
    private val unknown1 = "d".repeat(64)
    private val unknown2 = "e".repeat(64)
    private val event = "e".repeat(64)
    private val names = mapOf(sam to "Sam", alex to "Alex")

    private fun invitation(
        phase: String,
        offer: String = "offer-1",
        channel: String? = AppAccessProtocol.CHAT_CHANNEL,
        outbound: Boolean = false,
        preview: Boolean = true,
        reason: String? = null,
        name: String? = "Table night",
        members: List<String> = listOf(me, sam),
    ) = GroupsUse.Invitation(
        group = group, offer = offer, peerKey = "peer", inviterId = sam, inviterCode = "12345",
        addEventId = if (preview) event else null, outbound = outbound, phase = phase,
        expiresMs = 1_800_000_000_000L, name = if (preview) name else null,
        channel = if (preview) channel else null, members = if (preview) members else emptyList(),
        reason = reason,
    )

    @Test fun whileCollectingItSaysSoAndOffersOnlyBackAndDecline() {
        val plan = GroupInviteReview.plan(invitation("collecting", preview = false), names, ownId = me)
        assertEquals(GroupInviteReview.COLLECTING, plan.sentence)
        assertEquals(GroupInviteReview.COLLECTING, plan.message)
        assertNull(plan.name)
        assertNull(plan.details)
        assertFalse(plan.canAccept)
        assertTrue(plan.canDecline)
    }

    @Test fun readyShowsThePlainInvitationFirstAndTheFullDetailsBehindDetails() {
        val ready = invitation("ready", channel = "org.estudely.pathweft.mini",
            members = listOf(me, sam, unknown1))
        val plan = GroupInviteReview.plan(ready, names, appLabel = "Pathweft Mini", ownId = me)
        assertEquals("Invitation", GroupInviteReview.TITLE)
        assertEquals("Table night", plan.name)
        assertEquals("Sam invites you", plan.invites)
        assertEquals("For the app Pathweft Mini", plan.app)
        assertEquals("2 people are in this group: Sam, and 1 person you don't know", plan.members)
        assertEquals(GroupInviteReview.JOIN_SENTENCE, plan.sentence)
        assertFalse(plan.sentence.contains("see your name"))
        assertEquals(GroupsUse.reviewMessage(ready, names, "Pathweft Mini"), plan.details)
        val details = plan.details.orEmpty()
        assertTrue(details, details.contains("Group: Table night"))
        assertTrue(details, details.contains("App: Pathweft Mini (org.estudely.pathweft.mini)"))
        assertTrue(details, details.contains("Group ID: ${SavedMessages.shortId(group)}"))
        assertTrue(details, details.contains("Add event ID: $event"))
        assertTrue(details, details.contains("Invited by: Sam · ${SavedMessages.shortId(sam)}"))
        assertTrue(details, details.contains("Verification code of the inviter: 12345"))
        assertTrue(details, details.contains("Members as of the proof (3)"))
        // Everything technical stays behind Details, not in the plain text.
        assertFalse(plan.message, plan.message.contains("Add event ID"))
        assertFalse(plan.message, plan.message.contains("Verification code"))
        assertFalse(plan.message, plan.message.contains("Group ID"))
        assertTrue(plan.canAccept)
        assertTrue(plan.canDecline)
        assertTrue(plan.hasDetails)
    }

    @Test fun ownGroupHasNoAppLine() {
        val plan = GroupInviteReview.plan(invitation("ready"), names, appLabel = "Pathweft", ownId = me)
        assertNull(plan.app)
        assertTrue(plan.details.orEmpty().contains("App channel: ${AppAccessProtocol.CHAT_CHANNEL}"))
        assertFalse(plan.message.contains("For the app"))
    }

    @Test fun anotherAppUsesTheSystemLabelElseThePackageName() {
        val app = invitation("ready", channel = "org.example.table")
        assertEquals("For the app Table",
            GroupInviteReview.plan(app, names, appLabel = "Table", ownId = me).app)
        assertEquals("For the app org.example.table",
            GroupInviteReview.plan(app, names, appLabel = null, ownId = me).app)
        assertEquals("For the app org.example.table",
            GroupInviteReview.plan(app, names, appLabel = "   ", ownId = me).app)
    }

    @Test fun aContactUsesTheSavedNameAndAStrangerTheClaimedName() {
        val contact = GroupInviteReview.plan(invitation("ready"), names, ownId = me)
        assertEquals("Sam invites you", contact.invites)

        val stranger = GroupInviteReview.plan(invitation("ready"), emptyMap(), ownId = me, claimedName = "Maya")
        assertEquals("Maya invites you (not in your contacts)", stranger.invites)

        val noName = GroupInviteReview.plan(invitation("ready"), emptyMap(), ownId = me)
        assertEquals("Someone not in your contacts invites you", noName.invites)

        // A saved contact name is the app's own; a claim never replaces it.
        val savedWins = GroupInviteReview.plan(invitation("ready"), names, ownId = me, claimedName = "Someone")
        assertEquals("Sam invites you", savedWins.invites)
    }

    @Test fun memberLineLeavesThisPhoneOutAndCountsUnknownPeopleAfterSavedNames() {
        fun line(members: List<String>, known: Map<String, String> = names) =
            GroupInviteReview.plan(invitation("ready", members = members), known, ownId = me).members

        assertEquals("1 person is in this group: Sam", line(listOf(me, sam)))
        assertEquals("2 people are in this group: Sam and Alex", line(listOf(me, sam, alex)))
        assertEquals("3 people are in this group: Sam, and 2 people you don't know",
            line(listOf(me, sam, unknown1, unknown2)))
        assertEquals("3 people are in this group: Sam, Alex, and 1 person you don't know",
            line(listOf(me, sam, alex, unknown1)))
        assertEquals("1 person is in this group: 1 person you don't know", line(listOf(me, unknown1)))
        assertEquals("No one else is in this group.", line(listOf(me)))
        assertEquals("The people in this group are not known yet.", line(emptyList()))
    }

    @Test fun everyClosedPhaseHasOnePlainSentenceAndOnlyBack() {
        val plain = mapOf(
            "declined" to "You declined this invitation.",
            "needs_admin" to "You declined, but you are still listed in this group, so someone who manages it has to remove you.",
            "stale" to "This invitation is out of date, so ask the inviter for a new one.",
            "expired" to "This invitation has expired.",
            "joined" to "You have joined this group.",
        )
        for ((phase, sentence) in plain) {
            val plan = GroupInviteReview.plan(invitation(phase), names, ownId = me)
            assertEquals(phase, sentence, plan.sentence)
            assertNull(phase, plan.details)
            assertNull(phase, plan.name)
            assertFalse(phase, plan.canAccept)
            assertFalse(phase, plan.canDecline)
        }
        val gone = GroupInviteReview.plan(null, names, ownId = me)
        assertEquals(GroupInviteReview.GONE, gone.message)
        assertEquals(gone.message, gone.sentence)
        assertNull(gone.details)
        assertFalse(gone.canAccept)
        assertFalse(gone.canDecline)
    }

    @Test fun acceptedKeepsDeclineAndShowsThePlainSentenceWithDetailsAvailable() {
        val plan = GroupInviteReview.plan(invitation("accepted", members = listOf(me, sam, unknown1)),
            names, ownId = me)
        assertEquals("You accepted, and this phone joins after the person who invited you confirms.", plan.sentence)
        assertEquals("Table night", plan.name)
        assertEquals("Sam invites you", plan.invites)
        assertEquals("2 people are in this group: Sam, and 1 person you don't know", plan.members)
        assertTrue(plan.hasDetails)
        assertTrue(plan.details.orEmpty().contains("Add event ID: $event"))
        assertFalse(plan.canAccept)
        assertTrue(plan.canDecline)
    }

    @Test fun outboundAndUnknownPhasesArePlainAndNotDecidableHere() {
        val outbound = mapOf(
            "outbound" to "This invitation is saved on this phone and is waiting to reach the contact.",
            "delivered" to "This invitation was sent and is waiting for an answer.",
            "published" to "This invitation was sent, and the inviter published the add.",
            "something-else" to "Pathweft does not know what state this invitation is in.",
        )
        for ((phase, sentence) in outbound) {
            val plan = GroupInviteReview.plan(invitation(phase, outbound = true), names, ownId = me)
            assertEquals(phase, sentence, plan.sentence)
            assertNull(phase, plan.details)
            assertFalse(phase, plan.canAccept)
            assertFalse(phase, plan.canDecline)
        }
    }

    @Test fun reasonsReplaceThePhaseSentenceInPlainWords() {
        assertEquals("This phone's copy of the group is full, so it cannot take this invitation.",
            GroupInviteReview.plan(invitation("declined", reason = "group_store_full"), names, ownId = me).sentence)
        assertEquals("You are already a member of this group.",
            GroupInviteReview.plan(invitation("stale", reason = "already_member"), names, ownId = me).sentence)
        assertEquals("This phone has different history for this group, so ask for a new invitation after removing the group from this phone.",
            GroupInviteReview.plan(invitation("declined", reason = "retained_history_conflicts"), names, ownId = me).sentence)
    }

    @Test fun theSameOpenWindowFollowsTheSameInvitationAndAnotherOfferIsNeverShown() {
        val collecting = invitation("collecting", preview = false)
        val ready = invitation("ready")
        assertEquals(GroupInviteReview.key(collecting), GroupInviteReview.key(ready))
        assertNotEquals(GroupInviteReview.key(invitation("collecting", offer = "offer-1")),
            GroupInviteReview.key(invitation("ready", offer = "offer-2")))
        assertNotEquals(GroupInviteReview.key(invitation("ready", offer = "offer-1")),
            GroupInviteReview.key(invitation("ready", offer = "offer-1").copy(group = "2".repeat(64))))
    }

    @Test fun longAndNastyNamesAreCleanedAndStayReadable() {
        val nasty = "  Table\u202E night\u200F\u2066\n" + "x".repeat(80)
        val longInviter = "S\u202Eam\n" + "y".repeat(80)
        val longMember = "Al\u202Eex\r\n" + "z".repeat(80)
        val nastyPlan = GroupInviteReview.plan(
            invitation("ready", name = nasty, members = listOf(me, sam, alex)),
            mapOf(sam to longInviter, alex to longMember),
            appLabel = "Path\u202Eweft\n" + "w".repeat(80),
            ownId = me,
        )
        for (value in listOfNotNull(nastyPlan.name, nastyPlan.invites, nastyPlan.members, nastyPlan.app)) {
            assertFalse(value, value.contains('\n'))
            assertFalse(value, value.contains('\r'))
            assertFalse(value, value.contains('\u202E'))
            assertFalse(value, value.contains('\u200F'))
            assertFalse(value, value.contains('\u2066'))
        }
        assertTrue(nastyPlan.name.orEmpty(), nastyPlan.name.orEmpty().startsWith("Table night"))
        assertTrue(nastyPlan.name.orEmpty(), nastyPlan.name.orEmpty().endsWith("…"))
        assertTrue(nastyPlan.name.orEmpty().codePointCount(0, nastyPlan.name.orEmpty().length) <= GroupsUse.NAME_CAP + 1)
        // A cap must never split a surrogate pair in half.
        val emoji = GroupInviteReview.plan(invitation("ready", name = "\uD83D\uDE00".repeat(70)), names, ownId = me).name.orEmpty()
        var index = 0
        while (index < emoji.length) {
            val code = emoji.codePointAt(index)
            assertTrue(Character.isValidCodePoint(code))
            index += Character.charCount(code)
        }
        assertTrue(emoji.endsWith("…"))
    }
}
