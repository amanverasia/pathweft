package org.estudely.pathweft

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotEquals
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

/** The texts the chat really shows: read from the resource files, so a change there is seen here. */
internal object ChatXmlTexts : ChatTexts {
    private val strings = HashMap<String, String>()
    private val plurals = HashMap<String, Map<String, String>>()
    val ownStrings = HashSet<String>()

    init {
        for (file in listOf("chat_screen.xml", "groups.xml", "chat.xml", "links.xml")) {
            val root = DocumentBuilderFactory.newInstance().newDocumentBuilder().parse(File("src/main/res/values/$file")).documentElement
            for (index in 0 until root.childNodes.length) {
                val node = root.childNodes.item(index) as? Element ?: continue
                val name = node.getAttribute("name")
                if (file == "chat_screen.xml") ownStrings += name
                when (node.tagName) {
                    "string" -> strings[name] = node.textContent.replace("\\'", "'")
                    "plurals" -> plurals[name] = (0 until node.childNodes.length)
                        .mapNotNull { node.childNodes.item(it) as? Element }.associate { it.getAttribute("quantity") to it.textContent }
                }
            }
        }
    }

    fun has(name: String) = name in strings || name in plurals

    override fun text(id: ChatMsg, vararg args: Any): String = String.format(Locale.ENGLISH, strings.getValue(chatTextName(id)), *args)
    override fun plural(id: ChatPlural, count: Int, vararg args: Any): String =
        String.format(Locale.ENGLISH, plurals.getValue(chatPluralName(id)).getValue(if (count == 1) "one" else "other"), *args)
}

class ChatModelTest {
    private val zone = ZoneId.of("UTC")
    private fun ms(text: String) = Instant.parse(text).toEpochMilli()
    /** Wednesday 16 December 2026, 12:32. */
    private val now = ms("2026-12-16T12:32:00Z")
    private val times = ChatTimes(zone, Locale.ENGLISH, is24Hour = true)

    private fun id(n: Int) = "%064x".format(n)
    private val me = id(9)
    private val anna = id(1)
    private val ravi = id(2)
    private val meera = id(3)
    private val jonas = id(4)
    private val group = id(7)
    private val names = mapOf(anna to "Anna", ravi to "Ravi", meera to "Meera", jonas to "Jonas")

    private fun personal(
        page: GroupChat.Page? = GroupChat.Page(emptyList(), null), person: ChatPersonReach? = null, running: Boolean = true,
        opened: Set<String> = emptySet(), older: Boolean = false, newer: Boolean = false, is24Hour: Boolean = true,
        paging: Boolean = false, photos: List<PhotoItem> = emptyList(), photoUntilMs: Long = Long.MAX_VALUE,
    ) = ChatModel.build(ChatInput(id = anna, group = false, name = "Anna", me = me, names = names, page = page, running = running,
        person = person, opened = opened, older = older, newer = newer, paging = paging, nowMs = now,
        times = ChatTimes(zone, Locale.ENGLISH, is24Hour), internet = InternetModel(), photos = photos,
        photoUntilMs = photoUntilMs), ChatXmlTexts)

    /** The node said that Anna has no path now. */
    private val noPath = ChatPersonReach(null, false, null)

    private fun inGroup(
        page: GroupChat.Page? = GroupChat.Page(emptyList(), null), members: ChatGroupReach? = null, opened: Set<String> = emptySet(),
        alone: Boolean = false, earlier: Int = 0, older: Boolean = false, newer: Boolean = false, holdHint: Boolean = false,
        internet: InternetModel = InternetModel(), photos: List<PhotoItem> = emptyList(), photoUntilMs: Long = Long.MAX_VALUE,
    ) = ChatModel.build(ChatInput(id = group, group = true, name = "Lake trip", me = me, names = names, page = page, running = true,
        members = members, opened = opened, alone = alone, nowMs = now, times = times, earlier = earlier, older = older,
        newer = newer, internet = internet, holdHint = holdHint, photos = photos, photoUntilMs = photoUntilMs), ChatXmlTexts)

    private fun returnedChat(gaps: String? = null): List<String> {
        val result = JSONObject().put("messages", org.json.JSONArray().apply {
            for (n in 1..3) put(JSONObject().put("kind", "message").put("message_id", "m$n")
                .put("author", anna).put("text", "Message $n"))
        })
        if (gaps != null) result.put("return_gaps", org.json.JSONArray(gaps))
        val items = inGroup(GroupChat.page(result, 0)).items
        assertEquals(items.size, items.map { it.key }.distinct().size)
        return items.map {
            when (it) {
                is ChatItem.Say -> it.id
                is ChatItem.Note -> {
                    assertEquals(ChatXmlTexts.text(ChatMsg.RETURN_GAP), it.text)
                    "gap"
                }
                else -> error("Unexpected chat row")
            }
        }
    }

    @Test fun noReturnLeavesChatAlone() {
        assertEquals(listOf("m1", "m2", "m3"), returnedChat())
    }

    @Test fun returnSeparatesOldAndNewMessages() {
        assertEquals(listOf("m1", "gap", "m2", "m3"), returnedChat("[1]"))
    }

    @Test fun eachReturnGetsItsOwnRowEvenWithoutMessagesBetweenReturns() {
        assertEquals(listOf("m1", "gap", "m2", "gap", "m3"), returnedChat("[1,2]"))
        assertEquals(listOf("m1", "gap", "gap", "m2", "m3"), returnedChat("[1,1]"))
    }

    @Test fun returnBeforeAnyNewPostIsAtTheEnd() {
        assertEquals(listOf("m1", "m2", "m3", "gap"), returnedChat("[3]"))
    }

    // Photos among the texts by created_ms (review point 1).

    private fun photo(id: String, mine: Boolean, createdMs: Long) =
        PhotoItem(id, mine, if (mine) "Anna" else "Anna", PhotoStatus.SENT, 100, 800, 600, createdMs = createdMs)

    private fun kinds(items: List<ChatItem>): List<String> = items.map {
        when (it) {
            is ChatItem.Say -> "say:${it.id}"
            is ChatItem.Photo -> "photo:${it.id}"
            is ChatItem.Note -> "note:${it.key}"
            else -> "other:${it.key}"
        }
    }

    @Test fun photosStandAmongTextsByTheirTime() {
        val t0 = ms("2026-12-16T12:00:00Z")
        val p = page(
            message("m1", me, "2026-12-16T12:00:00Z"),
            message("m2", anna, "2026-12-16T12:10:00Z"),
            message("m3", me, "2026-12-16T12:20:00Z"),
        )
        val items = personal(page = p, older = true, photos = listOf(
            photo("pa", false, t0 + 1_300_000),         // newer than the last text: still this (newest) page
            photo("pb", true, t0 + 60_000),           // between m1 and m2
            photo("pc", false, t0 + 900_000),         // between m2 and m3
            photo("pz", false, 0),                    // no time: at the end, as before
            photo("before", false, t0 - 60_000),      // older than the first text: the older page's
        )).items
        assertEquals(
            listOf("say:m1", "photo:pb", "say:m2", "photo:pc", "say:m3", "photo:pa", "photo:pz"),
            kinds(items).filter { it.startsWith("say:") || it.startsWith("photo:") },
        )
    }

    @Test fun anOlderPageShowsOnlyItsOwnPhotos() {
        val p = page(message("m1", me, "2026-12-16T12:00:00Z"))
        // The oldest page has no lower bound: a photo before its first text still shows here.
        val oldest = personal(page = p, newer = true, photoUntilMs = ms("2026-12-16T13:00:00Z"), photos = listOf(
            photo("old", false, ms("2026-12-16T11:00:00Z")),
            photo("same", false, ms("2026-12-16T12:00:00Z")),
            photo("after", false, ms("2026-12-16T13:30:00Z")),
        )).items
        assertEquals(listOf("old", "same"), oldest.filterIsInstance<ChatItem.Photo>().map { it.id })
    }

    /** A chat of texts in the order the node keeps them. */
    private fun texts(times: List<Long>) = times.mapIndexed { n, time -> GroupChat.Message("m$n", anna, time, "Text $n", false) }

    /** The page at [start] as the node cuts it. */
    private fun cut(all: List<GroupChat.Message>, start: Int): GroupChat.Page {
        val end = (all.size - start).coerceAtLeast(0)
        val first = (end - GroupChat.PAGE).coerceAtLeast(0)
        return GroupChat.Page(all.subList(first, end), if (first > 0) start + GroupChat.PAGE else null)
    }

    /** The photos the screen shows on the page at [start], with the border read as the activity reads it. */
    private fun shownAt(all: List<GroupChat.Message>, start: Int, photos: List<PhotoItem>, group: Boolean): List<String> {
        val page = cut(all, start)
        val newer = GroupChat.newerStart(start)?.let { cut(all, it) }
        val until = newer?.let { GroupChat.photoBorder(it) } ?: Long.MAX_VALUE
        val items = if (group) inGroup(page, older = page.older != null, newer = start > 0, photos = photos, photoUntilMs = until).items
            else personal(page = page, older = page.older != null, newer = start > 0, photos = photos, photoUntilMs = until).items
        // Nothing of the newer page is shown.
        assertEquals(page.messages.map { it.id }, items.filterIsInstance<ChatItem.Say>().map { it.id })
        return items.filterIsInstance<ChatItem.Photo>().map { it.id }
    }

    private fun walk(all: List<GroupChat.Message>, photos: List<PhotoItem>, group: Boolean): List<String> =
        (0 until maxOf(1, all.size) step GroupChat.PAGE).flatMap { shownAt(all, it, photos, group) }

