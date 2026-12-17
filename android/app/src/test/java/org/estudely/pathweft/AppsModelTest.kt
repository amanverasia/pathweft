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

/** The texts the Apps screens really show: read from `res/values/apps.xml`, so a change there is seen here. */
internal object AppsXmlTexts : AppsTexts {
    private val strings = HashMap<String, String>()
    private val plurals = HashMap<String, Map<String, String>>()

    init {
        val root = DocumentBuilderFactory.newInstance().newDocumentBuilder().parse(File("src/main/res/values/apps.xml")).documentElement
        for (index in 0 until root.childNodes.length) {
            val node = root.childNodes.item(index) as? Element ?: continue
            // Android reads \n in a text as a new line.
            fun value(element: Element) = element.textContent.replace("\\n", "\n")
            when (node.tagName) {
                "string" -> strings[node.getAttribute("name")] = value(node)
                "plurals" -> plurals[node.getAttribute("name")] = (0 until node.childNodes.length)
                    .mapNotNull { node.childNodes.item(it) as? Element }.associate { it.getAttribute("quantity") to value(it) }
            }
        }
    }

    fun stringNames(): Set<String> = strings.keys
    fun pluralNames(): Set<String> = plurals.keys

    override fun text(id: AppsMsg, vararg args: Any): String = String.format(Locale.ENGLISH, strings.getValue("apps_" + id.name.lowercase()), *args)
    override fun plural(id: AppsPlural, count: Int, vararg args: Any): String =
        String.format(Locale.ENGLISH, plurals.getValue("apps_" + id.name.lowercase()).getValue(if (count == 1) "one" else "other"), *args)
}

class AppsModelTest {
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
    private val people = listOf(AppsPerson(anna, "Anna", false), AppsPerson(ravi, "Ravi", false),
        AppsPerson(meera, "Meera", false), AppsPerson(jonas, "Jonas", false))

    private val trail = "org.example.trailmap"
    private val weather = "org.example.weather"
    private val chat = AppAccessProtocol.CHAT_CHANNEL
    private val labels = mapOf(trail to "Trail Map", weather to "Weather Notes")

    private fun caller(name: String) = AppCaller(name, listOf("ab".repeat(32)), ms("2026-12-14T09:00:00Z"))
    private fun asking(name: String) = AppGrant(caller(name), null)
    private fun allowed(name: String, vararg contacts: String, groups: Boolean = false) = AppGrant(caller(name), contacts.toList(), groups)

    private fun share(channel: String, messages: Int, full: Boolean = false, expired: Long = 0, bytes: Long = 3000) =
        AppInboxUse.Share(channel, messages, bytes, full, expired)
    private val limits = AppInboxUse.Limits(16, 512L * 1024, 768L * 1024, 45, 9000, false)
    private fun group(id: Int, channel: String, name: String? = "Group $id", member: Boolean = true, keys: Int = 0) =
        AppsGroup(id(100 + id), name, channel, member, keys)

    private fun node(shares: List<AppInboxUse.Share> = emptyList(), groups: List<AppsGroup> = emptyList(),
                     waiting: Map<String, Int> = emptyMap(), limits: AppInboxUse.Limits = this.limits) =
        AppsNode(shares, limits, waiting, groups)

    private fun input(vararg grants: AppGrant, running: Boolean = true, people: List<AppsPerson>? = this.people,
                      node: AppsNode = node(), labels: Map<String, String> = this.labels) =
        AppsInput(grants.toList(), null, labels, people, running, node, now, times)

    private fun list(input: AppsInput) = AppsModel.list(input, AppsXmlTexts)
    private inline fun <reified T : AppsItem> AppsList.all() = items.filterIsInstance<T>()
    private fun AppsList.app(channel: String) = all<AppsItem.App>().single { it.channel == channel }
    private fun AppsList.headings() = all<AppsItem.Heading>().map { it.text }
    private fun AppsList.notes() = all<AppsItem.Note>().map { it.key }

    private fun page(input: AppsInput, channel: String = trail, chosen: Set<String>? = null, groups: Boolean = false,
                     drawnFor: AppCaller? = null) =
        AppsModel.page(channel, input, chosen, groups, drawnFor, AppsXmlTexts)

    // The Apps place.

