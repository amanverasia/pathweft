package org.estudely.pathweft

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.w3c.dom.Element
import java.io.File
import java.time.Instant
import java.time.ZoneId
import java.util.Locale
import javax.xml.parsers.DocumentBuilderFactory

/** The texts the Chats place really shows: read from `res/values/chats.xml`, so a change there is seen here. */
internal object ChatsXmlTexts : ChatsTexts {
    private val strings = HashMap<String, String>()
    private val plurals = HashMap<String, Map<String, String>>()

    init {
        val root = DocumentBuilderFactory.newInstance().newDocumentBuilder().parse(File("src/main/res/values/chats.xml")).documentElement
        for (index in 0 until root.childNodes.length) {
            val node = root.childNodes.item(index) as? Element ?: continue
            when (node.tagName) {
                "string" -> strings[node.getAttribute("name")] = node.textContent
                "plurals" -> plurals[node.getAttribute("name")] = (0 until node.childNodes.length)
                    .mapNotNull { node.childNodes.item(it) as? Element }.associate { it.getAttribute("quantity") to it.textContent }
            }
        }
    }

    fun has(name: String) = name in strings || name in plurals
    fun names(): Set<String> = strings.keys + plurals.keys

    override fun text(id: ChatsMsg, vararg args: Any): String = String.format(Locale.ENGLISH, strings.getValue("chats_" + id.name.lowercase()), *args)
    override fun plural(id: ChatsPlural, count: Int, vararg args: Any): String =
        String.format(Locale.ENGLISH, plurals.getValue("chats_" + id.name.lowercase()).getValue(if (count == 1) "one" else "other"), *args)
}

class ChatsModelTest {
    private val zone = ZoneId.of("UTC")
    private fun ms(text: String) = Instant.parse(text).toEpochMilli()
    /** Wednesday 16 December 2026, 12:32. */
    private val now = ms("2026-12-16T12:32:00Z")
    private val times = NetworkTimes(zone, Locale.ENGLISH, is24Hour = true)

    private fun id(n: Int) = "%064x".format(n)
    private val anna = id(1)
    private val ravi = id(2)
    private val meera = id(3)
    private val jonas = id(4)
    private val lake = id(9)
    private val names = mapOf(anna to "Anna", ravi to "Ravi", meera to "Meera", jonas to "Jonas")

    private fun row(id: String, preview: String, at: String, unread: Int = 0, group: Boolean = false, name: String? = null,
                    mine: Boolean = false, state: String? = null, left: Boolean = false, confirmed: Boolean = false,
                    author: String? = null, gaveUp: Boolean = false, muted: Boolean = false) =
        ChatInbox.Row(ChatKey(id, group), name, preview, ms(at), unread, mine, state, left, confirmed, author, gaveUp,
            muted = muted)

    /** The scene of the approved picture (mine/chats-light.png). */
    private val scene = listOf(
        row(anna, "You: And the matches.", "2026-12-16T12:32:00Z", mine = true, state = "in_flight"),
        row(lake, "We start walking at nine.", "2026-12-16T12:20:00Z", unread = 2, group = true, name = "Lake trip", author = ravi),
        row(ravi, "Thanks for the photos!", "2026-12-16T11:48:00Z"),
        row(jonas, "You: Can you bring the tent?", "2026-12-16T10:15:00Z", mine = true, state = "queued"),
        row(meera, "See you at the bridge.", "2026-12-16T09:38:00Z"),
    )
    private val reachable = mapOf(anna to true, ravi to true, meera to false, jonas to false)
    private val lakeReach = GroupReach(3, 2, listOf(GroupReach.Member(ravi, true, true, "bluetooth"),
        GroupReach.Member(anna, true, true, "bluetooth"), GroupReach.Member(meera, true, false, null)))

    private fun snapshot(rows: List<ChatInbox.Row> = scene, contacts: List<String> = listOf(anna, ravi, meera, jonas),
                         invitations: Int = 0, incomplete: Boolean = false) = ChatInbox.Snapshot(rows, contacts, invitations, incomplete)

    private fun input(snapshot: ChatInbox.Snapshot?, running: Boolean = true, failed: Boolean = false,
                      people: Map<String, Boolean>? = reachable, reach: Map<String, GroupReach> = mapOf(lake to lakeReach),
                      contacts: List<String>? = null, alertsOff: Boolean = false, times: NetworkTimes = this.times) =
        ChatsInput(running, snapshot, failed, names, people, reach, contacts, alertsOff, now, times)