    /** A photo before, at and after every text, among them both sides of every page border, and one without a time. */
    private fun around(all: List<GroupChat.Message>) = all.flatMapIndexed { n, message ->
        listOf(photo("before$n", false, message.timeMs - 1), photo("at$n", false, message.timeMs),
            photo("after$n", false, message.timeMs + 1))
    } + photo("zero", false, 0)

    /** Every page of one-to-one and group chats, as texts keep arriving: each photo on exactly one. */
    @Test fun everyPhotoLandsOnExactlyOnePage() {
        for (size in listOf(1, 32, 33, 64, 70, 73, 100)) for (group in listOf(false, true)) {
            val all = texts((0 until size).map { 1_000L + it * 10 })
            val photos = around(all)
            assertEquals("$size texts, group $group", photos.map { it.id }.sorted(), walk(all, photos, group).sorted())
        }
    }

    @Test fun textsWithEqualTimesAtABorderLoseNoPhoto() {
        // The last text of the older page and the first of the newer one share a time.
        val all = texts((0 until 70).map { 1_000L + (if (it == 38) 37 else it) * 10 })
        val photos = listOf(photo("same", false, 1_370), photo("next", false, 1_371))
        for (group in listOf(false, true)) assertEquals(listOf("next", "same"), walk(all, photos, group).sorted())
        assertEquals("the border time belongs to the newer page", listOf("same", "next"), shownAt(all, 0, photos, false))
    }

    /** A group keeps the order of writing: a text fetched late stands above texts that arrived before it. */
    @Test fun aLateTextAtTheTopOfAGroupPageLosesNoPhoto() {
        val times = (0 until 70).map { 1_000L + it * 10 }.toMutableList()
        times[38] = 5_000 // the first text of the newest page arrived last
        times[10] = 4_000 // and one in the middle of an older page
        val all = texts(times)
        val photos = around(texts((0 until 70).map { 1_000L + it * 10 })) + photo("latest", false, 6_000)
        assertEquals(photos.map { it.id }.sorted(), walk(all, photos, group = true).sorted())
    }

    @Test fun theEndPagesHaveNoOuterBorder() {
        val all = texts((0 until 70).map { 1_000L + it * 10 })
        val photos = listOf(photo("long-before", false, 1), photo("long-after", false, 1_000_000))
        assertEquals(listOf("long-after"), shownAt(all, 0, photos, false))
        assertEquals(listOf("long-before"), shownAt(all, 64, photos, false))
        assertEquals(emptyList<String>(), shownAt(all, 32, photos, false))
        assertEquals(listOf("long-after", "long-before"), walk(emptyList(), photos, false).sortedBy { it })
    }

    @Test fun aPhotoOnlyChatHasNoEmptyNote() {
        val items = personal(photos = listOf(photo("p1", false, ms("2026-12-16T12:00:00Z")))).items
        assertTrue(items.filterIsInstance<ChatItem.Photo>().isNotEmpty())
        assertTrue(items.filterIsInstance<ChatItem.Note>().none { it.text == ChatXmlTexts.text(ChatMsg.EMPTY) })
    }

    private fun gapKeys(count: Int, gaps: String): List<String> {
        val result = JSONObject().put("messages", org.json.JSONArray().apply {
            for (n in 1..count) put(JSONObject().put("kind", "message").put("message_id", "m$n")
                .put("author", anna).put("text", "Message $n"))
        }).put("return_gaps", org.json.JSONArray(gaps))
        return inGroup(GroupChat.page(result, 0)).items.filterIsInstance<ChatItem.Note>()
            .filter { it.text == ChatXmlTexts.text(ChatMsg.RETURN_GAP) }.map { it.key }
    }

    @Test fun anEmptyChatAfterAReturnShowsTheEmptyNoteAndTheDivider() {
        val items = inGroup(GroupChat.page(JSONObject().put("messages", org.json.JSONArray())
            .put("return_gaps", org.json.JSONArray("[0]")), 0)).items
        val notes = items.filterIsInstance<ChatItem.Note>().map { it.text }
        assertEquals(listOf(ChatXmlTexts.text(ChatMsg.EMPTY), ChatXmlTexts.text(ChatMsg.RETURN_GAP)), notes)
    }

    @Test fun aDividerKeepsItsKeyWhenANewerMessageArrives() {
        // The divider stays above m2; a newer m3 must not change its key, so the row is not rebuilt.
        assertEquals(gapKeys(2, "[1]"), gapKeys(3, "[1]"))
        // At the end it is keyed as such until the first message after the return arrives.
        assertEquals(1, gapKeys(2, "[2]").size)
        assertNotEquals(gapKeys(2, "[2]"), gapKeys(3, "[2]"))
    }

    private fun path(over: String, fewest: Int? = null, most: Int? = null, transport: String? = null) =
        ChatPersonReach(ChatPersonReach.Path(over, fewest, most, transport), false, null)

    private fun message(
        id: String, author: String = me, at: String = "2026-12-16T12:31:04Z", text: String? = "Bring the big torch, it gets dark early.",
        state: String? = null, deliveries: List<GroupChat.Copy>? = null, canRetract: Boolean = false, left: GroupChat.Left? = null,
        confirmed: String? = null, warnings: List<String> = emptyList(), gaveUp: Boolean = false, sentAtMs: Long? = null,
    ) = GroupChat.Message(id, author, ms(at), text, canRetract, deliveries, state, warnings, left, confirmed?.let(::ms), gaveUp,
        sentAtMs = sentAtMs)

    private fun page(vararg messages: GroupChat.Message) = GroupChat.Page(messages.toList(), null)
    private inline fun <reified T : ChatItem> ChatScreen.all() = items.filterIsInstance<T>()
    private fun ChatScreen.say(id: String) = all<ChatItem.Say>().single { it.id == id }
    private fun ChatScreen.trace(id: String) = all<ChatItem.Trace>().single { it.id == id }

    // The top of a personal chat: the same careful words as the Network screen.

    @Test fun switchingInternetOffRemovesRelayReachability() {
        val online = InternetModel(JSONObject("""{"enabled":true,"state":"on",
            "contacts":[{"contact":"$anna","state":"active"}]}"""))
        val input = ChatInput(anna, false, "Anna", me, names, null, true, person = noPath,
            nowMs = now, times = times, internet = online)
        assertEquals("Internet relay", ChatModel.build(input, ChatXmlTexts).header.text)
        val offline = input.copy(internet = InternetModel())
        assertEquals("No path right now", ChatModel.build(offline, ChatXmlTexts).header.text)
    }

    @Test fun relayAcceptanceWaitsForAReceipt() {
        val model = InternetModel(JSONObject("""{"enabled":true,"state":"on",
            "contacts":[{"contact":"$anna","state":"active"}],"messages":{"a":"waiting_for_recipient"}}"""))
        fun chat(state: String, reach: ChatPersonReach = noPath) = ChatModel.build(ChatInput(anna, false, "Anna",
            me, names, page(message("a", state = state)), true, person = reach, opened = setOf("a"), nowMs = now,
            times = times, internet = model), ChatXmlTexts)
        assertEquals("Internet relay", chat("queued").header.text)
        assertFalse(chat("queued", path("lan", 1, 1)).header.text == "Internet relay")
        for (state in listOf("queued", "in_flight", "unconfirmed")) {
            assertTrue(chat(state).say("a").description.contains("waiting for recipient"))
            assertTrue(chat(state).trace("a").steps.single().text.startsWith("Left at internet relays"))
        }
        assertTrue(chat("delivered").say("a").small.endsWith("delivered"))
    }

    @Test fun thePathToThePersonAndWhatTalkBackSays() {
        fun header(person: ChatPersonReach?) = personal(person = person).header
        with(header(path("bluetooth", 1, 1))) {
            assertEquals("Anna", title)
            assertEquals("Direct · Bluetooth", text)
            assertEquals(ChatHeaderLine.Path(0), line)
            assertEquals("Anna, in reach, direct, Bluetooth", description)
        }
        with(header(path("bluetooth", 2, 2))) {
            assertEquals("2 hops · Bluetooth", text)
            assertEquals(ChatHeaderLine.Path(1), line)
            assertEquals("Anna, in reach, 2 hops, through another device, Bluetooth", description)
        }
        with(header(path("lan", 3, 3))) {
            assertEquals("3 hops · Same Wi-Fi", text)
            assertEquals(ChatHeaderLine.Path(2), line)
            assertEquals("Anna, in reach, 3 hops, through other devices, Same Wi-Fi", description)
        }
        with(header(path("bluetooth", 2, 4))) {
            assertEquals("Through other devices · Bluetooth", text)
            assertEquals(ChatHeaderLine.Path(1), line)
            assertEquals("Anna, in reach, through other devices, Bluetooth", description)
        }
        // One link or more: nothing is drawn in between, and only the connection type follows "in reach".
        with(header(path("bluetooth", 1, 3))) {
            assertEquals("In reach · Bluetooth", text)
            assertEquals(ChatHeaderLine.Path(0), line)
            assertEquals("Anna, in reach, Bluetooth", description)
        }
        assertEquals("In reach · Another connection", header(path("other")).text)
        with(header(path("fixed"))) {
            assertEquals("Fixed route", text)
            assertEquals(ChatHeaderLine.Path(0), line)
            assertEquals("Anna, in reach, fixed route", description)
        }
        assertEquals("More devices than fit on the line are said in words", ChatHeaderLine.Path(3), header(path("bluetooth", 6, 6)).line)
        assertEquals("6 hops · Bluetooth", header(path("bluetooth", 6, 6)).text)
    }