    @Test fun theDrawnPictureAnAppThatAsksTheChatAndAnAllowedApp() {
        val shown = list(input(asking(trail), allowed(weather, ravi, anna),
            node = node(listOf(share(weather, 3)), listOf(group(1, chat)))))
        assertEquals("Other apps can use your Pathweft network. Each one reaches only the people you pick.",
            shown.all<AppsItem.Intro>().single().text)
        assertEquals(listOf("Asks for access", "Allowed"), shown.headings())
        assertFalse("the first section has no line above it", shown.all<AppsItem.Heading>()[0].divider)
        assertTrue(shown.all<AppsItem.Heading>()[1].divider)
        val trailRow = shown.app(trail)
        assertEquals(AppsKind.ASKING, trailRow.kind)
        assertEquals("T", trailRow.face)
        assertEquals("Trail Map", trailRow.title)
        // Its own name can be anything; the package says which app it is, before anyone taps Review.
        assertEquals("Can’t reach anyone yet", trailRow.text)
        assertEquals("org.example.trailmap", trailRow.packageLine)
        assertEquals("Review", trailRow.review)
        assertEquals("Trail Map asks for access. org.example.trailmap. Can’t reach anyone yet.", trailRow.description)
        assertEquals("Review Trail Map", trailRow.reviewDescription)
        val chatRow = shown.app(chat)
        assertEquals(AppsKind.BUILT_IN, chatRow.kind)
        assertNull("the chat shows its icon", chatRow.face)
        assertEquals("Chat", chatRow.title)
        assertEquals("Built in. 4 people, 1 group", chatRow.text)
        val weatherRow = shown.app(weather)
        assertEquals("W", weatherRow.face)
        assertEquals("Anna, Ravi", weatherRow.text)
        assertEquals("3 of 16\nmessages kept", weatherRow.side)
        assertEquals(Tone.NORMAL, weatherRow.sideTone)
        assertEquals("Weather Notes. Anna, Ravi. 3 of 16 messages kept.", weatherRow.description)
        assertEquals(listOf(trail, chat, weather), shown.all<AppsItem.App>().map { it.channel })
        assertEquals(1, shown.asking)
        // All apps together, small, under the allowed apps.
        assertEquals(listOf("space"), shown.notes())
        val space = shown.all<AppsItem.Note>().single()
        assertEquals("All apps together keep 9 KiB of 768 KiB here, with room for 45 more messages.", space.text)
        assertTrue(space.small)
        assertEquals(Tone.NORMAL, space.tone)
        assertEquals("space", shown.items[shown.items.indexOfFirst { it is AppsItem.App && it.channel == weather } + 1].key)
    }

    @Test fun withoutAppsThatAskThereIsNoSuchSectionAndTheChatComesFirst() {
        val shown = list(input(allowed(weather, anna)))
        assertEquals(listOf("Allowed"), shown.headings())
        assertFalse(shown.all<AppsItem.Heading>().single().divider)
        assertEquals(listOf(chat, weather), shown.all<AppsItem.App>().map { it.channel })
        assertEquals(0, shown.asking)
    }

    @Test fun onlyTheChatSaysThatNoOtherAppHasAsked() {
        val shown = list(input())
        assertEquals(listOf(chat), shown.all<AppsItem.App>().map { it.channel })
        assertEquals(listOf("no-other-apps", "space"), shown.notes())
        assertEquals("No other app has asked for access yet.", shown.all<AppsItem.Note>().first().text)
        assertEquals("All apps together keep 9 KiB of 768 KiB here, with room for 1 more message.",
            list(input(node = node(limits = limits.copy(placesLeft = 1)))).all<AppsItem.Note>().last().text)
    }

    @Test fun theChatCountsPeopleWhoAreNotBlockedAndTheGroupsThisPhoneIsIn() {
        val blocked = people.map { if (it.id == jonas) it.copy(blocked = true) else it }
        val groups = listOf(group(1, chat), group(2, chat), group(3, chat, member = false), group(4, weather))
        assertEquals("Built in. 3 people, 2 groups", list(input(people = blocked, node = node(groups = groups))).app(chat).text)
        assertEquals("Built in. 1 person", list(input(people = people.take(1))).app(chat).text)
        assertEquals("Built in.", list(input(people = emptyList())).app(chat).text)
        // Until the people are read, and with the network off, nothing is counted that is not known.
        assertEquals("Built in.", list(input(people = null, running = false, node = node(groups = groups))).app(chat).text)
    }

    @Test fun anAllowedAppNamesThreePeopleAndCountsTheRest() {
        val five = people + AppsPerson(id(5), "Lea", false)
        assertEquals("Anna, Jonas, Lea and 2 more", list(input(allowed(weather, anna, ravi, meera, jonas, id(5)), people = five)).app(weather).text)
        assertEquals("Anna, Jonas, Meera", list(input(allowed(weather, meera, jonas, anna))).app(weather).text)
    }

