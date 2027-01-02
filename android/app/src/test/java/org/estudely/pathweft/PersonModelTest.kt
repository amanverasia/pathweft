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
import java.time.Instant
import java.time.ZoneId
import java.util.Locale
import javax.xml.parsers.DocumentBuilderFactory

/** The texts the page really shows: read from `res/values/person.xml`, so a change there is seen here. */
internal object PersonXmlTexts : PersonTexts {
    private val strings = HashMap<String, String>()
    private val plurals = HashMap<String, Map<String, String>>()

    init {
        val root = DocumentBuilderFactory.newInstance().newDocumentBuilder().parse(File("src/main/res/values/person.xml")).documentElement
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

    override fun text(id: PersonMsg, vararg args: Any): String =
        String.format(Locale.ENGLISH, strings.getValue("person_" + id.name.lowercase()), *args)
    override fun plural(id: PersonPlural, count: Int, vararg args: Any): String =
        String.format(Locale.ENGLISH, plurals.getValue("person_" + id.name.lowercase()).getValue(if (count == 1) "one" else "other"), *args)
}

class PersonModelTest {
    private val zone = ZoneId.of("UTC")
    private fun ms(text: String) = Instant.parse(text).toEpochMilli()
    /** Wednesday 16 December 2026, 12:32. */
    private val now = ms("2026-12-16T12:32:00Z")
    private val times = NetworkTimes(zone, Locale.ENGLISH, is24Hour = true)

    private fun id(n: Int) = "%064x".format(n)
    private val anna = id(1)
    private val ravi = id(2)
    private val key = "ab".repeat(64)
    private val annaKnown = PersonInput.Known(key, "Anna", blocked = false)

    private fun path(over: String = "bluetooth", hops: Pair<Int?, Int?>? = 2 to 2, since: Long? = ms("2026-12-16T12:29:00Z"), transport: String? = null) =
        PersonReply.Path(over, hops?.first, hops?.second, since, transport)

    private fun row(path: PersonReply.Path? = null, looking: Boolean = false, reached: Long? = ms("2026-12-16T12:31:00Z"), waiting: Int = 0) =
        PersonReply.Row(path, looking, reached, waiting)

    private fun reply(row: PersonReply.Row? = row(path())) = PersonReply(now, row)

    private fun input(reply: PersonReply? = reply(), known: PersonInput.Known? = annaKnown, running: Boolean = true,
                      starting: Boolean = false, code: PersonSafetyCode = PersonSafetyCode.Shown("66537 40946 69018 36066 19702 37685"),
                      sessions: SessionsView = SessionsView.DISABLED, apps: List<String>? = listOf("Weather Notes"),
                      times: NetworkTimes = this.times,
                      internet: PersonInput.InternetCardInput? = null,
                      safetyCode: SafetyCodeMarks.State? = null,
                      pages: PageShelf? = null) =
        PersonInput(anna, known, running, starting, reply, code, sessions, apps, now, times, internet = internet,
            safetyCode = safetyCode, pages = pages)

    private fun screen(input: PersonInput) = PersonModel.build(input, PersonXmlTexts, PageXmlTexts)
    private inline fun <reified T : PersonItem> PersonScreen.all() = items.filterIsInstance<T>()
    private inline fun <reified T : PersonItem> PersonScreen.one() = all<T>().single()
    private fun PersonScreen.status() = one<PersonItem.Status>()
    private fun PersonScreen.lines() = status().lines.map { it.first }
    private fun PersonScreen.legs() = one<PersonItem.Route>().legs
    private fun PersonScreen.fact(key: String) = all<PersonItem.Fact>().single { it.key == key }
    private fun PersonScreen.notes() = all<PersonItem.Note>().map { it.text }

    // Reading the node's answer.

    private fun json(vararg people: JSONObject) = JSONObject().put("since_ms", 1).put("now_ms", now).put("finds_paths", true)
        .put("relay", true).put("passed_on", 3).put("people", JSONArray(people.toList())).put("lately", JSONArray())

    @Test fun parsingTheRowOfThePersonWithEveryField() {
        val answer = json(JSONObject().put("id", anna).put("reached_ms", 22).put("waiting", 2).put("looking", true)
            .put("path", JSONObject().put("over", "lan").put("hops", JSONArray().put(2).put(3)).put("since_ms", 11)))
        assertEquals(PersonReply(now, PersonReply.Row(PersonReply.Path("lan", 2, 3, 11), true, 22, 2)), PersonReply.parse(answer, anna))
    }

    @Test fun parsingPicksThePersonOutOfTodaysWholeAnswer() {
        // Before the node knows `contact`, it answers with every person; the page takes only its own.
        val answer = json(JSONObject().put("id", ravi).put("reached_ms", 5),
            JSONObject().put("id", anna).put("path", JSONObject().put("over", "bluetooth").put("hops", JSONArray().put(1).put(1))))
        assertEquals(PersonReply.Row(PersonReply.Path("bluetooth", 1, 1, null), false, null, 0), PersonReply.parse(answer, anna).row)
        assertNull("nobody else's row is taken", PersonReply.parse(json(JSONObject().put("id", ravi)), anna).row)
    }

    @Test fun theFormatNoteFromTheNodeIsShownOnThePersonsPage() {
        fun withFormat(format: String) = PersonReply.parse(json(JSONObject().put("id", anna).put("format", format)), anna)
        assertEquals("older", withFormat("older").row?.format)
        assertEquals("newer", withFormat("newer").row?.format)
        assertNull(withFormat("soon").row?.format)
        val older = screen(input(reply = withFormat("older")))
        assertEquals("⁨Anna⁩ has an older Pathweft and needs to update.", older.notes().single { it.contains("older Pathweft") })
        val newer = screen(input(reply = withFormat("newer")))
        assertEquals("Update Pathweft to reach ⁨Anna⁩.", newer.notes().single { it.contains("Update Pathweft") })
        // A blocked person or a note-less row shows none.
        assertTrue(screen(input(reply = withFormat("older"), known = annaKnown.copy(blocked = true)))
            .notes().none { it.contains("Pathweft") })
        assertTrue(screen(input(reply = withFormat("soon"))).notes().none { it.contains("Pathweft") })
    }