    @Test fun theHeaderNamesEveryConnectionType() {
        fun header(over: String, fewest: Int? = 1, most: Int? = 1, transport: String? = null) =
            personal(person = path(over, fewest, most, transport)).header
        assertEquals("Direct · Same Wi-Fi", header("lan").text)
        assertEquals("Anna, in reach, direct, Same Wi-Fi", header("lan").description)
        assertEquals("Direct · Wi-Fi Aware", header("direct_wifi", 1, 1, "wifi_aware").text)
        assertEquals("Anna, in reach, direct, Wi-Fi Aware", header("direct_wifi", 1, 1, "wifi_aware").description)
        assertEquals("Direct · Wi-Fi Direct", header("direct_wifi", 1, 1, "wifi_direct").text)
        assertEquals("Anna, in reach, direct, Wi-Fi Direct", header("direct_wifi", 1, 1, "wifi_direct").description)
        assertEquals("Direct · Direct Wi-Fi", header("direct_wifi").text)
        assertEquals("In reach · Wi-Fi Aware", header("direct_wifi", null, null, "wifi_aware").text)
        assertEquals("Anna, in reach, Wi-Fi Aware", header("direct_wifi", null, null, "wifi_aware").description)
        assertEquals("Direct · Another connection", header("other").text)
    }

    @Test fun withoutAPathTheTopSaysWhatIsKnown() {
        fun header(person: ChatPersonReach?, running: Boolean = true) = personal(person = person, running = running).header
        with(header(ChatPersonReach(null, looking = true, reachedMs = ms("2026-12-16T09:40:00Z")))) {
            assertEquals(ChatHeaderLine.Away, line)
            assertEquals("Looking…", text)
            assertEquals("Anna, no path right now, looking", description)
        }
        with(header(ChatPersonReach(null, false, ms("2026-12-16T09:40:00Z")))) {
            assertEquals("No path, last reached 9:40", text)
            assertEquals("Anna, no path right now, last reached 9:40", description)
        }
        assertEquals("No path, last reached yesterday", header(ChatPersonReach(null, false, ms("2026-12-15T23:59:00Z"))).text)
        assertEquals("No path, last reached Sunday", header(ChatPersonReach(null, false, ms("2026-12-13T08:00:00Z"))).text)
        assertEquals("No path, last reached Dec 1, 2026", header(ChatPersonReach(null, false, ms("2026-12-01T08:00:00Z"))).text)
        with(header(ChatPersonReach(null, false, null))) {
            assertEquals("No path right now", text)
            assertEquals("Anna, no path right now", description)
        }
        // Not known yet (no answer, not a contact): only the name.
        with(header(null)) {
            assertEquals(ChatHeaderLine.None, line)
            assertNull(text)
            assertEquals("Anna", description)
        }
        with(header(path("bluetooth", 1, 1), running = false)) {
            assertEquals(ChatHeaderLine.Away, line)
            assertEquals("Pathweft is off", text)
            assertEquals("Anna. Pathweft is off", description)
        }
    }

    @Test fun aNameThatIsMissingOrBlankIsTheStartOfTheId() {
        val screen = ChatModel.build(ChatInput(anna, false, "  ", me, names, null, true, nowMs = now, times = times,
            internet = InternetModel()), ChatXmlTexts)
        assertEquals("Unnamed person", screen.header.title)
        assertEquals(SavedMessages.shortId(anna), screen.header.text)
        assertEquals("Unnamed person", screen.header.description)
        assertEquals("Message ${SavedMessages.shortId(anna)}", screen.hint)
        assertEquals("Message Anna", personal().hint)
        // With a path, the short id stands below the readable title, before the path words.
        val withPath = ChatModel.build(ChatInput(anna, false, "  ", me, names, null, true, person = noPath,
            nowMs = now, times = times, internet = InternetModel()), ChatXmlTexts)
        assertEquals("Unnamed person", withPath.header.title)
        assertTrue(withPath.header.text!!.startsWith("${SavedMessages.shortId(anna)} · "))
    }

    // The top of a group.

    @Test fun aGroupShowsOneDotPerMemberUpToFiveThenOnlyTheNumbers() {
        with(inGroup(members = ChatGroupReach(3, 2)).header) {
            assertEquals(ChatHeaderLine.Members(listOf(true, true, false)), line)
            assertEquals("2 of 3 in reach", text)
            assertEquals("Lake trip, 2 of 3 members in reach", description)
        }
        assertEquals(ChatHeaderLine.Members(List(5) { it < 1 }), inGroup(members = ChatGroupReach(5, 1)).header.line)
        with(inGroup(members = ChatGroupReach(12, 3)).header) {
            assertEquals(ChatHeaderLine.Members(emptyList()), line)
            assertEquals("3 of 12 in reach", text)
        }
        with(inGroup(members = ChatGroupReach(0, 0)).header) {
            assertEquals(ChatHeaderLine.None, line)
            assertEquals("No other members yet", text)
            assertEquals("Lake trip, no other members yet", description)
        }
        // An older node does not know `group_reach`: only the name.
        with(inGroup(members = null).header) {
            assertEquals(ChatHeaderLine.None, line)
            assertNull(text)
            assertEquals("Lake trip", description)
        }
        assertEquals("Message Lake trip", inGroup().hint)
    }

    /** 5E: the header counts members reachable only by internet relay, and says so; with none it is as before. */
    @Test fun aGroupHeaderCountsMembersReachableByInternet() {
        with(inGroup(members = ChatGroupReach(5, 2, byInternet = 1)).header) {
            assertEquals("2 of 5 in reach · 1 by internet", text)
            assertEquals("Lake trip, 2 of 5 members in reach, 1 by internet", description)
        }
        // Nobody nearby at all: the internet count is the whole line, not "Nobody in reach".
        with(inGroup(members = ChatGroupReach(4, 0, byInternet = 3)).header) {
            assertEquals("0 of 4 in reach · 3 by internet", text)
        }
        // With no internet member (field absent, or the group over the limit), today's text.
        assertEquals("2 of 5 in reach", inGroup(members = ChatGroupReach(5, 2)).header.text)
        assertEquals("2 of 5 in reach", inGroup(members = ChatGroupReach(5, 2, internetOverLimit = true)).header.text)
        assertEquals("Lake trip, 2 of 5 members in reach", inGroup(members = ChatGroupReach(5, 2)).header.description)
    }

    @Test fun groupReachReadsInternetMembersAndTheSizeLimit() {
        fun row(id: String, inReach: Boolean, internet: String? = null) =
            JSONObject().put("id", id).put("in_reach", inReach).also { if (internet != null) it.put("internet", internet) }
        val result = JSONObject().put("total", 4).put("in_reach", 1).put("members", org.json.JSONArray()
            .put(row(anna, true, "reachable")).put(row(ravi, false, "reachable"))
            .put(row(meera, false, "needs_update")).put(row(jonas, false)))
        assertEquals(ChatGroupReach(4, 1, byInternet = 1), ChatGroupReach.parse(result))
        // A member in reach nearby is not counted again, and needs_update is not counted at all.
        assertEquals(0, ChatGroupReach.parse(JSONObject().put("members", org.json.JSONArray()
            .put(row(anna, true, "reachable")).put(row(meera, false, "needs_update"))))!!.byInternet)
        // Over the limit: nobody counts as reached by internet.
        result.put("internet_over_limit", true)
        assertEquals(ChatGroupReach(4, 1, byInternet = 0, internetOverLimit = true), ChatGroupReach.parse(result))
        // Field absent: as today.
        assertEquals(ChatGroupReach(2, 1), ChatGroupReach.parse(JSONObject().put("total", 2).put("in_reach", 1)))
    }

    // What the node says, with the engine part (D-56) and without it.

    @Test fun theRowOfThePersonWithANewerAndAnOlderNode() {
        val newer = JSONObject("""{"since_ms":1,"people":[{"id":"$anna","path":{"over":"bluetooth","hops":[2,2],"since_ms":5},"reached_ms":7}]}""")
        assertEquals(ChatPersonReach(ChatPersonReach.Path("bluetooth", 2, 2), false, 7), ChatPersonReach.parse(newer, anna))
        // An older node answers for everybody.
        val older = JSONObject("""{"people":[{"id":"$ravi","path":{"over":"lan","hops":[1,1]}},
            {"id":"$anna","looking":true,"waiting":2},{"id":"$meera"}]}""")
        assertEquals(ChatPersonReach(null, true, null), ChatPersonReach.parse(older, anna))
        // Blocked or not a contact: no row.
        assertNull(ChatPersonReach.parse(JSONObject("""{"people":[]}"""), anna))
        assertNull(ChatPersonReach.parse(JSONObject("""{}"""), anna))
        // Parts that are missing are not known.
        assertEquals(ChatPersonReach(ChatPersonReach.Path("other", null, null), false, null),
            ChatPersonReach.parse(JSONObject("""{"people":[{"id":"$anna","path":{}}]}"""), anna))
        assertEquals(ChatPersonReach(ChatPersonReach.Path("bluetooth", 2, null), false, null),
            ChatPersonReach.parse(JSONObject("""{"people":[{"id":"$anna","path":{"over":"bluetooth","hops":[2]}}]}"""), anna))
        assertEquals(ChatPersonReach.Path("fixed", null, null),
            ChatPersonReach.parse(JSONObject("""{"people":[{"id":"$anna","path":{"over":"fixed"}}]}"""), anna)!!.path)
        assertEquals(ChatPersonReach.Path("direct_wifi", 1, 1, "wifi_aware"),
            ChatPersonReach.parse(JSONObject("""{"people":[{"id":"$anna","path":{"over":"direct_wifi","hops":[1,1],"transport":"wifi_aware"}}]}"""), anna)!!.path)
        assertEquals(ChatPersonReach.Path("direct_wifi", 1, 1, "wifi_direct"),
            ChatPersonReach.parse(JSONObject("""{"people":[{"id":"$anna","path":{"over":"direct_wifi","hops":[1,1],"transport":"wifi_direct"}}]}"""), anna)!!.path)
        assertEquals(ChatPersonReach.Path("direct_wifi", 1, 1, null),
            ChatPersonReach.parse(JSONObject("""{"people":[{"id":"$anna","path":{"over":"direct_wifi","hops":[1,1],"transport":null}}]}"""), anna)!!.path)
    }