    @Test fun anAllowedAppDoesNotReachBlockedPeopleNorOnesTheOwnerNoLongerHas() {
        val blocked = people.map { if (it.id == ravi) it.copy(blocked = true) else it }
        assertEquals("Anna", list(input(allowed(weather, anna, ravi, id(9)), people = blocked)).app(weather).text)
        assertEquals("Can’t reach anyone", list(input(allowed(weather, ravi), people = blocked)).app(weather).text)
        assertEquals("Can’t reach anyone", list(input(allowed(weather))).app(weather).text)
    }

    @Test fun unnamedPeopleAreShownByTheirShortIdAndUnreadPeopleAreCounted() {
        val unnamed = listOf(AppsPerson(anna, null, false))
        assertEquals("000000000000…", list(input(allowed(weather, anna), people = unnamed)).app(weather).text)
        assertEquals("2 people", list(input(allowed(weather, anna, ravi), people = null)).app(weather).text)
        assertEquals("1 person", list(input(allowed(weather, anna), people = null)).app(weather).text)
    }

    @Test fun aFullShareIsSaidInTheColourThatNeedsTheOwner() {
        val row = list(input(allowed(weather, anna), node = node(listOf(share(weather, 16, full = true))))).app(weather)
        assertEquals("16 of 16\nmessages kept", row.side)
        assertEquals(Tone.ATTENTION, row.sideTone)
        // Nothing kept, nothing said; and with the network off it is not known.
        assertNull(list(input(allowed(weather, anna), node = node(listOf(share(weather, 0, expired = 2))))).app(weather).side)
        assertNull(list(input(allowed(weather, anna), running = false, node = node(listOf(share(weather, 3))))).app(weather).side)
    }

    @Test fun theSharedSpaceWhenItIsFullAndTheNoteWhileTheNetworkIsOff() {
        val full = list(input(allowed(weather, anna), node = node(limits = limits.copy(appsFull = true))))
        assertEquals(listOf("space"), full.notes())
        assertEquals("The space for app messages is full. New ones are refused until some are read or deleted.",
            full.all<AppsItem.Note>().single().text)
        assertEquals(Tone.ATTENTION, full.all<AppsItem.Note>().single().tone)
        assertFalse(full.all<AppsItem.Note>().single().small)
        val off = list(input(allowed(weather, anna), running = false))
        assertEquals(listOf("stopped"), off.notes())
        assertEquals("Turn on the network to see the messages and groups kept for each app.", off.all<AppsItem.Note>().single().text)
    }

    @Test fun appsWithoutAccessAreListedWhileTheNodeKeepsSomethingForThem() {
        val gone = "org.example.gone"
        val left = "org.example.left"
        val shown = list(input(allowed(weather, anna), node = node(
            shares = listOf(share(gone, 2), share(weather, 1), share("org.example.empty", 0, expired = 3)),
            groups = listOf(group(1, left), group(2, left), group(3, gone), group(4, chat)))))
        assertEquals(listOf("Allowed", "Without access"), shown.headings())
        val rows = shown.all<AppsItem.App>().filter { it.kind == AppsKind.NO_ACCESS }
        assertEquals(listOf(gone, left), rows.map { it.channel })
        assertEquals("2 messages kept, 1 group", rows[0].text)
        assertEquals("2 groups", rows[1].text)
        assertEquals("O", rows[0].face)
        assertEquals("org.example.gone, without access. 2 messages kept, 1 group.", rows[0].description)
        assertFalse("not the note that nobody asked", "no-other-apps" in shown.notes())
        // An app that asks again is listed once, where it asks.
        val again = list(input(asking(gone), node = node(shares = listOf(share(gone, 2)))))
        assertEquals(listOf(AppsKind.ASKING), again.all<AppsItem.App>().filter { it.channel == gone }.map { it.kind })
    }

    @Test fun twoAppsWithOneNameAreToldApartByTheirPackage() {
        val first = "org.estudely.approvalprobe.first"
        val second = "org.estudely.approvalprobe.second"
        val same = mapOf(first to "Pathweft approval test", second to "Pathweft approval test", weather to "Chat")
        val shown = list(input(asking(first), asking(second), allowed(weather, anna), labels = same))
        assertEquals(first, shown.app(first).packageLine)
        assertEquals(second, shown.app(second).packageLine)
        assertEquals("Can’t reach anyone yet", shown.app(second).text)
        assertEquals("Pathweft approval test asks for access. $first. Can’t reach anyone yet.", shown.app(first).description)
        // An app that calls itself "Chat" is told apart from the built-in one.
        assertEquals(weather, shown.app(weather).packageLine)
        assertEquals("Anna", shown.app(weather).text)
        assertEquals("Chat. $weather. Anna.", shown.app(weather).description)
        assertEquals("Built in. 4 people", shown.all<AppsItem.App>().single { it.key == "chat" }.text)
        // An allowed app with a name of its own: no package. An app that asks shows it always.
        assertNull(list(input(allowed(weather, anna))).app(weather).packageLine)
        assertEquals(first, list(input(asking(first), labels = same)).app(first).packageLine)
    }