    private fun screen(input: ChatsInput) = ChatsModel.build(input, ChatsXmlTexts)
    private fun ChatsScreen.chats() = items.filterIsInstance<ChatsItem.Chat>()
    private fun ChatsScreen.chat(id: String) = chats().single { it.chat.id == id }
    private fun ChatsScreen.notes() = items.filterIsInstance<ChatsItem.Note>()

    // The picture.

    @Test fun theApprovedPictureRowByRow() {
        val shown = screen(input(snapshot()))
        assertEquals(listOf("Anna", "Lake trip", "Ravi", "Jonas", "Meera"), shown.chats().map { it.name })
        val anna = shown.chat(anna)
        assertEquals(Dots.Person(true), anna.dots)
        assertEquals("You: And the matches.", anna.preview)
        assertEquals("12:32", anna.time)
        assertEquals("On its way", anna.state)
        assertEquals(Ink.LIVE, anna.stateInk)
        assertNull(anna.unread)
        assertFalse(anna.fresh)
        val lake = shown.chat(lake)
        assertEquals(Dots.Members(2, 3), lake.dots)
        assertEquals("Ravi: We start walking at nine.", lake.preview)
        assertEquals("2", lake.unread)
        assertTrue(lake.fresh)
        assertNull(lake.state)
        assertEquals("12:20", lake.time)
        val ravi = shown.chat(ravi)
        assertEquals(Dots.Person(true), ravi.dots)
        assertNull(ravi.state)
        val jonas = shown.chat(jonas)
        assertEquals(Dots.Person(false), jonas.dots)
        assertEquals("Waiting", jonas.state)
        assertEquals(Ink.WAIT, jonas.stateInk)
        assertEquals("9:38", shown.chat(meera).time)
        assertEquals(Dots.Person(false), shown.chat(meera).dots)
        assertEquals(2, shown.unread)
        // Below the list: "New group" and "Join a group"; nothing else is needed for this scene.
        assertEquals(ChatsItem.Actions("actions"), shown.items.last())
        assertTrue(shown.notes().isEmpty())
    }

    @Test fun everyRowIsOneSpokenThingWithItsDotsInWords() {
        val shown = screen(input(snapshot()))
        assertEquals("Anna, in reach. You: And the matches. 12:32, on its way.", shown.chat(anna).description)
        assertEquals("Lake trip, group, 2 of 3 members in reach. Ravi: We start walking at nine. 12:20. 2 unread.",
            shown.chat(lake).description)
        assertEquals("Jonas, no path right now. You: Can you bring the tent? 10:15, waiting.", shown.chat(jonas).description)
        assertEquals("Ravi, in reach. Thanks for the photos! 11:48.", shown.chat(ravi).description)
    }

    // Off, reading, failures, empty.

    @Test fun withTheNetworkOffThereIsOnlyTheWayToTurnItOn() {
        val shown = screen(input(snapshot(), running = false))
        assertEquals(listOf(ChatsItem.Note("off", "Pathweft is off. Your chats show here when it is on.", "Open Network",
            ChatAction.OPEN_NETWORK)), shown.items)
        assertEquals(0, shown.unread)
    }

    @Test fun anAnswerThatArrivesAfterTheNetworkStoppedIsNotShown() {
        assertTrue(screen(input(snapshot(), running = false)).chats().isEmpty())
    }

    @Test fun theContactsForNewChatAreKnownAlsoWhileOff() {
        assertEquals(listOf(anna), screen(input(null, running = false, contacts = listOf(anna))).contacts)
        // Running, the inbox's own list counts: it leaves out who was blocked a moment ago.
        assertEquals(listOf(ravi), screen(input(snapshot(contacts = listOf(ravi)), contacts = listOf(anna, ravi))).contacts)
    }

    @Test fun beforeTheFirstAnswerItSaysSo() {
        val shown = screen(input(null))
        assertEquals(listOf("reading", "actions"), shown.items.map { it.key })
        assertEquals("Reading your chats…", shown.notes().single().text)
    }

    @Test fun aFailedReadKeepsTheLastListAndSaysItTriesAgain() {
        val shown = screen(input(snapshot(), failed = true))
        assertEquals("Some chats could not be read. Trying again…", shown.notes().single().text)
        assertEquals(5, shown.chats().size)
        assertEquals(listOf("partial", "actions"), screen(input(null, failed = true)).items.map { it.key })
    }

    @Test fun anIncompleteInboxSaysSoAndIsNeverCalledEmpty() {
        val shown = screen(input(snapshot(rows = emptyList(), incomplete = true)))
        assertEquals(listOf("partial", "actions"), shown.items.map { it.key })
    }