    @Test fun parsingAnAnswerWithoutTheRowOrWithFieldsMissing() {
        // With `contact`, a blocked person or somebody who is no contact has no row.
        assertEquals(PersonReply(null, null), PersonReply.parse(JSONObject().put("people", JSONArray()), anna))
        assertEquals(PersonReply(null, null), PersonReply.parse(JSONObject(), anna))
        val bare = PersonReply.parse(json(JSONObject().put("id", anna).put("path", JSONObject())), anna)
        assertEquals(PersonReply.Row(PersonReply.Path("other", null, null, null), false, null, 0), bare.row)
        val fixed = PersonReply.parse(json(JSONObject().put("id", anna).put("path", JSONObject().put("over", "fixed"))), anna)
        assertEquals("fixed", fixed.row?.path?.over)
    }

    @Test fun parsingNullFields() {
        val answer = json(JSONObject().put("id", anna).put("reached_ms", JSONObject.NULL)
            .put("path", JSONObject().put("over", "bluetooth").put("hops", JSONArray().put(JSONObject.NULL).put(3)).put("since_ms", JSONObject.NULL)))
            .put("now_ms", JSONObject.NULL)
        val parsed = PersonReply.parse(answer, anna)
        assertNull(parsed.nowMs)
        assertEquals(PersonReply.Row(PersonReply.Path("bluetooth", null, 3, null), false, null, 0), parsed.row)
        val aware = PersonReply.parse(json(JSONObject().put("id", anna)
            .put("path", JSONObject().put("over", "direct_wifi").put("hops", JSONArray().put(1).put(1)).put("transport", "wifi_aware"))), anna)
        assertEquals(PersonReply.Path("direct_wifi", 1, 1, null, "wifi_aware"), aware.row?.path)
        val directNull = PersonReply.parse(json(JSONObject().put("id", anna)
            .put("path", JSONObject().put("over", "direct_wifi").put("hops", JSONArray().put(1).put(1)).put("transport", JSONObject.NULL))), anna)
        assertEquals(PersonReply.Path("direct_wifi", 1, 1, null, null), directNull.row?.path)
    }

    @Test fun aNodeWithoutTheFieldContactIsRecognised() {
        assertTrue(PersonReply.lacksContact("invalid request: unknown field `contact`, expected `watching` or `start`"))
        assertFalse(PersonReply.lacksContact("Start the network first"))
        assertFalse(PersonReply.lacksContact("unknown field `color`"))
    }

    // The top of the page: the state of the path.

    @Test fun anOpenPathSaysHowManyHopsAndWhenItWasFound() {
        val shown = screen(input())
        assertEquals("Anna", shown.title)
        assertEquals("Path open, 2 hops", shown.status().title)
        assertEquals(PersonTone.LIVE, shown.status().tone)
        assertEquals(listOf("Found 12:29, last answer 12:31"), shown.lines())
        assertEquals("Path open, 2 hops. Found 12:29, last answer 12:31", shown.status().description)
    }

    @Test fun thePathTitleSaysOnlyWhatTheHopsAllow() {
        fun title(fewest: Int?, most: Int?) = screen(input(reply(row(path(hops = fewest to most))))).status().title
        assertEquals("Path open, direct", title(1, 1))
        assertEquals("Path open, 2 hops", title(2, 2))
        assertEquals("Path open, 4 hops", title(4, 4))
        assertEquals("Path open, through other devices", title(2, 4))
        // One link or more are possible: the length is not said.
        assertEquals("Path open", title(1, 3))
        assertEquals("Path open", title(null, null))
        assertEquals("Path open", title(0, 0))
        // A most below the fewest counts as the fewest.
        assertEquals("Path open, 3 hops", title(3, 1))
        assertEquals("Path open, 2 hops", title(2, null))
    }

    @Test fun foundAndLastAnswerAreEachLeftOutWhenNotKnown() {
        assertEquals(listOf("Found 12:29"), screen(input(reply(row(path(), reached = null)))).lines())
        assertEquals(listOf("Last answer 12:31"), screen(input(reply(row(path(since = null))))).lines())
        assertEquals(emptyList<String>(), screen(input(reply(row(path(since = null), reached = null)))).lines())
    }

    @Test fun olderTimesAreYesterdayThenTheWeekdayThenTheDate() {
        fun line(found: String, answer: String) = screen(input(reply(row(path(since = ms(found)), reached = ms(answer))))).lines().single()
        assertEquals("Found yesterday, last answer 9:05", line("2026-12-15T23:59:00Z", "2026-12-16T09:05:00Z"))
        assertEquals("Found Monday, last answer yesterday", line("2026-12-14T08:00:00Z", "2026-12-15T08:00:00Z"))
        assertEquals("Found Dec 1, 2026, last answer Thursday", line("2026-12-01T08:00:00Z", "2026-12-10T08:00:00Z"))
    }

    @Test fun twelveHourClockAndTheTimeZone() {
        val twelve = screen(input(times = NetworkTimes(zone, Locale.ENGLISH, is24Hour = false))).lines().single()
        assertEquals("Found 12:29 PM, last answer 12:31 PM", twelve)
        // 23:30 in UTC is already the next day in Berlin, and 00:30 there is "today".
        val berlin = NetworkTimes(ZoneId.of("Europe/Berlin"), Locale.ENGLISH, is24Hour = true)
        val late = screen(input(reply(row(path(since = ms("2026-12-15T23:30:00Z")), reached = null)), times = berlin)).lines().single()
        assertEquals("Found 0:30", late)
    }

    @Test fun theNodesClockCountsForToday() {
        // The node's `now_ms` is the time of the answer; a phone whose own clock is a day ahead does not say "yesterday".
        val answer = PersonReply(ms("2026-12-16T12:32:00Z"), row(path(since = ms("2026-12-16T12:29:00Z"))))
        val shown = PersonModel.build(input(answer).copy(nowMs = ms("2026-12-17T12:32:00Z")), PersonXmlTexts, PageXmlTexts)
        assertEquals("Found 12:29, last answer 12:31", shown.lines().single())
    }