    @Test fun namesFromAndroidAreCleanedAndCutAndThePackageStandsInForAMissingOne() {
        val odd = mapOf(trail to "  Trail‮ Map\n ", weather to "W".repeat(60))
        val shown = list(input(asking(trail), allowed(weather), labels = odd))
        assertEquals("Trail Map", shown.app(trail).title)
        assertEquals("W".repeat(40) + "…", shown.app(weather).title)
        assertEquals("org.example.trailmap", list(input(asking(trail), labels = emptyMap())).app(trail).title)
        assertEquals("O", AppsModel.face("org.example.trailmap"))
        assertEquals("Ä", AppsModel.face("äpfel"))
        assertEquals("😀", AppsModel.face("😀 Smile"))
    }

    @Test fun aRegistryThatCannotBeReadIsSaid() {
        val shown = list(AppsInput(null, "App access storage failed. Restart Pathweft and try again.", labels, people, true, node(), now, times))
        assertEquals("The list of apps could not be read. App access storage failed. Restart Pathweft and try again.",
            shown.all<AppsItem.Note>().single { it.key == "error" }.text)
        assertEquals(Tone.ATTENTION, shown.all<AppsItem.Note>().single { it.key == "error" }.tone)
        assertEquals(listOf(chat), shown.all<AppsItem.App>().map { it.channel })
        // What the node keeps is not called "without access" then: an allowed app would be among it.
        val kept = AppsInput(null, "Broken", labels, people, true, node(listOf(share(weather, 3)), listOf(group(1, weather))), now, times)
        assertTrue(AppsModel.list(kept, AppsXmlTexts).all<AppsItem.App>().none { it.kind == AppsKind.NO_ACCESS })
        assertFalse("Without access" in AppsModel.list(kept, AppsXmlTexts).headings())
    }

    // The page of an app that asks.

    @Test fun theReviewAsDrawn() {
        val shown = page(input(asking(trail)), chosen = setOf(anna, ravi))
        assertEquals(AppsKind.ASKING, shown.kind)
        assertEquals("Trail Map", shown.title)
        assertEquals("This app asks to use your Pathweft network.", shown.intro)
        assertEquals("org.example.trailmap, installed 14 December", shown.origin)
        val reach = shown.people!!
        assertEquals("Whom may it reach?", reach.title)
        assertEquals("It can write to them, and they to it, only inside Trail Map.", reach.text)
        assertEquals(listOf("Anna", "Jonas", "Meera", "Ravi"), reach.picks.map { it.name })
        assertEquals(listOf(true, false, false, true), reach.picks.map { it.checked })
        assertNull(reach.note)
        assertEquals("Groups", shown.groupsSwitch!!.title)
        assertEquals("It may make groups with these people", shown.groupsSwitch!!.text)
        assertFalse(shown.groupsSwitch!!.on)
        assertNull("nothing kept from before", shown.groups)
        assertNull(shown.messages)
        assertNull(shown.end)
        assertEquals("It never sees your chats, your other people or the messages of other apps. You can change or end this at any time.",
            shown.footnote)
        assertEquals(listOf("Refuse", "Allow for 2 people"), shown.buttons.map { it.label })
        assertEquals(listOf(AppsPageAction.REFUSE, AppsPageAction.ALLOW), shown.buttons.map { it.action })
        assertEquals(listOf(false, true), shown.buttons.map { it.go })
    }

    @Test fun theAllowButtonCountsTheChoice() {
        assertEquals("Allow", page(input(asking(trail))).buttons.last().label)
        assertEquals("Allow for 1 person", page(input(asking(trail)), chosen = setOf(meera)).buttons.last().label)
        assertTrue(page(input(asking(trail)), groups = true).groupsSwitch!!.on)
    }

    @Test fun theYearIsWrittenForAnAppInstalledInAnotherYear() {
        val old = AppGrant(AppCaller(trail, listOf("ab"), ms("2025-03-02T10:00:00Z")), null)
        assertEquals("org.example.trailmap, installed March 2, 2025", page(input(old)).origin)
        val unknown = AppGrant(AppCaller(trail, listOf("ab"), 0), null)
        assertEquals("org.example.trailmap", page(input(unknown)).origin)
    }