    @Test fun nobodyToWriteToOffersToAddAPerson() {
        val shown = screen(input(snapshot(rows = emptyList(), contacts = emptyList())))
        val note = shown.notes().single()
        assertEquals("No chats yet. Add someone with a one-tap link, or scan each other’s codes.", note.text)
        assertEquals("Add a person", note.button)
        assertEquals(ChatAction.ADD_PERSON, note.action)
        assertTrue(note.highlighted)
    }

    @Test fun anUpdateNoticeSitsAboveTheEmptyListUntilDismissedOrSomeoneIsAdded() {
        val empty = snapshot(rows = emptyList(), contacts = emptyList())
        val shown = screen(input(empty).copy(freshNotice = true))
        assertEquals(listOf("fresh", "nobody", "actions"), shown.items.map { it.key })
        val fresh = shown.notes().first()
        assertEquals("This update starts fresh. Your old chats and contacts are gone. Add your people again.", fresh.text)
        assertEquals("Dismiss", fresh.button)
        assertEquals(ChatAction.DISMISS_FRESH_NOTICE, fresh.action)
        assertFalse(fresh.highlighted)
        assertEquals("nobody", shown.notes()[1].key)
        // Gone after a dismissal (the caller clears the saved flag) ...
        assertEquals(listOf("nobody", "actions"), screen(input(empty)).items.map { it.key })
        // ... or once a contact was added.
        val withPerson = screen(input(snapshot(rows = emptyList())).copy(freshNotice = true))
        assertEquals(listOf("empty", "actions"), withPerson.items.map { it.key })
        // Never over chats that exist.
        assertFalse(screen(input(snapshot()).copy(freshNotice = true)).items.any { it.key == "fresh" })
    }

    @Test fun withPeopleButNoChatsStillOffersToAddAPerson() {
        val note = screen(input(snapshot(rows = emptyList()))).notes().single()
        assertEquals("No chats yet. Start one with New chat, or make a group.", note.text)
        assertEquals("Add a person", note.button)
        assertEquals(ChatAction.ADD_PERSON, note.action)
    }

    @Test fun internetRequestsFollowGroupInvitationsOnlyWhenEnabledAndWaiting() {
        fun items(enabled: Boolean, requests: Int, running: Boolean = true): List<ChatsItem> {
            val model = InternetModel(JSONObject().put("enabled", enabled).put("state", "stopped").put("requests", requests))
            val internet = ChatsInternet(model, "$requests internet requests are waiting", "Review")
            return screen(input(snapshot(invitations = 1), running).copy(internet = internet)).items
        }
        val need = ChatsItem.Need("internet-requests", "2 internet requests are waiting", "Review", ChatAction.REVIEW_INTERNET_REQUESTS)
        assertEquals("invitations", items(true, 2).first().key)
        assertEquals(need, items(true, 2)[1])
        assertFalse(items(true, 2, running = false).any { it.key == need.key })
        assertFalse(items(false, 2).any { it.key == need.key })
        assertFalse(items(true, 0).any { it.key == need.key })
    }

    @Test fun invitationsComeFirstAsARowWithOneButton() {
        val shown = screen(input(snapshot(invitations = 2)))
        assertEquals(ChatsItem.Need("invitations", "2 group invitations wait for you.", "Review", ChatAction.REVIEW_INVITATIONS),
            shown.items.first())
        assertEquals("1 group invitation waits for you.",
            (screen(input(snapshot(invitations = 1))).items.first() as ChatsItem.Need).text)
    }

    @Test fun oneAppGroupInvitationNamesItsAppAndInviterWhereKnown() {
        fun line(names: ChatInbox.InvitationNames?): ChatsItem.Need {
            val snap = ChatInbox.Snapshot(emptyList(), emptyList(), 1, false, names)
            return screen(input(snap)).items.first() as ChatsItem.Need
        }
        val both = line(ChatInbox.InvitationNames("Table", "Sam"))
        assertEquals(ChatsItem.Need("invitations", "Sam invites you to a group in Table.", "Review",
            ChatAction.REVIEW_INVITATIONS), both)
        assertEquals("1 group invitation in Table waits for you.", line(ChatInbox.InvitationNames("Table", null)).text)
        assertEquals("1 group invitation from Sam waits for you.", line(ChatInbox.InvitationNames(null, "Sam")).text)
        // Unknown names fall back to the same generic row as the own groups.
        assertEquals("1 group invitation waits for you.", line(ChatInbox.InvitationNames(null, null)).text)
        assertEquals("1 group invitation waits for you.", line(null).text)
    }