    @Test fun withoutAPathTheLastTimeTheSearchAndWhatWaits() {
        val away = screen(input(reply(row(null, looking = true, reached = ms("2026-12-16T09:40:00Z"), waiting = 2))))
        assertEquals("No path right now", away.status().title)
        assertEquals(PersonTone.INK, away.status().tone)
        assertEquals(listOf("Last reached 9:40", "Looking…", "2 messages waiting", "Waiting messages go out by themselves as soon as there is a path."), away.lines())
        assertEquals(PersonTone.ATTENTION, away.status().lines[2].second)
        assertTrue("no route without a path", away.all<PersonItem.Route>().isEmpty())
        val never = screen(input(reply(row(null, reached = null, waiting = 1))))
        assertEquals(listOf("Not reached yet", "1 message waiting", "Waiting messages go out by themselves as soon as there is a path."), never.lines())
        assertEquals(listOf("Not reached yet"), screen(input(reply(row(null, reached = null)))).lines())
    }

    @Test fun aRowThatTheNodeLeavesOutIsNoPathWithoutTimes() {
        val shown = screen(input(reply(null)))
        assertEquals("No path right now", shown.status().title)
        assertEquals(listOf("Not reached yet"), shown.lines())
    }

    @Test fun beforeTheFirstAnswerTheSearchIsAboutToBegin() {
        val shown = screen(input(null))
        assertEquals("Looking for a path…", shown.status().title)
        assertTrue(shown.lines().isEmpty())
    }

    @Test fun withTheNetworkOffOrStartingNothingIsClaimed() {
        val off = screen(input(null, running = false))
        assertEquals("Pathweft is off", off.status().title)
        assertEquals(listOf("Messages wait on this phone."), off.lines())
        assertEquals("Starting…", screen(input(null, running = false, starting = true)).status().title)
        // An answer that arrives after the network was switched off is not shown.
        assertEquals("Pathweft is off", screen(input(reply(), running = false)).status().title)
        assertTrue(screen(input(reply(), running = false)).all<PersonItem.Route>().isEmpty())
        // Writing still works: the message waits on this phone.
        assertEquals("Write to Anna", screen(input(null, running = false)).one<PersonItem.Write>().label)
    }

    @Test fun aFixedRouteIsSaidAndDrawnWithoutDevices() {
        val shown = screen(input(reply(row(path("fixed", null, null)))))
        assertEquals("Fixed route", shown.status().title)
        assertEquals(PersonTone.LIVE, shown.status().tone)
        assertEquals(listOf("Set by hand in Settings. Messages go that way."), shown.lines())
        assertEquals(listOf(PersonLeg(PersonLeg.Kind.PHONE, "This phone", PersonLeg.Link.OTHER, "Fixed route"), maybe, PersonLeg(PersonLeg.Kind.PERSON, "Anna")),
            shown.legs())
    }

    // The way from this phone to the person.

    @Test fun theRouteDrawsAnotherDeviceForTwoHops() {
        assertEquals(listOf(
            PersonLeg(PersonLeg.Kind.PHONE, "This phone", PersonLeg.Link.BLUETOOTH, "Bluetooth"),
            PersonLeg(PersonLeg.Kind.DEVICES, "Another device", note = "Passes your sealed messages on and can’t read them. Pathweft doesn’t know whose it is."),
            PersonLeg(PersonLeg.Kind.PERSON, "Anna"),
        ), screen(input()).legs())
    }

    @Test fun aDirectPathHasNothingInBetween() {
        val legs = screen(input(reply(row(path("lan", 1 to 1))))).legs()
        assertEquals(listOf(PersonLeg(PersonLeg.Kind.PHONE, "This phone", PersonLeg.Link.WIFI, "Same Wi-Fi"), PersonLeg(PersonLeg.Kind.PERSON, "Anna")), legs)
        val awareLegs = screen(input(reply(row(path("direct_wifi", 1 to 1, transport = "wifi_aware"))))).legs()
        assertEquals(listOf(PersonLeg(PersonLeg.Kind.PHONE, "This phone", PersonLeg.Link.WIFI, "Wi-Fi Aware"), PersonLeg(PersonLeg.Kind.PERSON, "Anna")), awareLegs)
        val directLegs = screen(input(reply(row(path("direct_wifi", 1 to 1, transport = "wifi_direct"))))).legs()
        assertEquals(listOf(PersonLeg(PersonLeg.Kind.PHONE, "This phone", PersonLeg.Link.WIFI, "Wi-Fi Direct"), PersonLeg(PersonLeg.Kind.PERSON, "Anna")), directLegs)
        val directWifiLegs = screen(input(reply(row(path("direct_wifi", 1 to 1))))).legs()
        assertEquals(listOf(PersonLeg(PersonLeg.Kind.PHONE, "This phone", PersonLeg.Link.WIFI, "Direct Wi-Fi"), PersonLeg(PersonLeg.Kind.PERSON, "Anna")), directWifiLegs)
        assertEquals(PersonLeg(PersonLeg.Kind.PHONE, "This phone", PersonLeg.Link.OTHER, "Another connection"),
            screen(input(reply(row(path("other", 1 to 1))))).legs().first())
    }

    @Test fun onlyTheDevicesThatEveryPathCrossesAreDrawn() {
        fun between(fewest: Int?, most: Int?) = screen(input(reply(row(path(hops = fewest to most))))).legs()
            .filter { it.kind == PersonLeg.Kind.DEVICES }
        val note = "They pass your sealed messages on and can’t read them. Pathweft doesn’t know whose they are."
        assertEquals(listOf(PersonLeg(PersonLeg.Kind.DEVICES, "2 other devices", note = note, rings = 2)), between(3, 3))
        // More than three are counted in the text, not drawn.
        assertEquals(listOf(PersonLeg(PersonLeg.Kind.DEVICES, "5 other devices", note = note, rings = 3)), between(6, 6))
        // When several lengths fit, the certain devices are drawn and the text gives no number.
        assertEquals(listOf(PersonLeg(PersonLeg.Kind.DEVICES, "Other devices", note = note, rings = 2)), between(3, 5))
        assertEquals(listOf(PersonLeg(PersonLeg.Kind.DEVICES, "Other devices", note = note, rings = 1)), between(2, 4))
        // A path that could be direct, or whose length is not known, is not drawn as a direct one: devices may be in
        // between, without a ring.
        assertEquals(listOf(maybe), between(1, 3))
        assertEquals(listOf(maybe), between(null, null))
        assertEquals(listOf(maybe), between(0, 0))
        assertEquals(0, maybe.rings)
        assertTrue(between(1, 1).isEmpty())
    }