    @Test fun choosingStopsAtThirtyTwoPeople() {
        val ids = (1..33).map { id(it) }
        var chosen = emptySet<String>()
        for (person in ids.take(32)) chosen = AppsModel.toggle(chosen, person)!!
        assertEquals(32, chosen.size)
        assertNull("one more is refused", AppsModel.toggle(chosen, ids.last()))
        val fewer = AppsModel.toggle(chosen, ids.first())!!
        assertEquals(31, fewer.size)
        assertEquals(32, AppsModel.toggle(fewer, ids.last())!!.size)
        assertEquals(AppAccessRegistry.MAX_CONTACTS, AppsModel.MOST_PEOPLE)
    }

    @Test fun peopleWhileTheyAreReadAndWithoutAny() {
        assertEquals("Reading your people…", page(input(asking(trail), people = null)).people!!.note)
        assertTrue(page(input(asking(trail), people = null)).people!!.picks.isEmpty())
        assertEquals("You have not added anyone yet. Add people on the Network screen first.",
            page(input(asking(trail), people = emptyList())).people!!.note)
    }

    @Test fun anAppThatAsksAgainShowsWhatIsStillKeptForIt() {
        val shown = page(input(asking(trail), node = node(listOf(share(trail, 2)), listOf(group(1, trail)))))
        assertEquals(listOf("Group 1"), shown.groups!!.rows.map { it.name })
        assertNull(shown.groups!!.title)
        assertEquals(2, shown.messages!!.count)
        assertEquals("Delete them", shown.messages!!.delete)
        // With the network off nothing is said about it on this page: it is not known.
        val off = page(input(asking(trail), running = false))
        assertNull(off.groups)
        assertNull(off.messages)
    }

    // The page of an allowed app.

    @Test fun anAllowedAppWithItsPeopleGroupsAndMessages() {
        val shown = page(input(allowed(weather, ravi, anna, groups = true), node = node(
            listOf(share(weather, 3, bytes = 12 * 1024)), listOf(group(2, weather, "Lake trip"), group(1, weather, null, member = false, keys = 1)),
            mapOf(weather to 1))), channel = weather)
        assertEquals(AppsKind.ALLOWED, shown.kind)
        assertEquals("This app may use your Pathweft network.", shown.intro)
        assertEquals("org.example.weather, installed 14 December", shown.origin)
        assertEquals(listOf(true, false, false, true), shown.people!!.picks.map { it.checked })
        assertTrue(shown.groupsSwitch!!.on)
        val groups = shown.groups!!
        assertEquals(listOf("Group, name not known", "Lake trip"), groups.rows.map { it.name })
        assertEquals(listOf("You are not a member", "You are a member"), groups.rows.map { it.text })
        assertEquals("1 key change waits for you", groups.rows[0].attention)
        assertEquals("Group, name not known. You are not a member. 1 key change waits for you.", groups.rows[0].description)
        assertNull(groups.rows[1].attention)
        val messages = shown.messages!!
        assertEquals("Messages kept for it", messages.title)
        assertEquals("3 of 16 messages, 12 KiB of 512 KiB. Each one is deleted 7 days after it arrives. 1 of its messages waits to go out.",
            messages.text)
        assertNull(messages.attention)
        assertEquals("Delete them", messages.delete)
        assertEquals("End access", shown.end)
        assertTrue("nothing changed, nothing to save", shown.buttons.isEmpty())
    }

    @Test fun changingWhomItReachesOffersSaveAndUndo() {
        val app = allowed(weather, ravi, anna)
        assertEquals(setOf(ravi, anna), AppsModel.saved(weather, input(app)))
        val more = page(input(app), channel = weather, chosen = setOf(ravi, anna, meera))
        assertEquals(listOf("Undo", "Save for 3 people"), more.buttons.map { it.label })
        assertEquals(listOf(AppsPageAction.UNDO, AppsPageAction.SAVE), more.buttons.map { it.action })
        assertEquals("Save", page(input(app), channel = weather, chosen = emptySet()).buttons.last().label)
        assertEquals("Save for 1 person", page(input(app), channel = weather, chosen = setOf(anna)).buttons.last().label)
        // The same people again in another order is no change.
        assertTrue(page(input(app), channel = weather, chosen = setOf(anna, ravi)).buttons.isEmpty())
    }

    @Test fun blockedPeopleAndOnesTheOwnerNoLongerHasStayInTheChoice() {
        val blocked = people.map { if (it.id == jonas) it.copy(blocked = true) else it }
        val picks = page(input(allowed(weather, jonas, id(9)), people = blocked), channel = weather).people!!.picks
        assertEquals(listOf("Anna", "Jonas", "Meera", "Ravi", "000000000000…"), picks.map { it.name })
        assertEquals("Blocked. It can’t reach them.", picks[1].text)
        assertTrue(picks[1].checked)
        assertEquals("Jonas. Blocked. It can’t reach them.", picks[1].description)
        assertEquals("No longer one of your people", picks.last().text)
        assertTrue(picks.last().checked)
        assertEquals("Anna.", picks[0].description)
    }