    @Test fun theChatShowsTheFormatNoteFromTheNode() {
        fun pageWith(format: String) = GroupChat.page(JSONObject("""{"format":"$format","messages":[]}"""), 0)
        val older = personal(page = pageWith("older"))
        assertEquals(ChatItem.Note("format", "⁨Anna⁩ has an older Pathweft and needs to update."), older.items.first())
        val newer = personal(page = pageWith("newer"))
        assertEquals(ChatItem.Note("format", "Update Pathweft to reach ⁨Anna⁩."), newer.items.first())
        // The network row carries the same note when no page was read yet.
        val row = ChatPersonReach.parse(JSONObject("""{"people":[{"id":"$anna","format":"older"}]}"""), anna)
        assertEquals("older", row!!.format)
        assertEquals(ChatItem.Note("format", "⁨Anna⁩ has an older Pathweft and needs to update."),
            personal(page = GroupChat.Page(emptyList(), null), person = row).items.first())
        assertEquals(ChatItem.Note("format", "Update Pathweft to reach ⁨Anna⁩."),
            personal(page = GroupChat.Page(emptyList(), null), person = ChatPersonReach(null, false, null, "newer")).items.first())
        // Unknown or missing: nothing is shown. Groups show no person note.
        assertTrue(personal(page = pageWith("soon")).items.none { it.key == "format" })
        assertTrue(inGroup(page = pageWith("older")).items.none { it.key == "format" })
    }

    @Test fun groupReachWithAndWithoutTheNumbers() {
        assertEquals(ChatGroupReach(3, 2), ChatGroupReach.parse(JSONObject("""{"total":3,"in_reach":2,"members":[
            {"id":"$anna","contact":true,"in_reach":true,"over":"bluetooth"},{"id":"$ravi","contact":true,"in_reach":true,"over":"lan"},
            {"id":"$meera","contact":false,"in_reach":false}]}""")))
        assertEquals(ChatGroupReach(2, 1), ChatGroupReach.parse(JSONObject("""{"members":[{"id":"$anna","in_reach":true},{"id":"$ravi"}]}""")))
        assertEquals(ChatGroupReach(0, 0), ChatGroupReach.parse(JSONObject("""{"total":0,"in_reach":0,"members":[]}""")))
        assertEquals("never more in reach than there are", ChatGroupReach(2, 2), ChatGroupReach.parse(JSONObject("""{"total":2,"in_reach":5}""")))
        assertNull(ChatGroupReach.parse(JSONObject("""{}""")))
    }

    @Test fun aGroupThatTheOwnerLeftShowsNoDots() {
        // The node's own words (d8e6021): a group the owner left or was removed from.
        assertTrue(ChatModel.groupRefused(JSONObject().put("ok", false).put("error", "not a member of this group")))
        assertTrue(ChatModel.groupRefused(JSONObject().put("ok", false).put("error", "unknown group")))
        assertFalse("a busy node is no reason to drop the dots", ChatModel.groupRefused(JSONObject().put("ok", false).put("error", "Pathweft is busy. Try again.")))
        assertFalse(ChatModel.groupRefused(JSONObject().put("ok", false).put("error", "Start the network first")))
        assertFalse(ChatModel.groupRefused(JSONObject().put("ok", true).put("result", JSONObject())))
    }

    @Test fun anOlderNodeIsKnownByItsRefusal() {
        assertTrue(ChatModel.olderNode(JSONObject().put("ok", false)
            .put("error", "invalid control request: unknown field `contact`, expected `watching` or `start` at line 1 column 30")))
        assertTrue(ChatModel.olderNode(JSONObject().put("ok", false)
            .put("error", "invalid control request: unknown variant `group_reach`, expected one of `network`, `group_invite`")))
        assertFalse(ChatModel.olderNode(JSONObject().put("ok", false).put("error", "Start the network first")))
        assertFalse(ChatModel.olderNode(JSONObject().put("ok", false).put("error", "Pathweft is busy. Try again.")))
        assertFalse(ChatModel.olderNode(JSONObject().put("ok", true).put("result", JSONObject())))
    }

    @Test fun ownMessagesLeftAndConfirmedAreReadWhenTheNodeSaysSo() {
        val rows = JSONObject("""{"messages":[
            {"kind":"message","message_id":"a","author":"$me","text":"hi","state":"delivered","received_at_ms":1000,
             "left":{"at_ms":2000,"over":"bluetooth","hops":[2,2]},"confirmed_ms":5000},
            {"kind":"message","message_id":"b","author":"$me","text":"there","state":"queued","received_at_ms":6000},
            {"kind":"message","message_id":"c","author":"$me","text":"fixed","state":"in_flight","left":{"at_ms":7000,"over":"fixed"}},
            {"kind":"message","message_id":"d","author":"$me","text":"part","state":"in_flight","left":{"over":null,"hops":[null,3]}},
            {"kind":"retracted","message_id":"e","author":"$me","left":{"at_ms":1},"confirmed_ms":2}]}""")
        val messages = GroupChat.page(rows, 0).messages
        assertEquals(GroupChat.Left(2000, "bluetooth", 2, 2), messages[0].left)
        assertEquals(5000L, messages[0].confirmedMs)
        assertNull(messages[1].left)
        assertNull(messages[1].confirmedMs)
        assertEquals(GroupChat.Left(7000, "fixed", null, null), messages[2].left)
        assertEquals(GroupChat.Left(null, null, null, 3), messages[3].left)
        assertNull("a retracted message has nothing more to say", messages[4].left)
        assertNull(messages[4].confirmedMs)
        val group = JSONObject("""{"messages":[{"kind":"message","message_id":"g","author":"$me","text":"all","deliveries":[
            {"member":"$ravi","state":"delivered","left":{"at_ms":2000,"over":"lan","hops":[1,1]},"confirmed_ms":3000},
            {"member":"$jonas","state":"queued"}]}]}""")
        val copies = GroupChat.page(group, 0).messages.single().deliveries!!
        assertEquals(GroupChat.Copy(ravi, "delivered", GroupChat.Left(2000, "lan", 1, 1), 3000), copies[0])
        assertEquals(GroupChat.Copy(jonas, "queued"), copies[1])
    }

    // The messages.

    @Test fun anOwnMessageSaysHowFarItGotAndColourMeansState() {
        fun small(state: String?) = personal(page = page(message("m", state = state))).say("m").let { it.small to it.tone }
        assertEquals("12:31, on its way" to ChatTone.LIVE, small("in_flight"))
        assertEquals("12:31, on its way" to ChatTone.LIVE, small("unconfirmed"))
        // Queued means "waiting" only while Anna has no path; with a path, or before the node said, it is on its way.
        assertEquals("12:31, on its way" to ChatTone.LIVE, small("queued"))
        assertEquals("12:31, delivered" to ChatTone.SOFT, small("delivered"))
        assertEquals("12:31, not delivered" to ChatTone.ATTENTION, small("expired"))
        assertEquals("12:31, cancelled" to ChatTone.SOFT, small("cancelled"))
        assertEquals("12:31" to ChatTone.SOFT, small(null))
        assertEquals("12:31" to ChatTone.SOFT, small("something new"))
        with(personal(page = page(message("m", state = "delivered"))).say("m")) {
            assertTrue(mine)
            assertTrue(opens)
            assertFalse(open)
            assertFalse(unread)
            assertNull(report)
            assertNull(author)
            assertEquals("Show what happened to it", tapName)
            assertEquals("You: Bring the big torch, it gets dark early. 12:31, delivered.", description)
        }
    }

    @Test fun aGroupMessageCountsOnlyConfirmedCopies() {
        fun copies(vararg states: String) = states.mapIndexed { index, state -> GroupChat.Copy(id(100 + index), state) }
        fun small(copies: List<GroupChat.Copy>?) = inGroup(page = page(message("m", deliveries = copies))).say("m").let { it.small to it.tone }
        assertEquals("12:31, saved here only" to ChatTone.SOFT, small(emptyList()))
        assertEquals("12:31" to ChatTone.SOFT, small(null))
        assertEquals("12:31, delivered" to ChatTone.SOFT, small(copies("delivered", "delivered")))
        assertEquals("12:31, on its way" to ChatTone.LIVE, small(copies("in_flight", "queued")))
        assertEquals("12:31, waiting" to ChatTone.ATTENTION, small(copies("queued", "skipped")))
        assertEquals("12:31, not delivered" to ChatTone.ATTENTION, small(copies("expired", "cancelled_removed")))
        assertEquals("12:31, delivered to 1 of 3" to ChatTone.LIVE, small(copies("delivered", "unconfirmed", "queued")))
        assertEquals("12:31, delivered to 1 of 2" to ChatTone.ATTENTION, small(copies("delivered", "queued")))
        assertEquals("12:31, delivered to 1 of 2" to ChatTone.SOFT, small(copies("delivered", "skipped")))
    }

    /** The internet status map (5E): when every copy still out is at a relay, the bubble says so. */
    private fun relayed(vararg statuses: Pair<String, String>): InternetModel = InternetModel(JSONObject()
        .put("enabled", true).put("state", "on")
        .put("group_deliveries", JSONObject().put("m", JSONObject().apply { statuses.forEach { (who, what) -> put(who, what) } })))