    @Test fun notificationsOffIsSaidAtTheEndWithTheWayToTurnThemOn() {
        val last = screen(input(snapshot(), alertsOff = true)).items.last() as ChatsItem.Note
        assertEquals("alerts-off", last.key)
        assertEquals(ChatAction.NOTIFICATION_SETTINGS, last.action)
        assertEquals("Open settings", last.button)
    }

    // Dots.

    @Test fun withoutAnAnswerAboutPathsNoDotIsGuessed() {
        val shown = screen(input(snapshot(), people = null, reach = emptyMap()))
        assertTrue(shown.chats().all { it.dots == Dots.None })
        assertEquals("Anna. You: And the matches. 12:32, waiting.", shown.chat(anna).description)
        // A contact that the answer leaves out is not known either.
        assertEquals(Dots.None, screen(input(snapshot(), people = mapOf(ravi to true))).chat(anna).dots)
    }

    @Test fun aGroupGetsADotPerMemberUpToFiveThenACount() {
        fun dots(total: Int, inReach: Int) = screen(input(snapshot(), reach = mapOf(lake to GroupReach(total, inReach, emptyList())))).chat(lake)
        assertEquals(Dots.Members(0, 1), dots(1, 0).dots)
        assertEquals(Dots.Members(5, 5), dots(5, 5).dots)
        val many = dots(12, 3)
        assertEquals(Dots.Count(3, 12, "3 of 12"), many.dots)
        assertTrue(many.description, many.description.startsWith("Lake trip, group, 3 of 12 members in reach."))
        assertTrue(dots(1, 1).description, dots(1, 1).description.startsWith("Lake trip, group, 1 of 1 member in reach."))
    }

    @Test fun aGroupWithOnlyTheOwnerHasNoDotsAndSaysSo() {
        val alone = screen(input(snapshot(), reach = mapOf(lake to GroupReach(0, 0, emptyList())))).chat(lake)
        assertEquals(Dots.None, alone.dots)
        assertTrue(alone.description, alone.description.startsWith("Lake trip, group, only you so far."))
    }

    /** E-66: a group the person left stays, to read, without dots, and says that the person is not a member any more. */
    @Test fun aGroupThePersonLeftStaysWithoutDotsAndSaysSo() {
        val rows = listOf(row(lake, "We start walking at nine.", "2026-12-16T12:20:00Z", group = true, name = "Lake trip", author = ravi)
            .copy(member = false))
        val left = screen(input(snapshot(rows = rows), reach = mapOf(lake to GroupReach(3, 2, emptyList())))).chat(lake)
        assertEquals(Dots.None, left.dots)
        assertEquals("You are not a member", left.state)
        assertEquals(Ink.SOFT, left.stateInk)
        assertTrue(left.description, left.description.startsWith("Lake trip, group. Ravi: We start walking at nine. 12:20, you are not a member."))
        // The Chats place gives its row the short words of the group actions.
        val short = screen(input(snapshot(rows = rows)).copy(notMember = "Not a member")).chat(lake)
        assertEquals("Not a member", short.state)
        // A member's row is as before.
        assertTrue(screen(input(snapshot())).chat(lake).state == null)
    }

    // What became of the owner's own last message.

    private fun state(state: String?, inReach: Boolean?, left: Boolean = false, confirmed: Boolean = false): ChatsItem.Chat {
        val rows = listOf(row(anna, "You: hi", "2026-12-16T12:00:00Z", mine = true, state = state, left = left, confirmed = confirmed))
        return screen(input(snapshot(rows = rows), people = inReach?.let { mapOf(anna to it) })).chat(anna)
    }

    @Test fun onItsWayWithAPathAndWaitingWithout() {
        for (open in listOf("queued", "in_flight", "unconfirmed")) {
            assertEquals(open, "On its way", state(open, true).state)
            assertEquals(open, "Waiting", state(open, false).state)
            assertEquals(open, "Waiting", state(open, null).state)
        }
    }

    @Test fun aMessageThatLeftThisPhoneIsOnItsWayEvenWithoutAPathNow() {
        // D-56 engine field: it may wait at a mailbox or on another device. Without the field only the path counts.
        assertEquals("On its way", state("unconfirmed", false, left = true).state)
        assertEquals(Ink.LIVE, state("unconfirmed", false, left = true).stateInk)
    }

    @Test fun aConfirmedMessageShowsNothingButSaysSo() {
        val delivered = state("delivered", true)
        assertNull(delivered.state)
        assertEquals("Anna, in reach. You: hi. 12:00, delivered.", delivered.description)
        // The receipt time of the engine counts as confirmed even before the state says so.
        assertNull(state("unconfirmed", true, confirmed = true).state)
    }