    @Test fun aFullShareAndExpiredMessages() {
        val shown = page(input(allowed(weather), node = node(listOf(share(weather, 16, full = true, expired = 2)))), channel = weather)
        assertEquals("Full: new messages for it are refused.", shown.messages!!.attention)
        assertTrue(shown.messages!!.text.endsWith("2 were deleted 7 days after they arrived."))
        val none = page(input(allowed(weather), node = node()), channel = weather).messages!!
        assertEquals("None right now.", none.text)
        assertNull(none.delete)
        assertEquals(0, none.count)
    }

    @Test fun withTheNetworkOffThePageSaysWhatItCannotKnow() {
        val shown = page(input(allowed(weather, anna), running = false), channel = weather)
        assertEquals("Turn on the network to see the messages kept for it.", shown.messages!!.text)
        assertNull(shown.messages!!.delete)
        assertEquals("Turn on the network to see its groups.", shown.groups!!.note)
        assertTrue(shown.groups!!.rows.isEmpty())
        // Until the node answered while it runs, nothing is said.
        assertNull(page(input(allowed(weather, anna), node = AppsNode()), channel = weather).messages)
    }

    // An app without access, and the built-in chat.

    @Test fun anAppWithoutAccessShowsWhatIsKeptForIt() {
        val gone = "org.example.gone"
        val shown = page(input(node = node(listOf(share(gone, 2)), listOf(group(1, gone, "Old"))), labels = emptyMap()), channel = gone)
        assertEquals(AppsKind.NO_ACCESS, shown.kind)
        assertEquals("org.example.gone", shown.title)
        assertEquals("This app may not use your Pathweft network. What is still kept for it is below.", shown.intro)
        assertEquals("org.example.gone", shown.origin)
        assertNull(shown.people)
        assertNull(shown.groupsSwitch)
        assertEquals("Its groups", shown.groups!!.title)
        assertEquals(listOf("Old"), shown.groups!!.rows.map { it.name })
        assertEquals("Delete them", shown.messages!!.delete)
        assertNull(shown.end)
        assertNull(shown.footnote)
        assertTrue(shown.buttons.isEmpty())
        // Once it is all deleted, the page says so.
        val empty = page(input(node = node()), channel = gone)
        assertEquals("Nothing is kept for this app here.", empty.intro)
        assertNull(empty.groups)
        assertNull(empty.messages)
        // With the network off it is not known.
        assertEquals("This app may not use your Pathweft network. What is still kept for it is below.",
            page(input(running = false), channel = gone).intro)
    }

    @Test fun messagesKeptForTheChatsNameCanBeSeenAndDeleted() {
        // Nothing reads messages that came for com.pathweft.app as for an app; today's screen listed them to delete them.
        val shown = list(input(node = node(listOf(share(chat, 2)), listOf(group(1, chat)))))
        val kept = shown.all<AppsItem.App>().single { it.kind == AppsKind.NO_ACCESS }
        assertEquals(chat, kept.channel)
        assertEquals("kept:$chat", kept.key)
        assertEquals("com.pathweft.app", kept.title)
        assertEquals("2 messages kept", kept.text)
        // The chat's own row stays, under another key, so that the two rows never mix.
        assertEquals(AppsKind.BUILT_IN, shown.all<AppsItem.App>().single { it.key == "chat" }.kind)
        // Its groups are in Chats, so they bring no row here.
        assertTrue(list(input(node = node(groups = listOf(group(1, chat))))).all<AppsItem.App>().none { it.kind == AppsKind.NO_ACCESS })
        val page = page(input(node = node(listOf(share(chat, 2)))), channel = chat)
        assertEquals(AppsKind.NO_ACCESS, page.kind)
        assertEquals("These messages came for the name of the built-in chat, the way messages come for other apps. Nothing on this phone reads them.",
            page.intro)
        assertEquals("Delete them", page.messages!!.delete)
        assertNull(page.people)
        assertNull(page.groups)
        assertTrue(page.buttons.isEmpty())
        assertEquals("Nothing is kept for this app here.", page(input(node = node()), channel = chat).intro)
    }

    @Test fun aRegistryThatCannotBeReadIsSaidOnThePage() {
        val shown = AppsModel.page(trail, AppsInput(null, "Broken", labels, people, true, node(), now, times), null, false, null, AppsXmlTexts)
        assertNull(shown.kind)
        assertEquals("The list of apps could not be read. Broken", shown.intro)
        assertTrue(shown.buttons.isEmpty())
    }

    // Review of 16 December: the installation a page was drawn for, people with one name, what the bridge refuses.