    @Test fun aGroupBubbleSaysWhenEveryWaitingCopyIsAtARelay() {
        fun small(copies: List<GroupChat.Copy>, internet: InternetModel = InternetModel()) =
            inGroup(page = page(message("m", deliveries = copies)), internet = internet).say("m").let { it.small to it.tone }
        val two = listOf(GroupChat.Copy(ravi, "queued"), GroupChat.Copy(jonas, "queued"))
        assertEquals("12:31, waiting for recipient" to ChatTone.LIVE,
            small(two, relayed(ravi to "waiting_for_recipient", jonas to "waiting_for_recipient")))
        // One only pending (or with no value), or internet off: today's "waiting".
        assertEquals("12:31, waiting" to ChatTone.ATTENTION, small(two, relayed(ravi to "waiting_for_recipient", jonas to "pending")))
        assertEquals("12:31, waiting" to ChatTone.ATTENTION, small(two, relayed(ravi to "waiting_for_recipient")))
        assertEquals("12:31, waiting" to ChatTone.ATTENTION, small(two))
        // A nearby exchange in flight wins over the internet text.
        assertEquals("12:31, on its way" to ChatTone.LIVE,
            small(listOf(GroupChat.Copy(ravi, "in_flight"), GroupChat.Copy(jonas, "queued")),
                relayed(ravi to "waiting_for_recipient", jonas to "waiting_for_recipient")))
        // A copy handed to a relay is "unconfirmed", and counts as waiting for its recipient too.
        assertEquals("12:31, waiting for recipient" to ChatTone.LIVE,
            small(listOf(GroupChat.Copy(ravi, "unconfirmed"), GroupChat.Copy(jonas, "queued")),
                relayed(ravi to "waiting_for_recipient", jonas to "waiting_for_recipient")))
        // One unconfirmed at a relay and one in flight: the nearby exchange wins.
        assertEquals("12:31, on its way" to ChatTone.LIVE,
            small(listOf(GroupChat.Copy(ravi, "unconfirmed"), GroupChat.Copy(jonas, "in_flight")),
                relayed(ravi to "waiting_for_recipient", jonas to "waiting_for_recipient")))
        // An unconfirmed copy with no internet status, or only pending, is on its way as before.
        assertEquals("12:31, on its way" to ChatTone.LIVE, small(listOf(GroupChat.Copy(ravi, "unconfirmed"))))
        assertEquals("12:31, on its way" to ChatTone.LIVE,
            small(listOf(GroupChat.Copy(ravi, "unconfirmed")), relayed(ravi to "pending")))
        // A copy the group outbox calls expired keeps its own text: today's "waiting" from the queued one, not the relay line.
        assertEquals("12:31, waiting" to ChatTone.ATTENTION,
            small(listOf(GroupChat.Copy(ravi, "expired"), GroupChat.Copy(jonas, "queued")),
                relayed(ravi to "waiting_for_recipient", jonas to "waiting_for_recipient")))
        // Somebody already has it: the delivered count stays.
        assertEquals("12:31, delivered to 1 of 2" to ChatTone.ATTENTION,
            small(listOf(GroupChat.Copy(ravi, "delivered"), GroupChat.Copy(jonas, "queued")),
                relayed(jonas to "waiting_for_recipient")))
        // A removed or cancelled copy breaks the relay line: today's text stays.
        assertEquals("12:31, waiting" to ChatTone.ATTENTION,
            small(listOf(GroupChat.Copy(ravi, "cancelled"), GroupChat.Copy(jonas, "queued")),
                relayed(ravi to "waiting_for_recipient", jonas to "waiting_for_recipient")))
        assertEquals("12:31, on its way" to ChatTone.LIVE,
            small(listOf(GroupChat.Copy(ravi, "cancelled_removed"), GroupChat.Copy(jonas, "unconfirmed")),
                relayed(ravi to "waiting_for_recipient", jonas to "waiting_for_recipient")))
        // Malformed group_deliveries: no crash, and today's text.
        val malformed = InternetModel(JSONObject().put("enabled", true).put("state", "on")
            .put("group_deliveries", JSONObject().put("m", "not an object")
                .put("n", JSONObject().put(ravi, 42).put(jonas, JSONObject()))))
        assertEquals("12:31, waiting" to ChatTone.ATTENTION,
            small(listOf(GroupChat.Copy(ravi, "queued"), GroupChat.Copy(jonas, "queued")), malformed))
        assertEquals("12:31, on its way" to ChatTone.LIVE,
            small(listOf(GroupChat.Copy(ravi, "unconfirmed"), GroupChat.Copy(jonas, "unconfirmed")), malformed))
    }

    @Test fun aGroupMemberStepSaysWhatTheInternetRelaySays() {
        fun step(state: String, status: String? = null, internet: InternetModel? = null, id: String = "m") =
            inGroup(page = page(message(id, deliveries = listOf(GroupChat.Copy(ravi, state)))),
                opened = setOf(id), internet = internet ?: relayed()).trace(id).steps.single()
        val waiting = step("queued", internet = relayed(ravi to "waiting_for_recipient"))
        assertEquals(ChatStep(ChatDot.RING_WAIT, null, "Ravi: waiting for recipient",
            "Left at internet relays. Delivered appears when their device confirms it."), waiting)
        assertEquals("Ravi: no internet relay available", step("queued", internet = relayed(ravi to "no_relay")).text)
        assertEquals("Ravi: too large for the internet relays", step("queued", internet = relayed(ravi to "size_failure")).text)
        // pending, or no value: today.
        assertEquals("Ravi: waiting for a path", step("queued", internet = relayed(ravi to "pending")).text)
        assertEquals("Ravi: waiting for a path", step("queued").text)
        assertTrue("Ravi: waiting for recipient", step("unconfirmed", internet = relayed(ravi to "waiting_for_recipient")).text
            .startsWith("Ravi: waiting for recipient"))
        // no_relay and size_failure are said only while the copy is still queued.
        assertEquals("Ravi: on its way", step("unconfirmed", internet = relayed(ravi to "no_relay")).text)
        assertEquals("Ravi: on its way", step("unconfirmed", internet = relayed(ravi to "size_failure")).text)
        // The group outbox wins: delivered, expired, cancelled.
        assertEquals("Ravi’s device confirmed it", step("delivered", internet = relayed(ravi to "waiting_for_recipient")).text)
        assertEquals("Ravi: not delivered in time", step("expired", internet = relayed(ravi to "waiting_for_recipient")).text)
        assertEquals("Ravi: cancelled", step("cancelled", internet = relayed(ravi to "waiting_for_recipient")).text)
        // A nearby exchange in flight wins.
        assertEquals("Ravi: on its way", step("in_flight", internet = relayed(ravi to "waiting_for_recipient")).text)
        // Another message's status does not apply.
        assertEquals("Ravi: waiting for a path", step("queued", internet = relayed(ravi to "waiting_for_recipient"), id = "other").text)
    }

    @Test fun aReceivedMessageCanBeReadAndReportedButNotOpened() {        val screen = personal(page = page(message("r", author = anna, text = "Are you at the campsite already?", at = "2026-12-16T12:04:00Z",
            warnings = listOf(SavedMessages.PLAIN_AFTER_SECURE_WARNING))))
        with(screen.say("r")) {
            assertFalse(mine)
            assertEquals("12:04", small)
            assertTrue(unread)
            assertFalse(opens)
            assertNull(tapName)
            assertEquals("person $anna", report)
            assertNull("a personal chat shows no names", author)
            assertEquals(listOf(SavedMessages.PLAIN_AFTER_SECURE_WARNING), warnings)
            assertEquals("Anna: Are you at the campsite already? 12:04. ${SavedMessages.PLAIN_AFTER_SECURE_WARNING}.", description)
        }
        // An admin may retract it in a group: a tap opens that.
        val admin = inGroup(page = page(message("g", author = ravi, canRetract = true, text = "We start walking at nine.")), opened = setOf("g"))
        with(admin.say("g")) {
            assertTrue(opens)
            assertTrue(open)
            assertEquals("person $ravi in group $group", report)
            assertEquals("Ravi", author)
            assertEquals("Show less", tapName)
        }
        with(admin.trace("g")) {
            assertEquals(emptyList<ChatStep>(), steps)
            assertEquals("Received 12:31:04.", footer)
            assertTrue(retract)
            assertFalse(mine)
        }
    }

    @Test fun aRetractedMessageShowsTheNoteOnly() {
        val screen = inGroup(page = page(message("x", author = ravi, text = null)), opened = setOf("x"))
        with(screen.say("x")) {
            assertEquals("Message retracted", text)
            assertTrue(retracted)
            assertFalse(opens)
            assertFalse(unread)
            assertNull(report)
        }
        assertTrue(screen.all<ChatItem.Trace>().isEmpty())
        val mine = inGroup(page = page(message("y", text = null)), opened = setOf("y")).say("y")
        assertEquals("12:31", mine.small)
        assertFalse(mine.opens)
    }

    @Test fun namesInAGroupAndMoreRoomWhenTheAuthorChanges() {
        val screen = inGroup(page = page(
            message("1", author = ravi, at = "2026-12-16T12:00:00Z"),
            message("2", author = ravi, at = "2026-12-16T12:01:00Z"),
            message("3", author = me, at = "2026-12-16T12:02:00Z"),
            message("4", author = id(42), at = "2026-12-16T12:03:00Z"),
            message("5", author = ravi, at = "2026-12-16T12:04:00Z"),
        ))
        val says = screen.all<ChatItem.Say>()
        assertEquals(listOf("Ravi", null, null, SavedMessages.shortId(id(42)), "Ravi"), says.map { it.author })
        assertEquals(listOf(false, false, true, true, true), says.map { it.turn })
        assertTrue("an author without a name is the start of the ID", says[3].description.startsWith(SavedMessages.shortId(id(42)) + ": "))
    }