    private val maybe = PersonLeg(PersonLeg.Kind.DEVICES, "", note = "Other devices may be in between", rings = 0)

    // Write, the safety code, the facts.

    @Test fun writeIsThereForAContactWhoIsNotBlocked() {
        assertEquals("Write to Anna", screen(input()).one<PersonItem.Write>().label)
        assertTrue(screen(input(known = annaKnown.copy(blocked = true))).all<PersonItem.Write>().isEmpty())
        assertTrue(screen(input(known = PersonInput.Known(null, null, false))).all<PersonItem.Write>().isEmpty())
    }

    @Test fun theSafetyCodeIsShownInGroupsAndSpokenDigitByDigit() {
        val code = screen(input()).one<PersonItem.Code>()
        assertEquals("Safety code", code.title)
        assertEquals(listOf("66537", "40946", "69018", "36066", "19702", "37685"), code.groups)
        assertEquals("Compare it when you meet. If Anna sees the same digits, you are really writing to Anna.", code.text)
        assertTrue(code.description, code.description.startsWith("Safety code: 6 6 5 3 7, 4 0 9 4 6, 6 9 0 1 8, 3 6 0 6 6, 1 9 7 0 2, 3 7 6 8 5. Compare"))
    }

    @Test fun theSafetyCodeWhileItIsReadFailedOrMissing() {
        assertEquals("Looking it up…", screen(input(code = PersonSafetyCode.Loading)).one<PersonItem.Code>().text)
        assertEquals("Looking it up…", screen(input(code = PersonSafetyCode.Unknown)).one<PersonItem.Code>().text)
        val failed = screen(input(code = PersonSafetyCode.Failed("invalid key"))).one<PersonItem.Code>()
        assertEquals("It could not be read: invalid key", failed.text)
        assertTrue(failed.groups.isEmpty())
        val unknown = screen(input(known = PersonInput.Known(null, null, true))).one<PersonItem.Code>()
        assertEquals("There is none, because ${SavedMessages.shortId(anna)} is not among your contacts.", unknown.text)
        assertEquals("Safety code. " + unknown.text, unknown.description)
    }

    @Test fun theAppsThatMayReachThePersonStartWithTheChat() {
        assertEquals("Apps that may reach Anna", screen(input()).fact("apps").title)
        assertEquals("Chat, Weather Notes", screen(input()).fact("apps").text)
        assertEquals("Chat", screen(input(apps = emptyList())).fact("apps").text)
        assertEquals("Chat", screen(input(apps = null)).fact("apps").text)
        assertEquals("None while Anna is blocked", screen(input(known = annaKnown.copy(blocked = true))).fact("apps").text)
        assertEquals("None", screen(input(known = PersonInput.Known(null, null, false))).fact("apps").text)
    }

    @Test fun blockAndUnblock() {
        assertEquals(PersonItem.Block("block", "Block Anna", PersonAction.BLOCK), screen(input()).one<PersonItem.Block>())
        val blocked = screen(input(known = annaKnown.copy(blocked = true)))
        assertEquals(PersonItem.Block("block", "Unblock Anna", PersonAction.UNBLOCK), blocked.one<PersonItem.Block>())
        assertEquals("Blocked", blocked.status().title)
        assertEquals(PersonTone.ATTENTION, blocked.status().tone)
        assertEquals(listOf("Messages from Anna are dropped before any app sees them, with no receipt. Nothing can be sent to them."), blocked.lines())
        // Nothing about keys or paths while blocked: the node does not deliver either way.
        assertTrue(blocked.all<PersonItem.Route>().isEmpty())
        assertTrue(blocked.all<PersonItem.Fact>().none { it.key == "keys" })
    }

    @Test fun somebodyWhoIsNoContactCanBeUnblockedAndReported() {
        val stranger = screen(input(known = PersonInput.Known(null, null, true)))
        assertEquals(SavedMessages.shortId(anna), stranger.title)
        assertEquals("Blocked", stranger.status().title)
        // A blocked group member who is no contact: only their group messages reach this phone, and those are hidden.
        assertEquals(listOf("Their messages in your groups are hidden here. They are not told."), stranger.lines())
        assertEquals("None", stranger.fact("apps").text)
        assertEquals(listOf(PersonAction.REPORT to "Report"), stranger.menu)
        assertEquals("Unblock ${SavedMessages.shortId(anna)}", stranger.one<PersonItem.Block>().label)
        val gone = screen(input(known = PersonInput.Known(null, null, false)))
        assertEquals("Not among your contacts", gone.status().title)
        assertEquals(listOf("Their card has to be added before you can write to them."), gone.lines())
    }

    @Test fun theMenuOffersRenameMailboxAndReportForAContact() {
        assertEquals(listOf(PersonAction.RENAME to "Rename", PersonAction.MAILBOX to "Mailbox drop-off", PersonAction.REPORT to "Report"),
            screen(input()).menu)
        assertEquals(screen(input()).menu, screen(input(known = annaKnown.copy(blocked = true))).menu)
        // E-66: a contact, also a blocked one, can be deleted; somebody who is no contact cannot.
        val delete = input().copy(deleteLabel = "Delete contact")
        assertEquals(PersonAction.DELETE to "Delete contact", PersonModel.build(delete, PersonXmlTexts, PageXmlTexts).menu.last())
        assertEquals(PersonAction.DELETE, PersonModel.build(delete.copy(known = annaKnown.copy(blocked = true)), PersonXmlTexts, PageXmlTexts).menu.last().first)
        assertEquals(listOf(PersonAction.REPORT), PersonModel.build(delete.copy(known = PersonInput.Known(null, null, true)), PersonXmlTexts, PageXmlTexts).menu.map { it.first })
    }