    /** Sent, but no receipt in its lifetime: the engine stops sending it, so it is no longer on its way (D-56 `gave_up`). */
    @Test fun aMessageThatGotNoReceiptInItsLifetimeIsNotConfirmed() {
        val rows = listOf(row(anna, "You: hi", "2026-12-16T12:00:00Z", mine = true, state = "unconfirmed", left = true, gaveUp = true))
        val chat = screen(input(snapshot(rows = rows), people = mapOf(anna to true))).chat(anna)
        assertEquals("Not confirmed", chat.state)
        assertEquals(Ink.WAIT, chat.stateInk)
    }

    /** It left, was sealed again and expired: its first copy may have arrived, so it is only not confirmed. */
    @Test fun anExpiredMessageThatHadLeftIsNotConfirmed() {
        assertEquals("Not confirmed", state("expired", true, left = true).state)
        assertEquals(Ink.WAIT, state("expired", true, left = true).stateInk)
    }

    @Test fun aMessageThatNeverArrivedSaysSo() {
        assertEquals("Not delivered", state("expired", true).state)
        assertEquals(Ink.WAIT, state("expired", true).stateInk)
        assertEquals("Cancelled", state("cancelled", true).state)
        assertEquals(Ink.SOFT, state("cancelled", true).stateInk)
        assertNull(state("something_new", true).state)
        assertNull(state(null, true).state)
    }

    @Test fun incomingMessagesAndGroupsHaveNoState() {
        assertNull(screen(input(snapshot())).chat(ravi).state)
        val mineInGroup = listOf(row(lake, "You: hi", "2026-12-16T12:00:00Z", group = true, name = "Lake trip", mine = true, state = "queued"))
        assertNull(screen(input(snapshot(rows = mineInGroup))).chat(lake).state)
    }

    // Names, times, counts.

    @Test fun namesComeFromTheOwnerAndAreCleanedAndShortIdsOtherwise() {
        val stranger = id(77)
        val rows = listOf(row(stranger, "hello", "2026-12-16T12:00:00Z"), row(id(78), "x", "2026-12-16T11:00:00Z", group = true, name = null))
        val shown = ChatsModel.build(input(snapshot(rows = rows)).copy(names = mapOf(stranger to "Bad‮ name\nhere")), ChatsXmlTexts)
        assertEquals("Bad name here", shown.chat(stranger).name)
        assertEquals(SavedMessages.shortId(id(78)), shown.chat(id(78)).name)
    }

    @Test fun theTimeIsTheClockTodayThenTheDayThenTheDate() {
        fun time(at: String, times: NetworkTimes = this.times) =
            screen(input(snapshot(rows = listOf(row(ravi, "x", at))), times = times)).chat(ravi).time
        assertEquals("0:05", time("2026-12-16T00:05:00Z"))
        assertEquals("12:05 AM", time("2026-12-16T00:05:00Z", NetworkTimes(zone, Locale.ENGLISH, is24Hour = false)))
        assertEquals("Yesterday", time("2026-12-15T23:59:00Z"))
        assertEquals("Thu", time("2026-12-10T09:00:00Z"))
        assertEquals("9 Dec", time("2026-12-09T09:00:00Z"))
        assertEquals("30 Dec 2025", time("2025-12-30T09:00:00Z"))
        // A clock set after the message: still today's time, not a day in the future.
        assertEquals("13:00", time("2026-12-16T13:00:00Z"))
        val noTime = ChatInbox.Row(ChatKey(ravi, false), null, "No messages yet", 0, 0)
        assertEquals("", screen(input(snapshot(rows = listOf(noTime)))).chat(ravi).time)
    }

    @Test fun theDayFollowsTheTimeZone() {
        val kolkata = NetworkTimes(ZoneId.of("Asia/Kolkata"), Locale.ENGLISH, true)
        // 19:00 UTC on the 15th is 00:30 on the 16th in India: today there.
        assertEquals("0:30", screen(input(snapshot(rows = listOf(row(ravi, "x", "2026-12-15T19:00:00Z"))), times = kolkata)).chat(ravi).time)
    }

    @Test fun manyUnreadAreCappedInTheBadgeButSaidInFull() {
        for (count in listOf(100, 140, 180, 300)) {
            val shown = screen(input(snapshot(rows = listOf(row(ravi, "x", "2026-12-16T12:00:00Z", unread = count)))))
            assertEquals("99+", shown.chat(ravi).unread)
            assertTrue(shown.chat(ravi).description.endsWith("$count unread."))
            assertEquals(count, shown.unread)
        }
    }