    @Test fun pagesNotesAndKeys() {
        val empty = personal(older = true, newer = true)
        assertEquals(listOf("older", "empty", "newer"), empty.items.map { it.key })
        assertEquals("Older messages", (empty.items[0] as ChatItem.Page).label)
        assertEquals("No messages yet.", (empty.items[1] as ChatItem.Note).text)
        assertEquals("Newer messages", (empty.items[2] as ChatItem.Page).label)
        assertTrue(empty.items.filterIsInstance<ChatItem.Page>().all { it.enabled })
        // While another page is being read, both buttons wait for it.
        assertTrue(personal(older = true, newer = true, paging = true).items.filterIsInstance<ChatItem.Page>().none { it.enabled })
        assertEquals("You are the only member. Invite a contact from the group details to start chatting.",
            (inGroup(alone = true).items.single() as ChatItem.Note).text)
        // Until a page is read there is nothing to say about the messages.
        assertTrue(personal(page = null, older = true).items.isEmpty())
        // The same ID twice still gives keys of their own.
        val twice = personal(page = page(message("one", state = "in_flight"), message("one", author = anna), message("one", author = anna)))
        assertEquals(3, twice.items.map { it.key }.toSet().size)
    }

    @Test fun earlierMessagesThatArrivedAboveAreSaidBelowTheNewestMessage() {
        val shown = page(message("1", author = ravi), message("2", author = anna))
        val two = inGroup(page = shown, earlier = 2, older = true)
        assertEquals(listOf("older", "${ravi}:1", "${anna}:2", "earlier"), two.items.map { it.key })
        assertEquals("2 earlier messages arrived above", (two.items.last() as ChatItem.Earlier).text)
        assertEquals("1 earlier message arrived above", (inGroup(page = shown, earlier = 1).items.last() as ChatItem.Earlier).text)
        // Not when there are none, not on an older page (they could be below it), not in an empty chat or a personal one.
        assertTrue(inGroup(page = shown).all<ChatItem.Earlier>().isEmpty())
        assertTrue(inGroup(page = shown, earlier = 2, newer = true).all<ChatItem.Earlier>().isEmpty())
        assertTrue(inGroup(page = page(), earlier = 2).all<ChatItem.Earlier>().isEmpty())
        val personal = ChatModel.build(ChatInput(id = anna, group = false, name = "Anna", me = me, names = names, page = shown,
            running = true, nowMs = now, times = times, earlier = 2, internet = InternetModel()), ChatXmlTexts)
        assertTrue(personal.all<ChatItem.Earlier>().isEmpty())
    }

    @Test fun timesOfOtherDaysSayTheDay() {
        fun small(at: String, is24Hour: Boolean = true) = personal(page = page(message("m", author = anna, at = at)), is24Hour = is24Hour).say("m").small
        assertEquals("12:04", small("2026-12-16T12:04:00Z"))
        assertEquals("Yesterday, 23:10", small("2026-12-15T23:10:00Z"))
        assertEquals("Sunday, 8:00", small("2026-12-13T08:00:00Z"))
        assertEquals("1 Dec, 8:00", small("2026-12-01T08:00:00Z"))
        assertEquals("15 Dec 2025, 8:00", small("2025-12-15T08:00:00Z"))
        assertEquals("12:04 PM", small("2026-12-16T12:04:00Z", is24Hour = false))
    }

    @Test fun aMessageSentWhileOffShowsWhenItWasSentAndWhenItArrived() {
        // E-132: sent at 11:30 while the other phone was off; it arrived at 12:30.
        val sent = ms("2026-12-16T11:30:00Z")
        val late = message("late", author = anna, at = "2026-12-16T12:30:00Z", sentAtMs = sent)
        assertEquals("11:30, arrived 12:30", personal(page = page(late)).say("late").small)
        // Less than five minutes later: only the time of sending.
        val soon = message("soon", author = anna, at = "2026-12-16T11:34:59Z", sentAtMs = sent)
        assertEquals("11:30", personal(page = page(soon)).say("soon").small)
        // The day of arrival is named when it is another day.
        val overnight = message("night", author = anna, at = "2026-12-16T00:10:00Z",
            sentAtMs = ms("2026-12-15T23:50:00Z"))
        assertEquals("Yesterday, 23:50, arrived Today, 0:10", personal(page = page(overnight)).say("night").small)
        // No sending time from the node: the arrival time, as before.
        val unknown = message("unknown", author = anna, at = "2026-12-16T12:04:00Z")
        assertEquals("12:04", personal(page = page(unknown)).say("unknown").small)
    }

    // What happened to an own message.

    @Test fun theWholeWayOfAPersonalMessage() {
        val sent = message("m", state = "delivered", left = GroupChat.Left(ms("2026-12-16T12:31:05Z"), "bluetooth", 2, 2),
            confirmed = "2026-12-16T12:31:08Z")
        val screen = personal(page = page(sent), opened = setOf("m"))
        assertEquals(listOf("$me:m", "trace:$me:m"), screen.items.map { it.key })
        assertTrue(screen.say("m").open)
        assertEquals("Hide what happened to it", screen.say("m").tapName)
        with(screen.trace("m")) {
            assertEquals(listOf(
                ChatStep(ChatDot.FILLED, "12:31:05", "First sent over Bluetooth", joinBelow = true),
                ChatStep(ChatDot.RING_LIVE, null, "Through another device", joinAbove = true, joinBelow = true),
                ChatStep(ChatDot.FILLED, "12:31:08", "Anna’s device confirmed it", joinAbove = true),
            ), steps)
            assertEquals("Sealed 12:31:04. Confirmed 3 seconds after it was first sent.", footer)
            assertFalse(retract)
            assertTrue(mine)
        }
        // Closed, nothing below it.
        assertTrue(personal(page = page(sent)).all<ChatItem.Trace>().isEmpty())
    }

    @Test fun whatLayBetweenIsSaidWithCare() {
        fun middle(over: String, fewest: Int?, most: Int?) = personal(page = page(message("m", state = "in_flight",
            left = GroupChat.Left(ms("2026-12-16T12:31:05Z"), over, fewest, most))), opened = setOf("m")).trace("m").steps
        assertEquals(ChatStep(ChatDot.NONE, null, "Direct", joinAbove = true, joinBelow = true), middle("bluetooth", 1, 1)[1])
        assertEquals("Through 2 other devices", middle("bluetooth", 3, 3)[1].text)
        assertEquals(ChatDot.RING_LIVE, middle("bluetooth", 3, 3)[1].dot)
        assertEquals("Through other devices", middle("lan", 2, 5)[1].text)
        assertEquals(ChatStep(ChatDot.NONE, null, "Direct or through other devices", joinAbove = true, joinBelow = true), middle("other", 1, 4)[1])
        assertEquals("Direct or through other devices", middle("bluetooth", null, null)[1].text)
        assertEquals("First sent over Wi-Fi", middle("lan", 1, 1)[0].text)
        assertEquals("First sent over Wi-Fi", middle("direct_wifi", 1, 1)[0].text)
        assertEquals("First sent over another connection", middle("other", 1, 1)[0].text)
        assertEquals(listOf("First sent over a fixed route", "Not confirmed yet"), middle("fixed", null, null).map { it.text })
        assertEquals(listOf("First left at a mailbox", "Not confirmed yet"), middle("mailbox", null, null).map { it.text })
        assertEquals("First sent", middle("radio", 1, 1)[0].text)
    }

    /** Sent, but no receipt in its lifetime: no longer "on its way", and what happened says why (D-56 `gave_up`). */
    @Test fun aMessageWithoutAReceiptInItsLifetimeIsNotConfirmed() {
        val gaveUp = message("m", state = "unconfirmed", left = GroupChat.Left(ms("2026-12-16T12:31:05Z"), "bluetooth", 1, 1), gaveUp = true)
        val say = personal(page = page(gaveUp)).say("m")
        assertEquals("12:31, not confirmed" to ChatTone.ATTENTION, say.small to say.tone)
        val steps = personal(page = page(gaveUp), opened = setOf("m")).trace("m").steps
        assertEquals("First sent over Bluetooth", steps.first().text)
        assertEquals(ChatStep(ChatDot.RING_NONE, null, "No confirmation in time, no longer sent"), steps.last().copy(joinAbove = false, joinBelow = false))
    }

    /** It left, was sealed again and expired: its first copy may have arrived, so it is only not confirmed. */
    @Test fun anExpiredMessageThatHadLeftIsNotConfirmed() {
        val expired = message("m", state = "expired", left = GroupChat.Left(ms("2026-12-16T12:31:05Z"), "bluetooth", 1, 1))
        val say = personal(page = page(expired)).say("m")
        assertEquals("12:31, not confirmed" to ChatTone.ATTENTION, say.small to say.tone)
        val steps = personal(page = page(expired), opened = setOf("m")).trace("m").steps
        assertEquals("No confirmation in time, no longer sent", steps.last().text)
    }