    @Test fun beforeThePersonIsReadOnlyTheNameAndReportAreThere() {
        val shown = screen(input(known = null))
        assertEquals(SavedMessages.shortId(anna), shown.title)
        assertTrue(shown.items.isEmpty())
        assertEquals(listOf(PersonAction.REPORT to "Report"), shown.menu)
    }

    @Test fun aNameOfOnlySpacesIsTheShortId() {
        assertEquals(SavedMessages.shortId(anna), screen(input(known = annaKnown.copy(name = "  "))).title)
    }

    // The internet card under Write (D-95): one card per bridge state, replacing the old D-77 row.

    private fun internet(state: String?, enabled: Boolean = true, hosts: String? = null, notice: String? = null) =
        PersonInput.InternetCardInput(state, enabled, hosts, notice)

    private fun PersonScreen.internetCard() = all<PersonItem.InternetCard>().single()

    @Test fun theActiveCardIsAPlainRowWithStop() {
        val shown = screen(input(internet = internet("active")))
        assertEquals(PersonItem.InternetCard("internet", "Internet", "On · renews by itself", "Stop",
            PersonAction.STOP_INTERNET, plain = true), shown.internetCard())
        // Right under Write, before the safety code.
        val keys = shown.items.map { it.key }
        assertTrue(keys.toString(), keys.indexOf("write") < keys.indexOf("internet") && keys.indexOf("internet") < keys.indexOf("code"))
    }

    @Test fun eachBridgeStateHasItsCard() {
        assertEquals(PersonItem.InternetCard("internet", "Setting up Internet…",
            "Usually a few seconds. Nearby chat works meanwhile.", null, null),
            screen(input(internet = internet("setting_up"))).internetCard())
        assertEquals(PersonItem.InternetCard("internet", "Also chat over the internet",
            "Sets itself up when Anna turns on Internet and you are near each other. An older Pathweft needs an update first.",
            null, null), screen(input(internet = internet("waiting_for_contact"))).internetCard())
        assertEquals(PersonItem.InternetCard("internet", "Anna uses other relays", "nos.lol, nostr.mom", "Review",
            PersonAction.INTERNET_REVIEW), screen(input(internet = internet("needs_relay_consent", hosts = "nos.lol, nostr.mom"))).internetCard())
        assertEquals(PersonItem.InternetCard("internet", "Reaching Anna over the internet is stopped", "", "Set up",
            PersonAction.INTERNET_SETUP), screen(input(internet = internet("stopped"))).internetCard())
        assertEquals(PersonItem.InternetCard("internet", "Also chat over the internet",
            "Sets itself up when you are near each other. Far apart? Send an invite.", "Send invite",
            PersonAction.INTERNET_INVITE), screen(input(internet = internet("not_in_reach"))).internetCard())
    }

    @Test fun stoppedSaysInTheCardWhenNothingCouldBeSent() {
        val notice = "Nothing could be sent now. Try again when you are near each other."
        assertEquals(notice, screen(input(internet = internet("stopped", notice = notice))).internetCard().text)
    }

    @Test fun noBridgeRowMeansNotInReachWhenOnAndTurnOnWhenOff() {
        assertEquals(PersonAction.INTERNET_INVITE,
            screen(input(internet = internet(null, enabled = true))).internetCard().action)
        val off = screen(input(internet = internet(null, enabled = false))).internetCard()
        assertEquals(PersonItem.InternetCard("internet", "Also chat over the internet", "Turns on Internet in Pathweft first.",
            "Turn on", PersonAction.INTERNET_TURN_ON), off)
        assertEquals(off, screen(input(internet = internet("active", enabled = false))).internetCard())
        assertEquals(off, screen(input(internet = internet("stopped", enabled = false))).internetCard())
    }

    @Test fun noCardForBlockedNoContactOrUnknownState() {
        assertTrue(screen(input(known = annaKnown.copy(blocked = true), internet = internet("active")))
            .all<PersonItem.InternetCard>().isEmpty())
        assertTrue(screen(input(known = PersonInput.Known(null, null, false), internet = internet("not_in_reach")))
            .all<PersonItem.InternetCard>().isEmpty())
        assertTrue(screen(input(internet = internet("waiting_for_them"))).all<PersonItem.InternetCard>().isEmpty())
        assertTrue(screen(input()).all<PersonItem.InternetCard>().isEmpty())
    }

    @Test fun theOrderOfThePage() {
        assertEquals(listOf("status", "route", "write", "pages", "code", "keys", "apps", "block"), screen(input()).items.map { it.key })
        assertEquals(listOf("status", "code", "apps", "block"), screen(input(known = annaKnown.copy(blocked = true))).items.map { it.key })
    }