    @Test fun aPageDecidesNothingForAnotherInstallationThanTheOneItWasDrawnFor() {
        val first = caller(trail)
        // App A asked and the page was drawn for it; A was removed and B, the same package signed by another key, asks.
        val other = AppCaller(trail, listOf("cd".repeat(32)), ms("2026-12-16T12:00:00Z"))
        val changed = page(input(AppGrant(other, null)), chosen = setOf(anna, ravi), groups = true, drawnFor = first)
        assertEquals(AppsKind.CHANGED, changed.kind)
        assertEquals("This request changed. Open it again.", changed.intro)
        assertNull("the choices made for A are not shown for B", changed.people)
        assertNull(changed.groupsSwitch)
        assertNull(changed.origin)
        assertTrue("nothing to allow or refuse", changed.buttons.isEmpty())
        // Also after B was allowed by another way: nothing to save or end here.
        val allowedOther = page(input(AppGrant(other, listOf(anna), groups = true)), channel = trail, chosen = setOf(ravi), drawnFor = first)
        assertEquals(AppsKind.CHANGED, allowedOther.kind)
        assertNull(allowedOther.end)
        // The same installation as drawn: the page as usual. Not drawn yet: the one there is.
        assertEquals(AppsKind.ASKING, page(input(asking(trail)), drawnFor = first).kind)
        assertEquals(AppsKind.ASKING, page(input(AppGrant(other, null)), drawnFor = null).kind)
        // Gone since: what is kept for it, with nothing to decide.
        assertEquals(AppsKind.NO_ACCESS, page(input(), drawnFor = first).kind)
    }

    @Test fun theInstallationOfAPageSurvivesItsSavedState() {
        val first = caller(trail)
        assertEquals(first, AppsModel.callerFrom(AppsModel.callerState(first)))
        val two = AppCaller(weather, listOf("ab".repeat(32), "cd".repeat(32)), 7)
        assertEquals(two, AppsModel.callerFrom(AppsModel.callerState(two)))
        assertNull(AppsModel.callerFrom(null))
        assertNull(AppsModel.callerFrom("not json"))
        assertNull(AppsModel.callerFrom("{\"package\":\"$trail\"}"))
    }

    @Test fun twoPeopleWithOneNameAreToldApartByTheStartOfTheirId() {
        val annaA = "a1".repeat(32)
        val annaB = "b2".repeat(32)
        val twins = listOf(AppsPerson(annaA, "Anna", false), AppsPerson(annaB, "anna", true), AppsPerson(ravi, "Ravi", false))
        val picks = page(input(asking(trail), people = twins), chosen = setOf(annaA)).people!!.picks
        assertEquals(listOf("Anna", "anna", "Ravi"), picks.map { it.name })
        assertEquals("a1a1a1a1a1a1…", picks[0].text)
        assertEquals("Anna. a1a1a1a1a1a1….", picks[0].description)
        assertEquals("b2b2b2b2b2b2…\nBlocked. It can’t reach them.", picks[1].text)
        assertEquals("anna. b2b2b2b2b2b2…, Blocked. It can’t reach them.", picks[1].description)
        assertNull(picks[2].text)
        // In the row of an allowed app too, also when only one of the two may be reached.
        assertEquals("Anna (a1a1a1a1a1a1…), Ravi", list(input(allowed(weather, annaA, ravi), people = twins)).app(weather).text)
        val bothNamed = twins.map { it.copy(blocked = false) }
        assertEquals("Anna (a1a1a1a1a1a1…), anna (b2b2b2b2b2b2…)",
            list(input(allowed(weather, annaA, annaB), people = bothNamed)).app(weather).text)
        // Different names: nothing more.
        assertEquals("Anna, Ravi", list(input(allowed(weather, anna, ravi))).app(weather).text)
    }

    @Test fun aSavedContactTheBridgeRefusesIsSaidWithThePeople() {
        val shown = page(AppsInput(listOf(asking(trail)), null, labels, people.take(1), true, node(), now, times,
            "Old 64-character keys are not supported"))
        assertEquals("One of your saved people cannot be chosen: Old 64-character keys are not supported", shown.people!!.problem)
        assertEquals(listOf("Anna"), shown.people!!.picks.map { it.name })
        assertNull(page(input(asking(trail))).people!!.problem)
        // Nobody usable at all: the reason is said, not that nobody was added.
        val none = page(AppsInput(listOf(asking(trail)), null, labels, emptyList(), true, node(), now, times, "Unusable contact"))
        assertNull(none.people!!.note)
        assertEquals("One of your saved people cannot be chosen: Unusable contact", none.people!!.problem)
    }