    /** Review of the one chat: right after Send, in a pause between tries or sealed again, a text is queued with a path. */
    @Test fun aQueuedMessageWaitsOnlyWhileThePersonHasNoPath() {
        fun say(person: ChatPersonReach?) = personal(page = page(message("m", state = "queued")), person = person).say("m")
        assertEquals("12:31, waiting" to ChatTone.ATTENTION, say(noPath).let { it.small to it.tone })
        assertEquals("12:31, waiting" to ChatTone.ATTENTION, say(ChatPersonReach(null, true, null)).let { it.small to it.tone })
        assertEquals("12:31, on its way" to ChatTone.LIVE, say(path("bluetooth", 1, 1)).let { it.small to it.tone })
        assertEquals("not known yet is not 'no path'", "12:31, on its way" to ChatTone.LIVE, say(null).let { it.small to it.tone })
        fun trace(person: ChatPersonReach?, left: GroupChat.Left? = null) =
            personal(page = page(message("m", state = "queued", left = left)), person = person, opened = setOf("m")).trace("m")
        with(trace(noPath)) {
            assertEquals(listOf(ChatStep(ChatDot.RING_WAIT, null, "Waits on this phone for a path to Anna")), steps)
            assertEquals("Sealed 12:31:04. It goes out by itself as soon as there is a path.", footer)
        }
        with(trace(path("lan", 1, 1))) {
            assertEquals(listOf(ChatStep(ChatDot.RING_LIVE, null, "About to go out")), steps)
            assertEquals("Sealed 12:31:04.", footer)
        }
        // It left before and waits for the next try: it went out, and its receipt is still missing.
        val again = trace(path("bluetooth", 2, 2), GroupChat.Left(ms("2026-12-16T12:31:05Z"), "bluetooth", 2, 2))
        assertEquals(listOf("First sent over Bluetooth", "Through another device", "Not confirmed yet"), again.steps.map { it.text })
        assertEquals(ChatDot.RING_LIVE, again.steps.last().dot)
    }

    @Test fun withoutTheEngineFieldsOnlyTheStateIsShown() {
        fun trace(state: String?) = personal(page = page(message("m", state = state)), opened = setOf("m")).trace("m")
        assertEquals(listOf(ChatStep(ChatDot.FILLED, null, "Anna’s device confirmed it")), trace("delivered").steps)
        assertEquals("Sealed 12:31:04.", trace("delivered").footer)
        assertEquals(listOf(ChatStep(ChatDot.RING_LIVE, null, "Not confirmed yet")), trace("in_flight").steps)
        assertEquals(listOf(ChatStep(ChatDot.RING_LIVE, null, "About to go out")), trace("queued").steps)
        assertEquals("Sealed 12:31:04.", trace("queued").footer)
        assertEquals("Not delivered in time, no longer sent", trace("expired").steps.single().text)
        assertEquals("Cancelled, no longer sent", trace("cancelled").steps.single().text)
        assertEquals(ChatStep(ChatDot.RING_NONE, null, "Status unavailable"), trace(null).steps.single())
        // A confirmation without the time it left gives no duration.
        val noLeft = personal(page = page(message("m", state = "delivered", confirmed = "2026-12-16T12:31:08Z")), opened = setOf("m")).trace("m")
        assertEquals(listOf(ChatStep(ChatDot.FILLED, "12:31:08", "Anna’s device confirmed it")), noLeft.steps)
        assertEquals("Sealed 12:31:04.", noLeft.footer)
    }

    @Test fun durationsAndDaysInWhatHappened() {
        fun footer(left: String, confirmed: String, at: String = "2026-12-16T12:31:04Z") = personal(page = page(message("m", at = at,
            state = "delivered", left = GroupChat.Left(ms(left), "lan", 1, 1), confirmed = confirmed)), opened = setOf("m")).trace("m")
        assertEquals("Sealed 12:31:04. Confirmed 1 second after it was first sent.", footer("2026-12-16T12:31:05Z", "2026-12-16T12:31:05.300Z").footer)
        assertEquals("Sealed 12:31:04. Confirmed 2 minutes after it was first sent.", footer("2026-12-16T12:00:00Z", "2026-12-16T12:02:59Z").footer)
        val overnight = footer("2026-12-15T23:59:50Z", "2026-12-16T01:30:00Z", at = "2026-12-15T23:59:40Z")
        assertEquals("Sealed Yesterday, 23:59:40. Confirmed 1 hour after it was first sent.", overnight.footer)
        assertEquals("23:59:50", overnight.steps.first().time)
        assertEquals("Today, 1:30:00", overnight.steps.last().time)
        assertEquals("Confirmed 2 days after it was first sent.", footer("2026-12-13T12:00:00Z", "2026-12-15T13:00:00Z", at = "2026-12-13T12:00:00Z")
            .footer.substringAfter(". "))
    }

    @Test fun inAGroupTheSameForEveryMember() {
        val copies = listOf(
            GroupChat.Copy(ravi, "delivered", GroupChat.Left(ms("2026-12-16T12:31:05Z"), "bluetooth", 2, 2), ms("2026-12-16T12:31:08Z")),
            GroupChat.Copy(jonas, "queued"),
            GroupChat.Copy(meera, "in_flight", GroupChat.Left(ms("2026-12-16T12:31:06Z"), "lan", 1, 1)),
            GroupChat.Copy(id(42), "skipped"),
            GroupChat.Copy(anna, "unconfirmed", GroupChat.Left(null, "mailbox", null, null)),
        )
        val screen = inGroup(page = page(message("g", deliveries = copies, canRetract = true)), opened = setOf("g"))
        with(screen.trace("g")) {
            assertEquals(listOf(
                ChatStep(ChatDot.RING_NONE, null, "${SavedMessages.shortId(id(42))}: skipped"),
                ChatStep(ChatDot.RING_LIVE, null, "Anna: on its way", "First left at a mailbox."),
                ChatStep(ChatDot.RING_WAIT, null, "Jonas: waiting for a path"),
                ChatStep(ChatDot.RING_LIVE, null, "Meera: on its way", "First sent 12:31:06 over Wi-Fi, direct."),
                ChatStep(ChatDot.FILLED, null, "Ravi’s device confirmed it", "First sent 12:31:05 over Bluetooth, through another device. Confirmed 12:31:08."),
            ), steps)
            assertEquals("Sealed 12:31:04. Delivered means the device confirmed receipt. It does not tell you whether anyone read the message.", footer)
            assertTrue(retract)
        }
        assertEquals("Sealed 12:31:04. Saved here only. Nobody else was in the group when it was sent.",
            inGroup(page = page(message("g", deliveries = emptyList())), opened = setOf("g")).trace("g").footer)
        assertEquals("Sealed 12:31:04. Delivery history unavailable.",
            inGroup(page = page(message("g", deliveries = null)), opened = setOf("g")).trace("g").footer)
        assertFalse(inGroup(page = page(message("g", deliveries = null)), opened = setOf("g")).trace("g").retract)
        val states = listOf("expired" to "Ravi: not delivered in time", "cancelled" to "Ravi: cancelled",
            "cancelled_removed" to "Ravi: no longer a member", "new" to "Ravi: status unavailable")
        for ((state, text) in states) {
            val step = inGroup(page = page(message("g", deliveries = listOf(GroupChat.Copy(ravi, state)))), opened = setOf("g")).trace("g").steps.single()
            assertEquals(ChatStep(ChatDot.RING_NONE, null, text), step)
        }
        val directWifiCopy = GroupChat.Copy(ravi, "in_flight", GroupChat.Left(ms("2026-12-16T12:31:06Z"), "direct_wifi", 1, 1))
        assertEquals("First sent 12:31:06 over Wi-Fi, direct.",
            inGroup(page = page(message("g", deliveries = listOf(directWifiCopy))), opened = setOf("g")).trace("g").steps.single().detail)
    }

    // The texts.

    @Test fun everyTextHasItsEntryInTheResources() {
        assertEquals("a text in the table for each id", ChatMsg.values().toSet(), CHAT_STRINGS.keys)
        assertEquals(ChatPlural.values().toSet(), CHAT_PLURALS.keys)
        val strings = R.string::class.java.fields.associate { it.getInt(null) to it.name }
        val plurals = R.plurals::class.java.fields.associate { it.getInt(null) to it.name }
        for ((id, resource) in CHAT_STRINGS) assertEquals(chatTextName(id), strings[resource])
        for ((id, resource) in CHAT_PLURALS) assertEquals(chatPluralName(id), plurals[resource])
        for (id in ChatMsg.values()) assertTrue(id.name, ChatXmlTexts.has(chatTextName(id)))
        for (id in ChatPlural.values()) assertTrue(id.name, ChatXmlTexts.has(chatPluralName(id)))
        // Nothing in the file is left without a use, except what the activity writes itself.
        val used = ChatMsg.values().map(::chatTextName) + ChatPlural.values().map(::chatPluralName)
        assertEquals(setOf("chat_screen_back", "chat_screen_menu", "chat_screen_group_details", "chat_screen_report", "chat_screen_bytes",
            "chat_screen_busy", "chat_screen_options", "chat_screen_copy", "chat_screen_copy_label", "chat_screen_copied", "chat_screen_parts",
            "chat_screen_mute", "chat_screen_unmute", "chat_screen_muted_done", "chat_screen_unmuted_done",
            "chat_screen_near_limit", "chat_screen_too_long",
            "chat_screen_saved_will_send", "chat_screen_sent_some_rest",
            "chat_safety_code_unchecked", "chat_safety_code_check", "chat_safety_code_close"),
            ChatXmlTexts.ownStrings - used.toSet())
    }

    @Test fun noTextOfAMessageGoesIntoTheReport() {
        // The report names the person and the group; the activity passes the text itself, only to the mail app.
        val screen = inGroup(page = page(message("r", author = ravi, text = "secret plans")))
        assertFalse(screen.say("r").report!!.contains("secret"))
    }

    // Holding a message (E-75).

    @Test fun everyMessageWithTextCanBeCopiedAndOnlyOthersReported() {
        val text = "Bring the big torch, it gets dark early."
        val personalScreen = personal(page = page(message("m"), message("t", author = anna)))
        assertEquals(listOf(ChatOption.REPLY, ChatOption.COPY), personalScreen.say("m").options)
        assertEquals(text, personalScreen.say("m").copyText)
        assertEquals(listOf(ChatOption.REPLY, ChatOption.COPY, ChatOption.REPORT), personalScreen.say("t").options)
        assertEquals(text, personalScreen.say("t").copyText)
        val groupScreen = inGroup(page = page(message("m"), message("t", author = ravi)))
        assertEquals(listOf(ChatOption.COPY), groupScreen.say("m").options)
        assertEquals(text, groupScreen.say("m").copyText)
        assertEquals(listOf(ChatOption.COPY, ChatOption.REPORT), groupScreen.say("t").options)
        assertEquals(text, groupScreen.say("t").copyText)
    }