    @Test fun aGroupSaysWhoWroteItsLastMessageWhenThatPersonHasAName() {
        val stranger = id(66)
        val rows = listOf(row(lake, "Hi all", "2026-12-16T12:00:00Z", group = true, name = "Lake trip", author = stranger))
        // Not one of the owner's people: no name to give, so no guess.
        assertEquals("Hi all", screen(input(snapshot(rows = rows))).chat(lake).preview)
        val named = ChatsModel.build(input(snapshot(rows = rows)).copy(names = names + (stranger to "Kai")), ChatsXmlTexts)
        assertEquals("Kai: Hi all", named.chat(lake).preview)
        assertTrue(named.chat(lake).description, named.chat(lake).description.contains("Kai: Hi all."))
    }

    @Test fun anEmptyPreviewSaysThereAreNoMessages() {
        val shown = screen(input(snapshot(rows = listOf(row(ravi, "", "2026-12-16T12:00:00Z")))))
        assertEquals("No messages yet", shown.chat(ravi).preview)
    }

    @Test fun sentencesEndWithOneFullStop() {
        assertEquals("A. B? C… D.", ChatsModel.sentences("A", "B?", null, "", "C…", "D."))
    }

    // The answers of the node.

    @Test fun peopleFromTheNetworkAnswer() {
        val result = JSONObject("""{"people":[{"id":"$anna","path":{"over":"bluetooth","hops":[1,1]}},{"id":"$ravi","path":null,"looking":true},{"id":""}]}""")
        assertEquals(mapOf(anna to true, ravi to false), ChatsModel.people(result))
        assertNull(ChatsModel.people(null))
        assertEquals(emptyMap<String, Boolean>(), ChatsModel.people(JSONObject("{}")))
    }

    @Test fun onlyAGroupThatIsGoneLosesItsDots() {
        val known = GroupReach.answer(JSONObject("""{"ok":true,"result":{"total":2,"in_reach":1,"members":[]}}"""))
        assertEquals(ChatsReachAnswer.Known(GroupReach(2, 1, emptyList())), known)
        // The node's words for a group this person is not in (any more), also with a cause before them.
        for (gone in listOf("not a member of this group", "unknown group", "group_reach: unknown group")) {
            assertEquals(gone, ChatsReachAnswer.Gone, GroupReach.answer(JSONObject().put("ok", false).put("error", gone)))
        }
        // Busy, starting, stopped or unreadable: the dots of a moment ago stay.
        for (passing in listOf("Pathweft is busy. Try again.", "Start the network first", "")) {
            assertEquals(passing, ChatsReachAnswer.Unknown, GroupReach.answer(JSONObject().put("ok", false).put("error", passing)))
        }
        assertEquals(ChatsReachAnswer.Unknown, GroupReach.answer(JSONObject("""{"ok":true,"result":{}}""")))
        assertEquals(ChatsReachAnswer.Unknown, GroupReach.answer(JSONObject("""{"ok":false}""")))
    }

    @Test fun anIncompleteInboxIsNoAnswerAboutThePeople() {
        // Its read of the personal chats failed, so its empty list says nothing: New chat keeps the people it knows.
        assertEquals(listOf(anna), screen(input(snapshot(rows = emptyList(), contacts = emptyList(), incomplete = true),
            contacts = listOf(anna))).contacts)
        assertEquals(listOf(ravi), screen(input(snapshot(contacts = listOf(ravi)), contacts = listOf(anna))).contacts)
    }

    @Test fun theRightOfARowMakesOnlyAWordThatDoesNotFitSmaller() {
        assertEquals(28f, ChatsModel.sideTextSize(28f, 100f, 120), 0f)
        // "confirmed" at text size 2.0 is about 139 dp; on a 320 dp phone the right of a row has about 114.
        assertEquals(28f * 114 / 139, ChatsModel.sideTextSize(28f, 139f, 114), 0.001f)
        // Never below half the size asked for; nothing to fit, nothing changes.
        assertEquals(14f, ChatsModel.sideTextSize(28f, 1000f, 100), 0f)
        assertEquals(28f, ChatsModel.sideTextSize(28f, 0f, 100), 0f)
        assertEquals(28f, ChatsModel.sideTextSize(28f, 50f, 0), 0f)
    }