    @Test fun pagesRowUnderWriteShowsTheCountOrNothingAndIsHiddenWhenBlocked() {
        val nowMs = now
        fun shelf(pages: List<PageShelfEntry>, heard: Long? = nowMs) = PageShelf("anna", "ab".repeat(32), heard, pages, null, 1)
        val two = screen(input(pages = shelf(listOf(
            PageShelfEntry("", "One", 1, nowMs, 0, false, 1),
            PageShelfEntry("b", "Two", 2, nowMs, 0, false, 0),
            PageShelfEntry("c", "Gone", 1, nowMs, 0, true, 0),
        ))))
        assertEquals(PersonItem.Pages("pages", "Pages", "2 pages"), two.one<PersonItem.Pages>())
        assertEquals("1 page", screen(input(pages = shelf(listOf(
            PageShelfEntry("", "One", 1, nowMs, 0, false, 1),
        )))).one<PersonItem.Pages>().line)
        assertEquals("No pages for contacts", screen(input(pages = shelf(emptyList()))).one<PersonItem.Pages>().line)
        assertNull("empty when never heard", screen(input(pages = shelf(emptyList(), heard = null))).one<PersonItem.Pages>().line)
        assertNull("empty when never read", screen(input(pages = null)).one<PersonItem.Pages>().line)
        assertTrue(screen(input(known = annaKnown.copy(blocked = true), pages = shelf(listOf(
            PageShelfEntry("", "One", 1, nowMs, 0, false, 1))))).all<PersonItem.Pages>().isEmpty())
        assertTrue(screen(input(known = PersonInput.Known(null, null, false), pages = shelf(listOf(
            PageShelfEntry("", "One", 1, nowMs, 0, false, 1))))).all<PersonItem.Pages>().isEmpty())
        val keys = screen(input(pages = shelf(emptyList()))).items.map { it.key }
        assertTrue(keys.indexOf("write") < keys.indexOf("pages"))
        val rows = File("src/main/java/org/estudely/pathweft/PersonRows.kt").readText()
        assertTrue(rows.contains("R.id.person_pages"))
        assertTrue(rows.contains("PersonAction.PAGES"))
        val activity = File("src/main/java/org/estudely/pathweft/PersonActivity.kt").readText()
        assertTrue(activity.contains("PersonPagesActivity::class.java"))
        assertTrue(activity.contains("PageNodeHolder.node().shelf(person)"))
        assertTrue(File("src/main/AndroidManifest.xml").readText().contains(".PersonPagesActivity"))
    }

    // Whether keys change as you write.

    private fun session(session: String = "established", conversation: String = "secure", strict: Boolean = false,
                        request: RestartRequest? = null, pending: PendingRestart? = null, silent: Boolean = false,
                        restarts: List<RestartMark> = emptyList()) =
        SessionsView(true, listOf(SessionRow(anna, conversation, session, strict, request, pending, silent, restarts)))

    @Test fun keysChangeAsTheSessionSays() {
        fun keys(input: PersonInput) = screen(input).fact("keys")
        assertEquals("Encryption", keys(input()).title)
        assertEquals("Keys change as you write (experimental)", keys(input(sessions = session())).text)
        assertEquals("Keys change as you write (experimental). The new keys count once Anna answers.", keys(input(sessions = session("started"))).text)
        assertEquals("Keys change as you write (experimental). New keys start with the next message.", keys(input(sessions = session("none"))).text)
        assertEquals("Keys start to change once messages have gone both ways (experimental).",
            keys(input(sessions = session("none", "plain"))).text)
        // Stopped, or the rows not read yet: that keys change is all that is known.
        assertEquals("Keys change as you write (experimental)", keys(input(running = false, sessions = session("none", "plain"))).text)
        assertEquals("Keys change as you write (experimental)", keys(input()).text)
    }

    @Test fun theStrictChoiceIsThereOnlyWithTheNodesRow() {
        val strict = screen(input(sessions = session(strict = true))).one<PersonItem.Strict>()
        assertEquals(PersonItem.Strict("strict", "Ask me before new keys are used",
            "If Anna’s phone starts new keys, for example after a reinstall, its messages wait for your answer.", true, "On"), strict)
        assertEquals("Off", screen(input(sessions = session())).one<PersonItem.Strict>().state)
        assertEquals("New keys from Anna’s phone are accepted by themselves.", screen(input(sessions = session())).one<PersonItem.Strict>().text)
        assertTrue(screen(input()).all<PersonItem.Strict>().isEmpty())
        assertTrue(screen(input(running = false, sessions = session())).all<PersonItem.Strict>().isEmpty())
        // Another person's row says nothing about Anna.
        val other = SessionsView(true, listOf(SessionRow(ravi, "secure", "established", true, null, null, false, emptyList())))
        assertTrue(screen(input(sessions = other)).all<PersonItem.Strict>().isEmpty())
    }

    @Test fun aWaitingRestartRequestAsksForAnAnswer() {
        val waiting = screen(input(sessions = session(strict = true, request = RestartRequest("fallback", ms("2026-12-16T11:00:00Z"), false))))
        assertEquals(PersonItem.Need("restart-request", "Anna’s phone asks to start new keys. Compare the safety code before you answer.",
            "Answer", PersonAction.ANSWER_RESTART), waiting.one<PersonItem.Need>())
        assertEquals(listOf("The first messages on the new keys were protected only like ordinary sealed messages."), waiting.notes())
        val keys = waiting.items.map { it.key }
        assertTrue(keys.toString(), keys.indexOf("keys") < keys.indexOf("restart-request") && keys.indexOf("restart-request") < keys.indexOf("strict"))
        val approved = screen(input(sessions = session(request = RestartRequest("hello", ms("2026-12-16T11:00:00Z"), true))))
        assertTrue(approved.all<PersonItem.Need>().isEmpty())
        assertEquals(listOf("You approved new keys (asked 11:00). Their messages arrive when Anna’s phone sends again."), approved.notes())
    }

    @Test fun anUnconfirmedRestartAndSilenceAreSaid() {
        val shown = screen(input(sessions = session(pending = PendingRestart("hello", ms("2026-12-15T10:00:00Z")), silent = true)))
        assertEquals(listOf("Anna’s phone started new keys yesterday. Not confirmed yet.",
            "Your last 20 messages on these keys had no answer. Anna’s phone may be off, or may not change keys any more. Nothing switches back by itself."),
            shown.notes())
        assertEquals(PersonTone.ATTENTION, shown.all<PersonItem.Note>().single { it.key == "peer-silent" }.tone)
    }

    @Test fun theHistoryOfNewKeysNewestFirstWithAdvice() {
        val shown = screen(input(sessions = session(restarts = listOf(
            RestartMark(anna, 1, ms("2026-12-10T08:00:00Z"), "confirmed", "fallback"),
            RestartMark(anna, 2, ms("2026-12-16T09:00:00Z"), "lost", null),
        ))))
        assertEquals(listOf(
            "Keys lost 9:00. New ones start with the next message.",
            "New keys Thursday, after Anna’s phone proved it holds them. The first messages on the new keys were protected only like ordinary sealed messages.",
            "If you did not expect new keys, check with Anna in person or by a voice call.",
        ), shown.notes())
        // Only lost keys: nothing to check with the person.
        val lost = screen(input(sessions = session(restarts = listOf(RestartMark(anna, 1, ms("2026-12-16T09:00:00Z"), "lost", null)))))
        assertEquals(listOf("Keys lost 9:00. New ones start with the next message."), lost.notes())
    }