    @Test fun peopleAreReadFromTheBridgeWithTheirNamesAndBlocksAndTheFirstRefusal() {
        val reply = JSONObject("""{"contacts":[
            {"key":"key-anna","id":"$anna"},
            {"key":"key-old","error":"Old 64-character keys are not supported"},
            {"key":"key-ravi","id":"$ravi"},
            {"key":"key-again","id":"$anna"},
            {"key":"key-empty","error":""}]}""")
        val (read, problem) = AppsReplies.people(reply, mapOf("key-anna" to "Anna", "key-ravi" to " "), setOf(ravi))
        assertEquals(listOf(AppsPerson(anna, "Anna", false), AppsPerson(ravi, null, true)), read)
        assertEquals("Old 64-character keys are not supported", problem)
        assertEquals(emptyList<AppsPerson>() to null, AppsReplies.people(JSONObject("{}"), emptyMap(), emptySet()))
    }

    @Test fun eachBoxSaysWhetherThePersonIsChosen() {
        val picks = page(input(asking(trail)), chosen = setOf(anna)).people!!.picks
        assertEquals(listOf("Chosen", "Not chosen", "Not chosen", "Not chosen"), picks.map { it.state })
    }

    @Test fun endAccessSaysWhatItDoesAndNoMore() {
        val text = AppsXmlTexts.text(AppsMsg.END_TEXT)
        assertTrue(text, text.contains("waiting messages to people are cancelled"))
        assertTrue(text, text.contains("Group messages it already wrote still go out"))
    }

    // The texts.

    @Test fun everyTextHasItsEntryAndEveryEntryItsText() {
        assertEquals(AppsMsg.entries.map { "apps_" + it.name.lowercase() }.toSet(), AppsXmlTexts.stringNames())
        assertEquals(AppsPlural.entries.map { "apps_" + it.name.lowercase() }.toSet(), AppsXmlTexts.pluralNames())
        assertEquals(AppsMsg.entries.toSet(), APPS_STRINGS.keys)
        assertEquals(AppsPlural.entries.toSet(), APPS_PLURALS.keys)
    }

    // The node's answers, written by hand.

    @Test fun groupsAreTheRowsOfGroupListWithTheChannelOfTheirGroupShow() {
        val list = JSONObject("""{"admission":{},"groups":[
            {"group":"${id(101)}","name":"Lake trip","owner_is_member":true,"key_changes_pending":0,"missing":0},
            {"group":"${id(102)}","name":null,"owner_is_member":false,"key_changes_pending":2,"missing":1},
            {"group":"${id(103)}","name":"Not shown yet","owner_is_member":true},
            {"group":"not a group id","name":"Broken"}, 7],"next_start":null}""")
        assertEquals(listOf(id(101), id(102), id(103)), AppsReplies.groupIds(list))
        val groups = AppsReplies.groups(list, mapOf(id(101) to chat, id(102) to weather))
        assertEquals(listOf(AppsGroup(id(101), "Lake trip", chat, true, 0), AppsGroup(id(102), null, weather, false, 2)), groups)
        assertEquals(weather, AppsReplies.channel(JSONObject("""{"group":"${id(102)}","name":"x","channel":"$weather","members":[]}""")))
        assertNull(AppsReplies.channel(JSONObject("""{"group":"${id(102)}","channel":null}""")))
        assertTrue(AppsReplies.groupIds(JSONObject("{}")).isEmpty())
    }

    @Test fun waitingSendsAreCountedForEachApp() {
        val outbox = JSONObject("""{"storage_error":false,"capacity":64,"entries":[
            {"message_id":"a","state":"queued","kind":"message","channel":"$weather"},
            {"message_id":"b","state":"in_flight","kind":"message","channel":"$weather"},
            {"message_id":"c","state":"unconfirmed","kind":"message","channel":"$trail"},
            {"message_id":"d","state":"delivered","kind":"message","channel":"$trail"},
            {"message_id":"e","state":"queued","kind":"message"},
            {"message_id":"f","state":"cancelled","kind":"message","channel":"$weather"}]}""")
        assertEquals(mapOf(weather to 2, trail to 1), AppsReplies.waiting(outbox))
        assertTrue(AppsReplies.waiting(JSONObject("{}")).isEmpty())
    }

    @Test fun theInboxSharesAreReadAsBefore() {
        val reply = JSONObject("""{"shares":[{"channel":"$weather","messages":3,"bytes":12288,"full":false,"expired":1}],
            "app_share_messages":16,"app_share_bytes":524288,"app_total_bytes":786432,"app_places_left":45,"app_bytes":12288,"apps_full":false}""")
        assertEquals(listOf(share(weather, 3, expired = 1, bytes = 12288)), AppInboxUse.shares(reply))
        assertEquals(16, AppInboxUse.limits(reply).shareMessages)
    }
}