    @Test fun groupReachFromTheEngineAnswer() {
        val full = GroupReach.parse(JSONObject("""{"total":3,"in_reach":2,"members":[
            {"id":"$ravi","contact":true,"in_reach":true,"over":"bluetooth"},
            {"id":"$anna","contact":true,"in_reach":true,"over":"lan"},
            {"id":"$meera","contact":false,"in_reach":false},
            {"contact":true,"in_reach":true}]}"""))!!
        assertEquals(3, full.total)
        assertEquals(2, full.inReach)
        assertEquals(listOf(ravi, anna, meera), full.members.map { it.id })
        assertEquals("lan", full.member(anna)!!.over)
        assertNull(full.member(anna)!!.transport)
        assertNull(full.member(meera)!!.over)
        assertFalse(full.member(meera)!!.contact)
        val transports = GroupReach.parse(JSONObject("""{"total":3,"in_reach":3,"members":[
            {"id":"$ravi","contact":true,"in_reach":true,"over":"direct_wifi","transport":"wifi_aware"},
            {"id":"$anna","contact":true,"in_reach":true,"over":"direct_wifi","transport":"wifi_direct"},
            {"id":"$meera","contact":true,"in_reach":true,"over":"direct_wifi","transport":null}]}"""))!!
        assertEquals("wifi_aware", transports.member(ravi)!!.transport)
        assertEquals("wifi_direct", transports.member(anna)!!.transport)
        assertNull(transports.member(meera)!!.transport)
        // Counts without members, members without counts.
        assertEquals(GroupReach(12, 3, emptyList()), GroupReach.parse(JSONObject("""{"total":12,"in_reach":3}""")))
        assertEquals(1, GroupReach.parse(JSONObject("""{"members":[{"id":"$ravi","in_reach":true},{"id":"$anna"}]}"""))!!.inReach)
        // More in reach than there are is not believed.
        assertEquals(2, GroupReach.parse(JSONObject("""{"total":2,"in_reach":5}"""))!!.inReach)
        // An older node, an error or nonsense: no answer, so no dots.
        assertNull(GroupReach.parse(null))
        assertNull(GroupReach.parse(JSONObject("{}")))
        assertNull(GroupReach.parse(JSONObject("""{"total":-1}""")))
        // 5E: internet reachability per member, and the group's size limit.
        val internet = GroupReach.parse(JSONObject("""{"total":3,"in_reach":1,"members":[
            {"id":"$ravi","in_reach":true,"internet":"reachable"},
            {"id":"$anna","in_reach":false,"internet":"reachable"},
            {"id":"$meera","in_reach":false,"internet":"needs_update"}]}"""))!!
        assertEquals("reachable", internet.member(anna)!!.internet)
        assertEquals(1, internet.byInternet)
        assertFalse(internet.internetOverLimit)
        val over = GroupReach.parse(JSONObject("""{"total":3,"in_reach":1,"internet_over_limit":true,"members":[
            {"id":"$anna","in_reach":false,"internet":"reachable"}]}"""))!!
        assertTrue(over.internetOverLimit)
        assertEquals("over the limit nobody counts by internet", 0, over.byInternet)
        assertEquals(0, GroupReach.parse(JSONObject("""{"total":1,"in_reach":0,"members":[{"id":"$anna"}]}"""))!!.byInternet)
    }

    @Test fun theOwnMessageStateComesFromTheInboxRow() {
        val owner = "me"
        val sent = ChatInbox.row(ChatKey(anna, false), null, JSONObject("""{"incoming":[],"last":{"author":"me","kind":"message",
            "text":"hi","received_at_ms":5,"state":"unconfirmed","left":{"at_ms":4,"over":"bluetooth","hops":[2,2]}}}"""), owner, emptySet())
        assertTrue(sent.mine)
        assertEquals("unconfirmed", sent.state)
        assertTrue(sent.left)
        assertFalse(sent.confirmed)
        val confirmed = ChatInbox.row(ChatKey(anna, false), null, JSONObject("""{"incoming":[],"last":{"author":"me","kind":"message",
            "text":"hi","received_at_ms":5,"state":"delivered","confirmed_ms":9}}"""), owner, emptySet())
        assertTrue(confirmed.confirmed)
        assertFalse(confirmed.left)
        // Today's node: no engine fields, so nothing is known about them.
        val older = ChatInbox.row(ChatKey(anna, false), null, JSONObject("""{"incoming":[],"last":{"author":"me","kind":"message",
            "text":"hi","received_at_ms":5,"state":"queued","left":null}}"""), owner, emptySet())
        assertFalse(older.left)
        assertEquals("queued", older.state)
        val incoming = ChatInbox.row(ChatKey(anna, false), null, JSONObject("""{"incoming":["x"],"last":{"author":"$anna","kind":"message",
            "text":"hi","received_at_ms":5,"state":"delivered"}}"""), owner, emptySet())
        assertFalse(incoming.mine)
        assertNull(incoming.state)
        val group = ChatInbox.row(ChatKey(lake, true), "Lake trip", JSONObject("""{"incoming":[],"last":{"author":"me","kind":"message",
            "text":"hi","received_at_ms":5}}"""), owner, emptySet())
        assertTrue(group.mine)
        assertNull(group.state)
        val retracted = ChatInbox.row(ChatKey(lake, true), "Lake trip", JSONObject("""{"incoming":[],"last":{"author":"me",
            "kind":"retracted","received_at_ms":5}}"""), owner, emptySet())
        assertFalse(retracted.mine)
        // Who wrote a group's last message: only a text by someone else.
        assertNull(group.author)
        assertNull(retracted.author)
        assertNull(incoming.author)
        val byRavi = """{"incoming":["x"],"last":{"author":"$ravi","kind":"message","text":"hi","received_at_ms":5}}"""
        assertEquals(ravi, ChatInbox.row(ChatKey(lake, true), "Lake trip", JSONObject(byRavi), owner, emptySet()).author)
        val retractedByRavi = """{"incoming":[],"last":{"author":"$ravi","kind":"retracted","received_at_ms":5}}"""
        assertNull(ChatInbox.row(ChatKey(lake, true), "Lake trip", JSONObject(retractedByRavi), owner, emptySet()).author)
    }