    /** E-63: how to report a message is said below the newest one, until the owner first held a message. */
    @Test fun theHoldHintStandsBelowTheNewestMessageUntilAMessageWasHeld() {
        val others = page(message("m"), message("t", author = ravi))
        val hinted = inGroup(page = others, holdHint = true)
        assertEquals(ChatItem.Note("hold", "Hold a message to copy it or to report it."), hinted.items.last())
        fun hint(screen: ChatScreen) = screen.items.any { it.key == "hold" }
        assertFalse("not once a message was held", hint(inGroup(page = others)))
        assertFalse("not without a message to report", hint(inGroup(page = page(message("m")), holdHint = true)))
        assertFalse("not on an older page", hint(inGroup(page = others, holdHint = true, newer = true)))
    }

    @Test fun onlyTheTextOfAMessageIsCopied() {
        // Not the author above it, the warnings or the time below it: those are only shown.
        val screen = inGroup(page = page(message("t", author = ravi, text = "Line one\nline two", warnings = listOf("Changed key"))))
        val say = screen.say("t")
        assertEquals("Ravi", say.author)
        assertEquals(listOf("Changed key"), say.warnings)
        assertEquals("12:31", say.small)
        assertEquals("Line one\nline two", say.copyText)
    }

    @Test fun theMenuOfAHeldMessageCopiesAndReportsWhatItShows() {
        val done = mutableListOf<String>()
        val copy: (String) -> Unit = { text -> done += "copy $text" }
        val openLinks: (String, List<LinkText.Link>) -> Unit = { id, links -> done += "links $id ${links.map { it.url }}" }
        val report: (String, String) -> Unit = { about, id -> done += "report $about, $id" }
        var now: ChatItem.Say? = inGroup(page = page(message("t", author = ravi))).say("t")
        val menu = chatSayMenu(now!!.options, copy, openLinks, report) { now }
        assertEquals(listOf(R.id.chat_copy to R.string.chat_screen_copy, R.id.chat_report to R.string.chat_screen_report),
            menu.map { it.first to it.second })
        for (row in menu) row.third()
        assertEquals(listOf("copy Bring the big torch, it gets dark early.", "report person $ravi in group $group, t"), done)
        // Retracted while the menu was open: nothing is copied or reported any more.
        done.clear()
        now = inGroup(page = page(message("t", author = ravi, text = null))).say("t")
        for (row in menu) row.third()
        assertEquals(emptyList<String>(), done)
        // An own message offers Reply and Copy.
        val own = personal(page = page(message("m"))).say("m")
        val ownMenu = chatSayMenu(own.options.filter { it != ChatOption.REPLY }, copy, openLinks, report) { own }
        assertEquals(listOf(R.id.chat_copy), ownMenu.map { it.first })
        ownMenu.single().third()
        assertEquals(listOf("copy Bring the big torch, it gets dark early."), done)
    }

    // Tappable links (design B): menu order, TalkBack's double tap, nothing in a retracted message.

    @Test fun aMessageWithALinkOffersOpenLinkBetweenCopyAndReport() {
        val text = "See https://example.com/a and http://b.example.org."
        val own = personal(page = page(message("m", text = text))).say("m")
        assertEquals(listOf(ChatOption.REPLY, ChatOption.COPY, ChatOption.OPEN_LINK), own.options)
        assertEquals(listOf("https://example.com/a", "http://b.example.org"), own.links.map { it.url })
        assertEquals("https://example.com/a", text.substring(own.links[0].start, own.links[0].end))
        assertEquals(text, own.copyText)
        val received = personal(page = page(message("t", author = anna, text = text))).say("t")
        assertEquals(listOf(ChatOption.REPLY, ChatOption.COPY, ChatOption.OPEN_LINK, ChatOption.REPORT), received.options)
        // The menu row for Open link hands over this message's links, and nothing once retracted.
        val done = mutableListOf<String>()
        val menu = chatSayMenu(received.options.filter { it != ChatOption.REPLY }, { _ -> }, { id, links -> done += "$id ${links.map { it.url }}" }, { _, _ -> }) { received }
        assertEquals(listOf(R.id.chat_copy, R.id.chat_open_link, R.id.chat_report), menu.map { it.first })
        assertEquals(listOf(R.string.chat_screen_copy, R.string.link_menu, R.string.chat_screen_report), menu.map { it.second })
        menu[1].third()
        assertEquals(listOf("t [https://example.com/a, http://b.example.org]"), done)
    }

    @Test fun aRetractedMessageHasNoLinks() {
        val screen = inGroup(page = page(message("m", text = null), message("r", author = ravi, text = null)))
        assertEquals(emptyList<LinkText.Link>(), screen.say("m").links)
        assertEquals(emptyList<ChatOption>(), screen.say("m").options)
        assertEquals(emptyList<LinkText.Link>(), screen.say("r").links)
        assertEquals(emptyList<ChatOption>(), screen.say("r").options)
        // Even the menu row built for the message before its retraction opens nothing any more.
        var now: ChatItem.Say? = screen.say("r")
        var opened = false
        val menu = chatSayMenu(listOf(ChatOption.OPEN_LINK), { _ -> }, { _, _ -> opened = true }, { _, _ -> }) { now }
        menu.single().third()
        assertFalse(opened)
        now = inGroup(page = page(message("l", author = ravi, text = "https://example.com"))).say("l")
        menu.single().third()
        assertTrue(opened)
    }

    @Test fun talkBackNamesOpenLinkOnlyWhereTheTapOpensNothingElse() {
        val text = "See https://example.com/a"
        // A received personal message opens nothing today: its double tap is Open link.
        val received = personal(page = page(message("t", author = anna, text = text))).say("t")
        assertFalse(received.opens)
        assertEquals(ChatXmlTexts.text(ChatMsg.TAP_OPEN_LINK), received.tapName)
        assertEquals("Open link", received.tapName)
        // Without a link there is no tap name, as before.
        assertNull(personal(page = page(message("t", author = anna))).say("t").tapName)
        // An own message keeps its details tap; Open link is in its menu instead.
        val own = personal(page = page(message("m", text = text))).say("m")
        assertTrue(own.opens)
        assertEquals("Show what happened to it", own.tapName)
        // A group message that can be retracted keeps "Show more".
        val retractible = inGroup(page = page(message("t", author = ravi, text = text, canRetract = true))).say("t")
        assertTrue(retractible.opens)
        assertEquals("Show more", retractible.tapName)
    }

    @Test fun aClickWithoutTouchOpensAReceivedMessagesLinks() {
        val one = LinkText.find("https://a.example.com").single()
        val two = LinkText.find("https://b.example.org").single()
        // Received (opens nothing else), one link: a click without touch opens it; several: all of them.
        assertEquals(ChatTap.Links(listOf(one)), chatTap(opens = false, links = listOf(one), recent = false, onLink = null))
        assertEquals(ChatTap.Links(listOf(one, two)), chatTap(opens = false, links = listOf(one, two), recent = false, onLink = null))
        // A finger tap beside the link on such a bubble still does nothing, as today.
        assertEquals(ChatTap.Nothing, chatTap(opens = false, links = listOf(one), recent = true, onLink = null))
        // A finger tap on a link opens that link only, on any bubble.
        assertEquals(ChatTap.Links(listOf(two)), chatTap(opens = false, links = listOf(one, two), recent = true, onLink = two))
        assertEquals(ChatTap.Links(listOf(one)), chatTap(opens = true, links = listOf(one), recent = true, onLink = one))
        // A bubble that opens details keeps its tap, with or without touch.
        assertEquals(ChatTap.Toggle, chatTap(opens = true, links = listOf(one), recent = false, onLink = null))
        assertEquals(ChatTap.Toggle, chatTap(opens = true, links = listOf(one), recent = true, onLink = null))
        assertEquals(ChatTap.Nothing, chatTap(opens = false, links = emptyList(), recent = false, onLink = null))
    }

    @Test fun aFailedPageReadKeepsTheSheetButARetractionClosesIt() {
        // No page (not read yet, or a failed read): the message may still be there, sheet stays.
        assertFalse(sheetMessageGone(null, "m"))
        assertFalse(sheetMessageGone(page(message("m", text = "https://example.com")), "m"))
        assertFalse(sheetMessageGone(page(message("m"), message("x")), "m"))
        // Retracted (no text) or gone from a successfully read page: the sheet closes.
        assertTrue(sheetMessageGone(page(message("m", text = null)), "m"))
        assertTrue(sheetMessageGone(page(message("x")), "m"))
        assertTrue(sheetMessageGone(page(), "m"))
    }

    @Test fun aRetractedOrEmptyMessageHasNothingToCopy() {
        val screen = inGroup(page = page(message("m", text = null), message("r", author = ravi, text = null),
            message("b", author = ravi, text = " \n ")))
        assertNull(screen.say("m").copyText)
        assertEquals(emptyList<ChatOption>(), screen.say("m").options)
        assertNull(screen.say("r").copyText)
        assertEquals(emptyList<ChatOption>(), screen.say("r").options)
        assertNull(screen.say("b").copyText)
        assertEquals(listOf(ChatOption.REPORT), screen.say("b").options)
    }

    @Test fun nothingIsOpenedThatCannotBe() {
        val screen = personal(page = page(message("r", author = anna)), opened = setOf("r"))
        assertTrue(screen.all<ChatItem.Trace>().isEmpty())
        assertFalse(screen.say("r").open)
    }
}