    @Test fun everyItemHasItsOwnKey() {
        val shown = screen(input(reply(row(path(hops = 3 to 3))), sessions = session(strict = true,
            request = RestartRequest("fallback", 1, false), pending = PendingRestart(null, 2), silent = true,
            restarts = listOf(RestartMark(anna, 1, 3, "confirmed", "fallback"), RestartMark(anna, 1, 4, "lost", null)))))
        val keys = shown.items.map { it.key }
        assertEquals(keys.toString(), keys.size, keys.toSet().size)
    }

    // The list of people.

    private fun entry(id: String, name: String?, blocked: Boolean = false, key: String? = "k$id") =
        ContactBlocks.Entry(id, key, name, blocked, false)

    private val member = "Not among your contacts. Their messages in your groups are hidden here. They are not told."

    @Test fun theListShowsThePeopleThenTheBlockedOnes() {
        val items = PersonModel.people(ContactBlocks.Sections(
            active = listOf(entry(anna, "Anna"), entry(ravi, null)),
            blocked = listOf(entry(id(3), "Meera", blocked = true), entry(id(4), null, blocked = true, key = null),
                entry(id(5), "Ravi", blocked = true, key = null)),
        ), problem = null, PersonXmlTexts)
        // Somebody who is no contact, named from a group: with the start of their ID, as the group's page shows them.
        val ravi5 = "Ravi · ${SavedMessages.shortId(id(5))}"
        assertEquals(listOf(
            PersonModel.PeopleItem.Person("person:$anna", anna, "Anna", null, "Anna"),
            PersonModel.PeopleItem.Person("person:$ravi", ravi, SavedMessages.shortId(ravi), null, SavedMessages.shortId(ravi)),
            PersonModel.PeopleItem.Heading("blocked", "Blocked"),
            PersonModel.PeopleItem.Note("blocked-note", "Messages from blocked contacts are dropped before any app sees them, with no receipt."),
            PersonModel.PeopleItem.Person("blocked:${id(3)}", id(3), "Meera", null, "Meera, blocked"),
            PersonModel.PeopleItem.Person("blocked:${id(4)}", id(4), SavedMessages.shortId(id(4)), member,
                "${SavedMessages.shortId(id(4))}, blocked. $member"),
            PersonModel.PeopleItem.Person("blocked:${id(5)}", id(5), ravi5, member, "$ravi5, blocked. $member"),
        ), items)
        assertEquals("Anna", PersonModel.name(anna, PersonInput.Known("k", "Anna", false)))
        assertEquals(ravi5, PersonModel.name(id(5), PersonInput.Known(null, "Ravi", true)))
        assertEquals(SavedMessages.shortId(id(5)), PersonModel.name(id(5), PersonInput.Known(null, " ", true)))
    }

    @Test fun anEmptyListSaysHowToAddSomebodyAndAProblemComesFirst() {
        val empty = PersonModel.people(ContactBlocks.Sections(emptyList(), emptyList()), null, PersonXmlTexts)
        assertEquals(listOf(PersonModel.PeopleItem.Note("empty", "Nobody added yet. Meet in person and scan each other’s code.")), empty)
        val problem = PersonModel.people(ContactBlocks.Sections(listOf(entry(anna, "Anna")), emptyList()), "old key", PersonXmlTexts)
        assertEquals(PersonModel.PeopleItem.Note("problem", "old key"), problem.first())
        assertEquals(2, problem.size)
    }

    @Test fun onlyBlockedStrangersStillSayThatNobodyWasAdded() {
        val items = PersonModel.people(ContactBlocks.Sections(emptyList(), listOf(entry(anna, null, blocked = true, key = null))), null, PersonXmlTexts)
        assertEquals(listOf("empty", "blocked", "blocked-note", "blocked:$anna"), items.map { it.key })
        assertEquals("Nobody added yet. Meet in person and scan each other’s code.", (items.first() as PersonModel.PeopleItem.Note).text)
    }

    // What the page asks the node.

    @Test fun thePageAsksAboutOnePersonAndHasTheNodeLookForThem() {
        val asked = PersonModel.ask(anna, annaKnown, front = true, running = true, reading = false, nodeKnowsContact = true)
        assertEquals(JSONObject().put("contact", anna).put("watching", true).toString(), asked.toString())
    }

    @Test fun aNodeWithoutContactIsAskedWithoutWatching() {
        // It would look for everybody; a page about one person must not make it.
        assertEquals("{}", PersonModel.ask(anna, annaKnown, front = true, running = true, reading = false, nodeKnowsContact = false).toString())
    }

    @Test fun nothingIsAskedAwayStoppedWhileReadingOrAboutSomebodyBlockedOrNoContact() {
        fun ask(known: PersonInput.Known? = annaKnown, front: Boolean = true, running: Boolean = true, reading: Boolean = false) =
            PersonModel.ask(anna, known, front, running, reading, nodeKnowsContact = true)
        assertNull("the page left the front", ask(front = false))
        assertNull("the network is off", ask(running = false))
        assertNull("the person is being read again, after a block", ask(reading = true))
        assertNull("blocked", ask(known = annaKnown.copy(blocked = true)))
        assertNull("no contact", ask(known = PersonInput.Known(null, null, false)))
        assertNull("not read yet", ask(known = null))
    }

    // When the person cannot be read, and the mailbox.

    @Test fun aReadThatFailedIsSaidInsteadOfAnEmptyPage() {
        val shown = PersonModel.build(input(known = null).copy(failed = "Pathweft is busy. Try again."), PersonXmlTexts, PageXmlTexts)
        assertEquals(listOf("status"), shown.items.map { it.key })
        assertEquals("Your people could not be read: Pathweft is busy. Try again.", shown.status().title)
        assertEquals(PersonTone.ATTENTION, shown.status().tone)
        // Report needs only the ID, so the menu offers it all the same.
        assertEquals(listOf(PersonAction.REPORT to "Report"), shown.menu)
        // Once the person was read, an old failure says nothing.
        assertEquals("Path open, 2 hops", PersonModel.build(input().copy(failed = "old"), PersonXmlTexts, PageXmlTexts).status().title)
    }