    // Muted chats (D-99).

    @Test fun aMutedChatKeepsItsCountGreyAndSaysMutedButIsNeverFresh() {
        val rows = listOf(
            row(anna, "Hello.", "2026-12-16T12:30:00Z", unread = 3),
            row(lake, "We start walking at nine.", "2026-12-16T12:20:00Z", unread = 2, group = true,
                name = "Lake trip", author = ravi, muted = true),
        )
        val shown = screen(input(snapshot(rows = rows)))
        val lake = shown.chat(lake)
        assertTrue(lake.muted)
        assertFalse(lake.fresh)
        // The count stays on the row (the row draws it grey on pw_line); only the total leaves muted chats out.
        assertEquals("2", lake.unread)
        assertEquals(3, shown.unread)
        assertEquals("Lake trip, muted, group, 2 of 3 members in reach. Ravi: We start walking at nine. 12:20. 2 unread.",
            lake.description)
        assertFalse(shown.chat(anna).muted)
        assertTrue(shown.chat(anna).fresh)
    }

    /** D-99: the bell and the grey count are drawn by the row; the model case above carries [ChatsItem.Chat.muted]. */
    @Test fun theRowDrawsTheBellAsTheNamesEndDrawableAndTheCountGreyWhenMuted() {
        val rows = File("src/main/java/org/estudely/pathweft/ChatsRows.kt").readText()
            .filterNot { it.isWhitespace() }
        assertTrue(rows.contains("if(item.muted){"))
        assertTrue(rows.contains("R.drawable.ic_chats_muted"))
        assertTrue(rows.contains("setCompoundDrawablesRelative(null,null,this,null)"))
        assertTrue(rows.contains("setTint(look.soft)"))
        assertTrue(rows.contains("badge.setTextColor(look.soft)"))
        assertTrue(rows.contains("badge.background=look.chatShape(look.line,11f)"))
        // Unmuted rows get neither the bell nor the grey count back.
        assertTrue(rows.contains("badge.background=look.chatShape(look.live,11f)"))
    }

    // The texts.

    @Test fun everyTextHasItsEntryInTheResources() {
        assertEquals("a text in the table for each id", ChatsMsg.values().toSet(), CHATS_STRINGS.keys)
        assertEquals(ChatsPlural.values().toSet(), CHATS_PLURALS.keys)
        val strings = R.string::class.java.fields.associate { it.getInt(null) to it.name }
        val plurals = R.plurals::class.java.fields.associate { it.getInt(null) to it.name }
        for ((id, resource) in CHATS_STRINGS) assertEquals("chats_" + id.name.lowercase(), strings[resource])
        for ((id, resource) in CHATS_PLURALS) assertEquals("chats_" + id.name.lowercase(), plurals[resource])
        // The new-chat picker in InboxActivity supplies this label directly.
        val picker = strings.getValue(R.string.chats_link_internet)
        assertEquals("chats_link_internet", picker)
        val used = listOf(picker) + ChatsMsg.values().map { "chats_" + it.name.lowercase() } + ChatsPlural.values().map { "chats_" + it.name.lowercase() }
        for (name in used) assertTrue(name, ChatsXmlTexts.has(name))
        assertEquals("nothing in the file is left without a use", emptySet<String>(), ChatsXmlTexts.names() - used.toSet())
    }

    @Test fun theListOfItemsHasUniqueKeys() {
        val shown = screen(input(snapshot(invitations = 1, incomplete = true), alertsOff = true))
        val keys = shown.items.map { it.key }
        assertEquals(keys.size, keys.toSet().size)
    }
}