    @Test fun aMailboxLabelIsSaidBeforeBlockAndWhileItIsRemoved() {
        val active = screen(input(known = annaKnown.copy(hasMailboxLabel = true)))
        assertEquals(PersonItem.Note("mailbox", "Mailbox label active: Anna can leave messages for you at your relay. Blocking removes it."),
            active.all<PersonItem.Note>().single { it.key == "mailbox" })
        assertEquals(listOf("status", "route", "write", "pages", "code", "keys", "apps", "mailbox", "block"), active.items.map { it.key })
        assertTrue(screen(input()).all<PersonItem.Note>().none { it.key == "mailbox" })
        val blocked = screen(input(known = annaKnown.copy(blocked = true, hasMailboxLabel = true)))
        assertEquals(listOf("Messages from Anna are dropped before any app sees them, with no receipt. Nothing can be sent to them.",
            "Their mailbox label is being removed at your relay; the node keeps trying until it answers."), blocked.lines())
        assertTrue(blocked.all<PersonItem.Note>().none { it.key == "mailbox" })
    }

    @Test fun aListWhoseAddedPeopleAreAllBlockedSaysSo() {
        val items = PersonModel.people(ContactBlocks.Sections(emptyList(), listOf(entry(anna, "Anna", blocked = true))), null, PersonXmlTexts)
        assertEquals(PersonModel.PeopleItem.Note("empty", "Everybody you added is blocked."), items.first())
    }

    @Test fun aFailedReadOfTheListIsSaidAboveWhatWasReadBefore() {
        val before = ContactBlocks.Sections(listOf(entry(anna, "Anna")), emptyList())
        val items = PersonModel.people(before, null, PersonXmlTexts, failed = "Pathweft is busy. Try again.")
        assertEquals(listOf("failed", "person:$anna"), items.map { it.key })
        assertEquals(PersonModel.PeopleItem.Note("failed", "Your people could not be read: Pathweft is busy. Try again."), items.first())
        // Nothing read yet: only the sentence, and nobody is called missing.
        assertEquals(listOf("failed"), PersonModel.people(null, null, PersonXmlTexts, failed = "x").map { it.key })
    }

    // The texts.

    @Test fun everyTextHasItsEntryInTheResources() {
        assertEquals("a text in the table for each id", PersonMsg.values().toSet(), PERSON_STRINGS.keys)
        assertEquals(PersonPlural.values().toSet(), PERSON_PLURALS.keys)
        val strings = R.string::class.java.fields.associate { it.getInt(null) to it.name }
        val plurals = R.plurals::class.java.fields.associate { it.getInt(null) to it.name }
        for ((id, resource) in PERSON_STRINGS) assertEquals("person_" + id.name.lowercase(), strings[resource])
        for ((id, resource) in PERSON_PLURALS) assertEquals("person_" + id.name.lowercase(), plurals[resource])
        for (id in PersonMsg.values()) assertTrue(id.name, PersonXmlTexts.has("person_" + id.name.lowercase()))
        for (id in PersonPlural.values()) assertTrue(id.name, PersonXmlTexts.has("person_" + id.name.lowercase()))
        // Nothing in the file is left without a use, except what the activities write themselves.
        val used = PersonMsg.values().map { "person_" + it.name.lowercase() } + PersonPlural.values().map { "person_" + it.name.lowercase() }
        assertEquals(setOf("person_back", "person_more", "person_people_title", "person_block_title", "person_unblock_title",
            "person_safety_code_unavailable"),
            PersonXmlTexts.names() - used.toSet())
    }

    @Test fun blockErrorDoesNotShowThePersonAsUnblockedAndReadsTheRealStateAgain() {
        assertTrue(blockedAfterChange("contact_block", true)!!)
        // A block can be saved and still return an error: show blocked until the real state is read.
        assertTrue(blockedAfterChange("contact_block", false)!!)
        assertFalse(blockedAfterChange("contact_unblock", true)!!)
        assertNull(blockedAfterChange("contact_unblock", false))
        assertNull(blockedAfterChange("contact_rename", false))
        val page = File("src/main/java/org/estudely/pathweft/PersonActivity.kt").readText()
        assertTrue(page.contains("blockedAfterChange(operation, ok)"))
        assertTrue(page.contains("if (!ok) refresh()"))
    }

    @Test fun safetyCodeMarkRowIsQuietAndOptionalAndAbsentForOlderContacts() {
        val unchecked = screen(input(safetyCode = SafetyCodeMarks.State.UNCHECKED))
        val row = unchecked.one<PersonItem.SafetyCodeMark>()
        assertEquals("Safety code not checked yet", row.text)
        assertEquals("Check", row.button)
        assertEquals(PersonAction.CHECK_SAFETY_CODE, row.action)
        val checked = screen(input(safetyCode = SafetyCodeMarks.State.CHECKED))
        val done = checked.one<PersonItem.SafetyCodeMark>()
        assertEquals("Safety code checked", done.text)
        assertNull(done.button)
        assertNull(done.action)
        val older = screen(input(safetyCode = null))
        assertTrue(older.all<PersonItem.SafetyCodeMark>().isEmpty())
        // A blocked person shows no mark row either.
        val blocked = screen(input(known = PersonInput.Known(key, "Anna", blocked = true, hasMailboxLabel = false),
            safetyCode = SafetyCodeMarks.State.UNCHECKED))
        assertTrue(blocked.all<PersonItem.SafetyCodeMark>().isEmpty())
    }

    @Test fun noTextGuessesWhetherThePersonIsAManOrAWoman() {
        val words = Regex("\\b(he|she|him|her|his|hers)\\b", RegexOption.IGNORE_CASE)
        val file = File("src/main/res/values/person.xml").readText().replace(Regex("<!--.*?-->", RegexOption.DOT_MATCHES_ALL), "")
        assertNull(words.find(file)?.value)
    }
}
