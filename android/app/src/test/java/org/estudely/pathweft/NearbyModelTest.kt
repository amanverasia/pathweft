package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.w3c.dom.Element
import java.io.File
import java.time.Instant
import java.time.ZoneId
import java.util.Locale
import javax.xml.parsers.DocumentBuilderFactory

/** The texts Nearby really shows: read from `res/values/nearby.xml`, so a change there is seen here. */
internal object NearbyXmlTexts : NearbyTexts {
    private val strings = HashMap<String, String>()
    private val plurals = HashMap<String, Map<String, String>>()

    init {
        val root = DocumentBuilderFactory.newInstance().newDocumentBuilder()
            .parse(File("src/main/res/values/nearby.xml")).documentElement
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
    override fun text(id: NearbyMsg, vararg args: Any): String =
        String.format(Locale.ENGLISH, strings.getValue("nearby_" + id.name.lowercase()), *args)
    override fun plural(id: NearbyPlural, count: Int, vararg args: Any): String =
        String.format(Locale.ENGLISH, plurals.getValue("nearby_" + id.name.lowercase()).getValue(if (count == 1) "one" else "other"), *args)
}

class NearbyModelTest {
    private val texts = NearbyXmlTexts
    private val zone = ZoneId.of("UTC")
    private fun ms(text: String) = Instant.parse(text).toEpochMilli()
    private val now = ms("2026-12-28T18:21:00Z")
    private val regionTexts = RegionTexts("Bluetooth is off", "Pathweft needs it to find devices nearby.",
        "Turn on Bluetooth", "Pathweft needs permission for Nearby devices to find devices nearby.", "Allow",
        "This phone has no Bluetooth.", "Bluetooth links need Android 10 or later.")

    private fun status(
        name: String? = "Kite", signs: String = "K7QD", changed: Boolean = false,
        devices: Int = 3, old: Int = 0, unread: Int = 0, clockOk: Boolean = true, busy: Boolean = false,
        waitMs: Long = 0, latest: NearbyLatest? = null,
    ) = NearbyStatus(name, signs, changed, devices, old, unread, clockOk, busy, waitMs, latest)

    private fun message(
        seq: Long, author: String = "a".repeat(64), name: String = "Kite", signs: String = "K7QD",
        text: String = "Is the food stall still open?", at: String = "2026-12-28T18:02:00Z", own: Boolean = false,
        state: String? = null, same: Long? = null, written: Long? = ms(at), age: Long = 0,
    ) = NearbyMessage("id-$seq", seq, author, name, signs, text, written, age, own, state, same)

    private fun input(
        running: Boolean = true, known: Boolean? = true, status: NearbyStatus? = status(),
        messages: List<NearbyMessage> = listOf(message(1)), region: NearbyRegion = NearbyRegion.NONE,
        bt: Boolean = true, wifi: Boolean = true, bottom: Long? = null, nowMs: Long = now, statusAge: Long = 0,
    ) = NearbyInput(running, known, status, messages, messages.maxOfOrNull { it.seq } ?: 0, region, bt, wifi,
        nowMs, zone, true, bottom, statusAgeMs = statusAge, regionTexts = regionTexts)

    private fun screen(input: NearbyInput) = NearbyModel.build(input, texts)

    // Every text exists in nearby.xml, and no other text is there unused.
    @Test fun everyNearbyTextIsInTheXml() {
        val expected = NearbyMsg.values().map { "nearby_" + it.name.lowercase() }.toSet() +
            NearbyPlural.values().map { "nearby_" + it.name.lowercase() }.toSet()
        for (id in NearbyMsg.values()) {
            assertTrue("missing nearby_" + id.name.lowercase(), NearbyXmlTexts.has("nearby_" + id.name.lowercase()))
            assertTrue(id.name, texts.text(id, "A", "B", "C", "D").isNotEmpty())
        }
        for (id in NearbyPlural.values()) {
            assertTrue("missing nearby_" + id.name.lowercase(), NearbyXmlTexts.has("nearby_" + id.name.lowercase()))
            assertTrue(texts.plural(id, 1, 1).isNotEmpty())
            assertTrue(texts.plural(id, 3, 3).isNotEmpty())
        }
        // The xml holds no string the model does not use.
        val root = DocumentBuilderFactory.newInstance().newDocumentBuilder()
            .parse(File("src/main/res/values/nearby.xml")).documentElement
        val names = (0 until root.childNodes.length).mapNotNull {
            (root.childNodes.item(it) as? Element)?.getAttribute("name")?.takeIf { n -> n.isNotBlank() }
        }
        assertEquals(expected, names.toSet())
    }

    @Test fun theChannelAsDrawn() {
        val sameTime = ms("2026-12-28T17:40:00Z")
        val messages = listOf(
            message(1),
            message(2, author = "b".repeat(64), name = "Moss", signs = "92HF", text = "Yes, until 20:00.",
                at = "2026-12-28T18:03:00Z"),
            message(3, author = "me", name = "Kite", text = "Thanks! Going there now.",
                at = "2026-12-28T18:05:00Z", own = true, state = "passed_on"),
            message(4, author = "c".repeat(64), name = "Kite", signs = "M3XA", text = "Free tickets, write to me",
                at = "2026-12-28T18:11:00Z", same = sameTime),
            message(5, author = "d".repeat(64), name = "Juniper", signs = "TT4C",
                text = "The last bus leaves at 22:40, see example.org/bus", at = "2026-12-28T18:19:00Z"),
            message(6, author = "me", name = "Kite", text = "Anyone at the gate?",
                at = "2026-12-28T18:20:00Z", own = true, state = "waiting"),
        )
        val shown = screen(input(messages = messages))
        assertEquals("Public · 3 devices connected", shown.subtitle)
        assertNull(shown.strip)
        assertNull(shown.empty)
        assertEquals(6, shown.messages.size)
        val first = shown.messages[0]
        assertEquals("Kite", first.authorName); assertEquals("K7QD", first.signs)
        assertEquals("18:02", first.small)
        assertEquals("Kite, signs K 7 Q D. Is the food stall still open? 18:02.", first.description)
        assertTrue(first.canReport); assertFalse(first.passedOn)
        assertEquals("18:05 · passed on", shown.messages[2].small)
        assertNull(shown.messages[2].authorName); assertFalse(shown.messages[2].canReport)
        assertTrue(shown.messages[2].passedOn)
        assertEquals("Not the \u2068Kite\u2069 from 17:40", shown.messages[3].sameName)
        assertEquals("18:20 · waiting for someone nearby", shown.messages[5].small)
        // The link stays plain text: the copy text is the message alone, with no link added.
        assertEquals(messages[4].text, shown.messages[4].copyText)
    }

    @Test fun nobodyDevicesAndOnlyOlder() {
        val nobody = screen(input(status = status(devices = 0), messages = emptyList()))
        assertEquals("Public", nobody.subtitle)
        val (title, body, button) = NearbyModel.emptyTexts(nobody.empty!!, input(status = status(devices = 0), messages = emptyList()), texts)
        assertEquals("Nobody nearby right now", title)
        assertEquals("Your phone keeps looking over Bluetooth and Wi-Fi. What people near you write shows here by itself.\n" +
            "It only works between phones that are near each other, with this version or newer.", body)
        assertNull(button)
        // Only what is switched on is named.
        val btOnly = NearbyModel.emptyTexts(NearbyEmpty.Nobody,
            input(status = status(devices = 0), messages = emptyList(), wifi = false), texts)
        assertTrue(btOnly.second.startsWith("Your phone keeps looking over Bluetooth."))
        val wifiOnly = NearbyModel.emptyTexts(NearbyEmpty.Nobody,
            input(status = status(devices = 0), messages = emptyList(), bt = false), texts)
        assertTrue(wifiOnly.second.startsWith("Your phone keeps looking over Wi-Fi."))

        val devices = screen(input(status = status(devices = 3), messages = emptyList()))
        assertEquals(NearbyEmpty.DevicesNoMessages(3), devices.empty)
        assertEquals("Nothing written yet", NearbyModel.emptyTexts(devices.empty!!, input(), texts).first)
        assertEquals("3 devices are connected. Write the first message.",
            NearbyModel.emptyTexts(devices.empty!!, input(), texts).second)
        val one = NearbyModel.emptyTexts(NearbyEmpty.DevicesNoMessages(1), input(), texts)
        assertEquals("1 device is connected. Write the first message.", one.second)

        val older = screen(input(status = status(devices = 0, old = 2), messages = emptyList()))
        assertEquals(NearbyEmpty.OnlyOlder, older.empty)
        assertEquals("Nobody here with this version yet", NearbyModel.emptyTexts(older.empty!!, input(), texts).first)
        assertEquals("Devices are near, but they need a newer Pathweft for this.",
            NearbyModel.emptyTexts(older.empty!!, input(), texts).second)
    }

    @Test fun offUnavailableAndBluetooth() {
        val off = screen(input(running = false, known = null, status = null, messages = emptyList()))
        assertEquals(NearbyEmpty.Off, off.empty)
        val offTexts = NearbyModel.emptyTexts(off.empty!!, input(running = false, known = null, status = null), texts)
        assertEquals(Triple("Pathweft is off", "Turn it on to read and write here.", "Open Network"), offTexts)
        assertFalse(off.canSend)

        val unavailable = screen(input(known = false, status = null, messages = emptyList()))
        assertEquals(NearbyEmpty.Unavailable, unavailable.empty)

        for ((region, expected) in listOf(
            NearbyRegion.BLUETOOTH_OFF to Triple("Bluetooth is off", "Pathweft needs it to find devices nearby.", "Turn on Bluetooth"),
            NearbyRegion.BLUETOOTH_NOT_ALLOWED to Triple("Nearby",
                "Pathweft needs permission for Nearby devices to find devices nearby.", "Allow"),
            NearbyRegion.BLUETOOTH_MISSING to Triple("Nearby", "This phone has no Bluetooth.", null),
            NearbyRegion.BLUETOOTH_TOO_OLD to Triple("Nearby", "Bluetooth links need Android 10 or later.", null),
        )) {
            val shown = screen(input(region = region, messages = emptyList(), status = status(devices = 0)))
            assertEquals(NearbyEmpty.Region(region), shown.empty)
            assertEquals(expected, NearbyModel.emptyTexts(shown.empty!!, input(region = region), texts))
            assertFalse("send stays off while $region", shown.canSend)
        }
        // With devices connected (e.g. over Wi-Fi) and messages in, Bluetooth off does not hide the channel.
        val carried = screen(input(region = NearbyRegion.BLUETOOTH_OFF))
        assertNull(carried.empty)
        assertTrue(carried.canSend)
    }

    @Test fun stripsComeOneAtATimeInOrder() {
        val clock = screen(input(status = status(clockOk = false, busy = true, changed = true)))
        assertTrue(clock.strip is NearbyStrip.Clock)
        assertEquals("Your phone’s clock looks wrong. Others may not get what you write here. Check the date and time.",
            clock.stripText)
        val busy = screen(input(status = status(busy = true, changed = true)))
        assertTrue(busy.strip is NearbyStrip.Busy)
        assertEquals("Very busy here. Your phone shows only part of the messages.", busy.stripText)
        val day = screen(input(status = status(changed = true)))
        assertEquals(NearbyStrip.NewDay("Kite", "K7QD"), day.strip)
        // The name is wrapped so a right-to-left name cannot reorder the sentence.
        assertEquals("A new day: you are now \u2068Kite\u2069 K7QD.", day.stripText)
        assertNull(screen(input(status = status(changed = true, name = null))).strip)
    }

    @Test fun ownLimitCountsDownAndBlocksSending() {
        // next_send_ms is a duration: 24,000 ms to wait, counted down from when the answer arrived.
        // (On the old reading it was a clock time, and 24,000 ms after the epoch meant "may send now".)
        val limited = screen(input(status = status(waitMs = 24_000)))
        assertEquals(24L, limited.sendAgainSeconds)
        assertFalse(limited.canSend)
        assertEquals("You can send again in 24 seconds.", texts.plural(NearbyPlural.SEND_AGAIN, 24, 24))
        assertEquals("You can send again in 1 second.", texts.plural(NearbyPlural.SEND_AGAIN, 1, 1))
        val later = screen(input(status = status(waitMs = 24_000), statusAge = 23_500))
        assertEquals(1L, later.sendAgainSeconds)
        val done = screen(input(status = status(waitMs = 24_000), statusAge = 24_000))
        assertEquals(0L, done.sendAgainSeconds); assertTrue(done.canSend)
        val free = screen(input(status = status(waitMs = 0)))
        assertEquals(0L, free.sendAgainSeconds); assertTrue(free.canSend)
    }

    @Test fun newBelowCountsOnlyPastTheBottom() {
        val messages = (1L..5L).map { message(it) }
        assertEquals(0, screen(input(messages = messages)).newBelow)
        assertEquals(2, screen(input(messages = messages, bottom = 3)).newBelow)
        assertEquals(0, screen(input(messages = messages, bottom = 5)).newBelow)
        assertEquals("3 new", NearbyModel.newLabel(3, texts.text(NearbyMsg.NEW_MANY)))
        assertEquals("99+ new", NearbyModel.newLabel(120, texts.text(NearbyMsg.NEW_MANY)))
    }

    @Test fun timeFallsBackToAgeWithoutAClock() {
        val noClock = message(1, written = null, age = 60_000)
        assertEquals("18:20", screen(input(messages = listOf(noClock))).messages[0].small)
        val noTime = message(1, written = null, age = 0)
        assertEquals("18:21", screen(input(messages = listOf(noTime))).messages[0].small)
    }

    @Test fun composerStacksForLargeTextOrNarrowScreens() {
        assertFalse(NearbyModel.composerStacked(1f, 360))
        assertTrue(NearbyModel.composerStacked(2f, 360))
        assertTrue(NearbyModel.composerStacked(1f, 320 - 1))
        assertFalse(NearbyModel.composerStacked(1.7f, 320))
    }

    @Test fun hostileNamesAndTextsAreShownSafely() {
        // Direction marks, invisible characters and controls from a stranger never reach the screen.
        val nastyName = "Ki\u202Ete\u200B\uFEFF\u0000x"
        assertEquals("Kitex", NearbySafe.name(nastyName, "Someone"))
        assertEquals("A".repeat(20) + "…", NearbySafe.name("A".repeat(80), "Someone"))
        assertEquals("Someone", NearbySafe.name("\u202E\u200B", "Someone"))
        // Many lines are cut to 8, and a long text is bounded.
        val many = (1..30).joinToString("\n") { "line $it" }
        assertEquals(8, NearbySafe.text(many).lines().size)
        assertTrue(NearbySafe.text("x".repeat(5000)).length <= NearbySafe.MAX_TEXT_CHARS + 1)
        assertFalse(NearbySafe.text("a\u202Ab\u2066c\u0007d").any { it.code in 0x202A..0x202E || it.code == 0x2066 || it.code < 32 })
        assertEquals("K7QD", NearbySafe.signs("k7\u202Eqd99"))
        assertEquals("K 7 Q D", NearbySafe.spokenSigns("K7QD"))
        assertEquals("\u2068Kite\u2069", NearbySafe.wrapped("Kite"))
        // A hostile message parsed from the node is cleaned the same way, and bad rows are dropped.
        val row = JSONObject().put("id", "id1").put("seq", 1).put("author", "auth")
            .put("name", nastyName).put("signs", "k7qd").put("text", many).put("written_at_ms", now)
            .put("age_ms", 0).put("own", false)
        val parsed = NearbyMessage.parse(row)!!
        assertEquals("Kitex", parsed.name)
        assertEquals(8, parsed.text.lines().size)
        assertNull(NearbyMessage.parse(JSONObject().put("seq", 1)))
        assertNull(NearbyMessage.parse(null))
    }

    @Test fun nodeRepliesParseAndClamp() {
        val result = JSONObject()
            .put("on", true).put("name", "Kite").put("signs", "k7qd").put("name_day_changed", true)
            .put("devices", 3).put("old_devices", 1).put("unread", 4).put("clock_ok", false).put("busy", true)
            .put("next_send_ms", 123)
            .put("latest", JSONObject().put("name", "Juniper").put("text", "The last bus leaves at 22:40"))
        val parsed = NearbyStatus.parse(result)!!
        assertEquals(123L, parsed.nextSendWaitMs)
        assertEquals("K7QD", parsed.signs)
        assertEquals("Juniper", parsed.latest!!.name)
        assertNull(NearbyStatus.parse(null))
        assertNull(NearbyStatus.parse(JSONObject()))
        val page = JSONObject().put("messages", JSONArray().put(
            JSONObject().put("id", "i").put("seq", 9).put("author", "a").put("name", "Moss").put("signs", "92HF")
                .put("text", "hi").put("written_at_ms", JSONObject.NULL).put("age_ms", 5).put("own", true)
                .put("state", "passed_on").put("same_name_before_ms", JSONObject.NULL)))
            .put("last_seq", 9)
        val (messages, last) = NearbyMessage.parsePage(page)!!
        assertEquals(9L, last); assertNull(messages[0].writtenAtMs); assertTrue(messages[0].own)
        assertNull(NearbyMessage.parsePage(JSONObject()))
        val blocked = NearbyBlocked.parseList(JSONObject().put("authors", JSONArray().put(
            JSONObject().put("author", "a1").put("name", "Kite").put("signs", "M3XA"))))
        assertEquals(listOf(NearbyBlocked("a1", "Kite", "M3XA")), blocked)
    }

    @Test fun onlyDefinitiveFailuresHideNearby() {
        // Short-lived failures keep the last answer; only nearby_off and unknown commands are definitive.
        fun failed(error: NearbyError, raw: String) = NearbyAnswer.Failed(error, raw).definitive
        assertTrue(failed(NearbyError.OFF, "nearby_off"))
        assertTrue(failed(NearbyError.OTHER, "unknown variant `nearby_status`, expected one of ..."))
        assertFalse(failed(NearbyError.OTHER, "Unknown command"))
        assertFalse(failed(NearbyError.OTHER, "Pathweft is busy. Try again."))
        assertFalse(failed(NearbyError.OTHER, "Start the network first"))
        assertFalse(failed(NearbyError.OTHER, "The request failed"))
        assertFalse(failed(NearbyError.OTHER, ""))
        // The row's OFF branch is really reached, also with no status behind it.
        assertNull(NearbyModel.row(NearbyRowInput(true, null, NearbyError.OFF), texts))
        // A transient failure with the last status kept still shows the row with that status.
        val kept = NearbyModel.row(NearbyRowInput(true, status(unread = 2, latest = NearbyLatest("Moss", "hi")), NearbyError.OTHER), texts)!!
        assertEquals("\u2068Moss\u2069: hi", kept.preview)
        assertEquals("2 new", kept.countText("99+ new"))
    }

    @Test fun secondCleaningLayerKeepsEmojiPersianAndHindi() {
        // Names: joiners, variation selectors, CGJ, Mongolian vowels and tags are dropped.
        val nasty = "Ka\u200Cya\u200D\uFE0E\uFE0F\u034F\u180B\u180E" + Character.toChars(0xE0001).concatToString() + "ta"
        assertEquals("Kayata", NearbySafe.name(nasty, "Someone"))
        // Texts: the additional marks are dropped...
        val marked = "a\u2065b\u206Ac\u206Fd\uFFF9e\uFFFBf"
        assertEquals("abcdef", NearbySafe.text(marked))
        // ...but emoji (with ZWJ), Persian and Hindi stay intact.
        val family = "👨‍👩‍👧"
        assertEquals(family, NearbySafe.text(family))
        assertEquals("سلام دنیا", NearbySafe.text("سلام دنیا"))
        assertEquals("नमस्ते", NearbySafe.text("नमस्ते"))
    }

    @Test fun personTitlesKeepTheNameAndTheSignsWhole() {
        // Twenty characters, exactly: nothing may be cut, and the signs are never the part that goes.
        val long = "AnnaFromTheStall1234"
        assertEquals(20, long.length)
        assertEquals(long to "K7QD", NearbySafe.signsTitle(long, "K7QD"))
        // A right-to-left name passes through unchanged (cleaning happened when it was read).
        val rtl = "کایت"
        assertEquals(rtl to "M3XA", NearbySafe.signsTitle(rtl, "M3XA"))
        assertEquals(rtl, NearbySafe.name(rtl, "Someone"))
    }

    @Test fun theNoticeStaysUnusedForNow() {
        assertFalse(NearbyNotify.ENABLED)
    }

    @Test fun offRowOnlyAfterTheNodeHasAnsweredOnce() {
        // With the network off, an older node that never answered nearby_status shows no row at all.
        assertNull(NearbyModel.row(NearbyRowInput(false, null, nodeAnswered = false), texts))
        val off = NearbyModel.row(NearbyRowInput(false, null, nodeAnswered = true), texts)!!
        assertEquals("Pathweft is off", off.preview)
    }

    @Test fun definitiveMeansExactlyUnknownVariant() {
        assertTrue(NearbyAnswer.Failed(NearbyError.OTHER, "unknown variant `nearby_status`, expected one of ...").definitive)
        assertFalse(NearbyAnswer.Failed(NearbyError.OTHER, "unknown field \"x\"").definitive)
        assertFalse(NearbyAnswer.Failed(NearbyError.OTHER, "Unknown command").definitive)
    }

    @Test fun aNameMustNotEndInSigns() {
        // The node's rule: a non-letter/digit, then four upper-case signs-alphabet characters.
        assertTrue(NearbySafe.nameEndsWithSigns("Kite K7QD"))
        assertTrue(NearbySafe.nameEndsWithSigns("Kite-K7QD"))
        assertTrue(NearbySafe.nameEndsWithSigns("Kite_K7QD"))
        assertFalse(NearbySafe.nameEndsWithSigns("Kite1K7QD"))
        assertTrue(NearbySafe.nameEndsWithSigns("Kite ABCD"))
        assertTrue(NearbySafe.nameEndsWithSigns("Anna 9H2K"))
        assertTrue(NearbySafe.nameEndsWithSigns("Kite AB12"))
        assertFalse(NearbySafe.nameEndsWithSigns("Mary Jane"))
        assertFalse(NearbySafe.nameEndsWithSigns("Big Bear"))
        assertFalse(NearbySafe.nameEndsWithSigns("Kite Moss"))
        assertFalse(NearbySafe.nameEndsWithSigns("Kite"))
        assertFalse(NearbySafe.nameEndsWithSigns("Moss"))
        assertFalse(NearbySafe.nameEndsWithSigns("K7QD"))
        assertFalse(NearbySafe.nameEndsWithSigns("Kite k7qd"))
        assertFalse(NearbySafe.nameEndsWithSigns("Kite ILOU"))
        assertFalse(NearbySafe.nameEndsWithSigns("Kite K7Q"))
        assertFalse(NearbySafe.nameEndsWithSigns("Anna1234"))
        assertFalse(NearbySafe.nameEndsWithSigns("Kite K7QDx"))
    }

    @Test fun rowHiddenWhenSwitchedOffWhateverTheNetworkDoes() {
        assertNull(NearbyModel.row(NearbyRowInput(false, null, nodeAnswered = true, switchedOn = false), texts))
        assertNull(NearbyModel.row(NearbyRowInput(true, status(), switchedOn = false), texts))
        assertNotNull(NearbyModel.row(NearbyRowInput(false, null, nodeAnswered = true), texts))
    }

    @Test fun receivedNamesFakingSignsAreNotShown() {
        val shown = screen(input(messages = listOf(
            message(1, name = "Kite", text = "first"),
            message(2, name = "Kite-K7QD", text = "fake one"),
            message(3, name = "Kite.K7QD", text = "fake two"),
            message(4, name = "Moss", text = "last"))))
        assertEquals(listOf("first", "last"), shown.messages.map { it.text })
        val latestFake = NearbyModel.row(NearbyRowInput(true,
            status(latest = NearbyLatest("Kite.K7QD", "fake text"))), texts)
        assertEquals(texts.text(NearbyMsg.WRITE_TO_EVERYONE), latestFake?.preview)
    }

    @Test fun rowPreviewWrapsTheLatestName() {
        val row = NearbyModel.row(NearbyRowInput(true,
            status(latest = NearbyLatest("דנה", "שלום לכולם"))), texts)
        assertTrue(row!!.preview.startsWith("\u2068דנה\u2069: "))
    }

    @Test fun pendingBlockOfferExpires() {
        assertFalse(NearbyPrefs.pendingBlockOfferable(0, 1_000_000))
        assertTrue(NearbyPrefs.pendingBlockOfferable(1_000_000, 1_000_000 + 9 * 60_000))
        assertFalse(NearbyPrefs.pendingBlockOfferable(1_000_000, 1_000_000 + 11 * 60_000))
    }

    @Test fun hiddenFakeNamesLeaveTheRegionStateAndCountNothing() {
        val shown = screen(input(messages = listOf(message(1, name = "Kite.K7QD")),
            status = status(devices = 0), region = NearbyRegion.BLUETOOTH_OFF, bottom = 0))
        assertEquals(NearbyEmpty.Region(NearbyRegion.BLUETOOTH_OFF), shown.empty)
        assertEquals(0, shown.newBelow)
    }

    @Test fun sendOutcomeNeverAnswersForAnEarlierSendOfTheSameWords() {
        NearbySendOutcome.record("ok", true)
        NearbySendOutcome.begin("ok")
        assertEquals(NearbySendOutcome.State.PENDING, NearbySendOutcome.forText("ok"))
        NearbySendOutcome.record("ok", false)
        assertEquals(NearbySendOutcome.State.FAILED, NearbySendOutcome.forText("ok"))
        NearbySendOutcome.forget()
        assertEquals(NearbySendOutcome.State.UNKNOWN, NearbySendOutcome.forText("ok"))
    }

    @Test fun manifestLetsTheAppSeeMailApps() {
        val manifest = DocumentBuilderFactory.newInstance().newDocumentBuilder()
            .parse(File("src/main/AndroidManifest.xml")).documentElement
        val queries = manifest.getElementsByTagName("queries").item(0) as Element
        val intents = queries.getElementsByTagName("intent")
        assertTrue((0 until intents.length).map { intents.item(it) as Element }.any { intent ->
            val action = intent.getElementsByTagName("action").item(0) as Element
            val data = intent.getElementsByTagName("data").item(0) as? Element
            action.getAttribute("android:name") == "android.intent.action.SENDTO" &&
                data?.getAttribute("android:scheme") == "mailto"
        })
    }

    @Test fun utcOffsetResentOnlyWhenItChanged() {
        assertTrue(NearbyStart.offsetChanged(null, 3_600))
        assertFalse(NearbyStart.offsetChanged(3_600, 3_600))
        assertTrue(NearbyStart.offsetChanged(3_600, 7_200))
    }

    @Test fun startSettingsCarryNearbySwitchAndUtcOffset() {
        val on = NearbyStart.fields(true, 19_800)
        assertTrue(on.getBoolean("nearby"))
        assertEquals(19_800, on.getInt("utc_offset_secs"))
        val off = NearbyStart.fields(false, -3_600)
        assertFalse(off.getBoolean("nearby"))
        assertEquals(-3_600, off.getInt("utc_offset_secs"))
    }

    @Test fun badNameTextSaysLengthOnlyWhenLengthIsWrong() {
        assertEquals(NearbyMsg.BAD_NAME_SHORT, NearbySafe.badNameText(NearbyError.BAD_NAME, lengthWrong = true))
        assertEquals(NearbyMsg.BAD_NAME_RESERVED, NearbySafe.badNameText(NearbyError.BAD_NAME, lengthWrong = false))
        assertEquals(NearbyMsg.BAD_NAME_RESERVED, NearbySafe.badNameText(NearbyError.RESERVED_NAME, lengthWrong = false))
        assertEquals(NearbyMsg.BAD_NAME_RESERVED, NearbySafe.badNameText(NearbyError.RESERVED_NAME, lengthWrong = true))
    }

    @Test fun lookalikeContactWarning() {
        assertEquals("This may not be your contact \u2068Anna\u2069. Names here are not checked.",
            NearbyModel.contactWarning("Anna", listOf("Anna"), texts))
        assertEquals("This may not be your contact \u2068Alice\u2069. Names here are not checked.",
            NearbyModel.contactWarning("A1ice", listOf("Alice"), texts))
        assertNull(NearbyModel.contactWarning("Moss", listOf("Anna"), texts))
        assertNull(NearbyModel.contactWarning("Anna", emptyList(), texts))
    }

    @Test fun firstStatusPendingIsLoadingNotBlank() {
        val shown = screen(input(known = null, status = null, messages = emptyList()))
        assertEquals(NearbyEmpty.Loading, shown.empty)
        val (title, body, button) = NearbyModel.emptyTexts(shown.empty!!, input(known = null, status = null), texts)
        assertEquals("Nearby", title)
        assertEquals("Please wait…", body)
        assertNull(button)
        assertFalse(shown.canSend)
    }

    @Test fun errorTextsMapExactly() {
        assertEquals(NearbyError.OFF, NearbyError.of("nearby_off"))
        assertEquals(NearbyError.BAD_NAME, NearbyError.of("nearby_bad_name"))
        assertEquals(NearbyError.RESERVED_NAME, NearbyError.of("nearby_reserved_name"))
        assertEquals(NearbyError.BAD_TEXT, NearbyError.of("nearby_bad_text"))
        assertEquals(NearbyError.TOO_FAST, NearbyError.of("nearby_too_fast"))
        assertEquals(NearbyError.CLOCK, NearbyError.of("nearby_clock"))
        assertEquals(NearbyError.NO_NAME, NearbyError.of("nearby_no_name"))
        assertEquals(NearbyError.UNKNOWN_MESSAGE, NearbyError.of("nearby_unknown"))
        assertEquals(NearbyError.OTHER, NearbyError.of("unknown field “x”"))
        assertEquals(NearbyError.OTHER, NearbyError.of(""))
    }

    @Test fun theRowInChats() {
        val latest = NearbyLatest("Juniper", "The last bus leaves at 22:40, see example.org/bus")
        val row = NearbyModel.row(NearbyRowInput(true, status(unread = 4, latest = latest)), texts)!!
        assertEquals("\u2068Juniper\u2069: The last bus leaves at 22:40, see example.org/bus", row.preview)
        assertEquals("4 new", row.countText(texts.text(NearbyMsg.NEW_MANY)))
        assertEquals("99+ new", NearbyModel.row(NearbyRowInput(true, status(unread = 150)), texts)!!.countText("99+ new"))
        assertNull(NearbyModel.row(NearbyRowInput(true, status(unread = 0)), texts)!!.countText("99+ new"))
        assertEquals("Write to everyone nearby",
            NearbyModel.row(NearbyRowInput(true, status()), texts)!!.preview)
        assertEquals("Pathweft is off", NearbyModel.row(NearbyRowInput(false, null, nodeAnswered = true), texts)!!.preview)
        // An older node, or Nearby off in the node: no row at all.
        assertNull(NearbyModel.row(NearbyRowInput(true, null, NearbyError.OTHER), texts))
        assertNull(NearbyModel.row(NearbyRowInput(true, status(), NearbyError.OFF), texts))
        assertNull(NearbyModel.row(NearbyRowInput(true, null), texts))
        // A hostile latest name and text are cleaned for the one-line preview.
        val hostile = NearbyModel.row(NearbyRowInput(true,
            status(latest = NearbyLatest("Ju\u202Eniper", "a\nb\u200Bc"))), texts)!!
        assertFalse(hostile.preview.any { it.code == 0x202E || it.code == 0x200B || it == '\n' })
    }

    @Test fun theRowIsFirstInChatsAndOutsideTheBadge() {
        val times = NetworkTimes(zone, Locale.ENGLISH, is24Hour = true)
        val snapshot = ChatInbox.Snapshot(
            listOf(ChatInbox.Row(ChatKey("a".repeat(64), false), null, "hello", now, 2)),
            listOf("a".repeat(64)), 0, false)
        val nearby = NearbyRow(true, "Juniper: The last bus…", 4, 0)
        val build = { row: NearbyRow? -> ChatsModel.build(
            ChatsInput(true, snapshot, false, emptyMap(), null, emptyMap(), null, false, now, times, nearby = row), ChatsXmlTexts) }
        val shown = build(nearby)
        assertTrue(shown.items.first() is ChatsItem.Nearby)
        val first = shown.items.first() as ChatsItem.Nearby
        assertEquals("Nearby", ChatsXmlTexts.text(ChatsMsg.NEARBY_TITLE))
        assertEquals("Juniper: The last bus…", first.preview)
        assertEquals("4 new", first.count)
        assertEquals("Nearby. Juniper: The last bus… 4 new.", first.description)
        // The badge counts only the chats below: Nearby's 4 new are not in it.
        assertEquals(2, shown.unread)
        val many = build(nearby.copy(unread = 120)).items.first() as ChatsItem.Nearby
        assertEquals("99+ new", many.count)
        // Without a Nearby row (older node), Chats is exactly as before.
        val plain = build(null)
        assertEquals(2, plain.unread)
        assertTrue(plain.items.none { it is ChatsItem.Nearby })
        // While Pathweft is off the row still leads, with the off preview.
        val off = ChatsModel.build(ChatsInput(false, null, false, emptyMap(), null, emptyMap(), null, false, now, times,
            nearby = NearbyRow(true, "Pathweft is off", 0, 0)), ChatsXmlTexts)
        assertTrue(off.items.first() is ChatsItem.Nearby)
        assertEquals(0, off.unread)
        // While search is open the row is not there, on or off.
        for (running in listOf(true, false)) {
            val searching = ChatsModel.build(ChatsInput(running, snapshot.takeIf { running }, false, emptyMap(), null,
                emptyMap(), null, false, now, times, nearby = nearby, nearbyHidden = true), ChatsXmlTexts)
            assertTrue(searching.items.none { it is ChatsItem.Nearby })
        }
    }

    @Test fun reportTextIsExactlyWhatItMayContain() {
        val report = NearbyReport("id1", "Kite", "M3XA", "Free tickets, write to me", now)
        val at = ms("2026-12-28T18:11:00Z")
        val withTime = NearbyReport("id1", "Kite", "M3XA", "Free tickets, write to me", at)
        assertEquals("Name: Kite M3XA\n\nTime: 18:11\n\nMessage:\nFree tickets, write to me\n\nWhat is wrong:\nSpam",
            withTime.toMailText("Spam", "18:11"))
        val noTime = NearbyReport("id1", "Kite", "M3XA", "Free tickets, write to me", null)
        assertEquals("Name: Kite M3XA\n\nMessage:\nFree tickets, write to me", noTime.toMailText("", "18:11"))
        assertFalse(noTime.toMailText("x", "y").contains("Time:"))
        // The sheet's own words.
        assertEquals("Report this message", texts.text(NearbyMsg.REPORT_TITLE))
        assertEquals("We get this message, its name and time, and what you add. We don’t get your name or your other messages.",
            texts.text(NearbyMsg.REPORT_INTRO))
        assertEquals("We can’t delete it from phones. It disappears after 6 hours. Is someone in danger? Call the police first.",
            texts.text(NearbyMsg.REPORT_HELP))
        assertEquals("Send report", texts.text(NearbyMsg.SEND_REPORT))
        assertEquals("Report and block", texts.text(NearbyMsg.REPORT_AND_BLOCK))
        assertEquals("Report sent.", texts.text(NearbyMsg.REPORT_SENT))
        assertEquals("Saved. It is sent when there is internet.", texts.text(NearbyMsg.REPORT_SAVED))
    }

    @Test fun firstMessageAndSettingsTextsAreWordForWord() {
        assertEquals("Before you write", texts.text(NearbyMsg.BEFORE_YOU_WRITE))
        assertEquals("Everyone nearby with Pathweft can read this, also people you don’t know. It is not encrypted for one person.",
            texts.text(NearbyMsg.EVERYONE_CAN_READ))
        assertEquals("Your name here", texts.text(NearbyMsg.YOUR_NAME))
        assertEquals("Don’t use your real name if you don’t want to be recognised. It is not linked to your contact card. Your 4 signs change every day.",
            texts.text(NearbyMsg.NAME_HELP))
        assertEquals("No threats, harassment or hate.", texts.text(NearbyMsg.RULE_1))
        assertEquals("Nothing sexual. Nothing that harms children, ever.", texts.text(NearbyMsg.RULE_2))
        assertEquals("No spam or scams, and no private details of others.", texts.text(NearbyMsg.RULE_3))
        assertEquals("Only for people of 18 and over.", texts.text(NearbyMsg.RULE_4))
        assertEquals("Messages disappear after 6 hours. You can’t take one back.", texts.text(NearbyMsg.DISAPPEAR))
        assertEquals("Terms of use", texts.text(NearbyMsg.TERMS_OF_USE))
        assertEquals("Agree and write", texts.text(NearbyMsg.AGREE_AND_WRITE))
        assertEquals("Not now", texts.text(NearbyMsg.NOT_NOW))
        assertEquals("Use 2 to 20 characters.", texts.text(NearbyMsg.BAD_NAME_SHORT))
        assertEquals("This name can’t be used here.", texts.text(NearbyMsg.BAD_NAME_RESERVED))
        // Person, block, settings.
        assertEquals("Anybody can choose this name. The 4 characters after it tell people apart today.", texts.text(NearbyMsg.PERSON_INTRO))
        assertEquals("We get this message, its name and time, what you add, your e-mail address, and the versions of Pathweft and Android.",
            texts.text(NearbyMsg.REPORT_INTRO_MAIL))
        assertEquals("Copied", texts.text(NearbyMsg.COPIED))
        assertEquals("Block \u2068Kite\u2069 M3XA?", texts.text(NearbyMsg.BLOCK_TITLE, "\u2068Kite\u2069", "M3XA"))
        assertEquals("You no longer see what they write here today. They are not told.", texts.text(NearbyMsg.BLOCK_TEXT_1))
        assertEquals("Other people still see it, and your phone still passes it on. Names change every day, so a block ends when theirs changes.",
            texts.text(NearbyMsg.BLOCK_TEXT_2))
        assertEquals("Nearby settings", texts.text(NearbyMsg.SETTINGS_TITLE))
        assertEquals("Off. New messages only show a number in Chats", texts.text(NearbyMsg.NOTIFICATIONS_OFF))
        assertEquals("Blocked", texts.text(NearbyMsg.BLOCKED))
        assertEquals("1 name", texts.plural(NearbyPlural.BLOCKED_NAMES, 1, 1))
        assertEquals("3 names", texts.plural(NearbyPlural.BLOCKED_NAMES, 3, 3))
        assertEquals("What nobody may write here", texts.text(NearbyMsg.RULES_SUB))
        assertEquals("Your phone passes on what people nearby write, also when you don’t read it and when you have blocked someone. That is how messages reach further than one phone.",
            texts.text(NearbyMsg.PASSING_ON))
        assertEquals("Messages stay on this phone for 6 hours, the latest 200 at most.", texts.text(NearbyMsg.STAY_6H))
        assertEquals("Kite · K7QD today", texts.text(NearbyMsg.NAME_TODAY, "Kite", "K7QD"))
        assertEquals("New messages nearby", texts.text(NearbyMsg.NOTIFICATION_TITLE))
    }
}

class NearbyFakeTest {
    /** Like the node: a page goes by arrival, and stands in the order the notes were written. */
    @Test fun aPageStandsInTheOrderItWasWritten() {
        fun note(seq: Long, text: String) = NearbyMessage("m$seq", seq, "bob", "Moss", "92HF", text, 1000, 0, false, null, null)
        val node = FakeNearbyNode(messages = mutableListOf(note(3, "one"), note(2, "two"), note(1, "three"), note(4, "four")))
        fun read(after: Long?, limit: Int): List<String> {
            var texts = emptyList<String>()
            node.read(after, limit) { texts = (it as NearbyAnswer.Ok).value.first.map(NearbyMessage::text) }
            return texts
        }
        assertEquals(listOf("one", "two", "three", "four"), read(null, 200))
        assertEquals(listOf("two", "three"), read(null, 2))
        assertEquals(listOf("one", "four"), read(2, 200))
    }

    /** Without `last_seq` the highest number counts, wherever it stands. */
    @Test fun theLastNumberOfAPageIsTheHighest() {
        val rows = org.json.JSONArray(listOf(3, 1, 2).map {
            JSONObject().put("id", "m$it").put("seq", it).put("author", "bob").put("name", "Moss").put("text", "hello")
        })
        assertEquals(3L, NearbyMessage.parsePage(JSONObject().put("messages", rows))!!.second)
    }

    @Test fun fakeNodeCoversBlockReportAndNames() {
        val node = FakeNearbyNode(messages = mutableListOf(
            NearbyMessage("m1", 1, "bob", "Moss", "92HF", "hello", 1000, 0, false, null, null),
            NearbyMessage("m2", 2, "kim", "Kite", "M3XA", "tickets", 2000, 0, false, null, null)))
        var blocked: List<NearbyBlocked>? = null
        node.blocked { if (it is NearbyAnswer.Ok) blocked = it.value }
        assertTrue(blocked!!.isEmpty())
        node.block("kim") { assertTrue(it is NearbyAnswer.Ok) }
        var read: List<NearbyMessage>? = null
        node.read(null, 200) { if (it is NearbyAnswer.Ok) read = it.value.first }
        assertEquals(listOf("m1"), read!!.map { it.id }) // blocked authors never read
        node.blocked { blocked = (it as NearbyAnswer.Ok).value }
        assertEquals(listOf(NearbyBlocked("kim", "Kite", "M3XA")), blocked)
        node.unblock("kim") {}
        node.read(null, 200) { read = (it as NearbyAnswer.Ok).value.first }
        assertEquals(2, read!!.size)
        var report: NearbyReport? = null
        node.reportText("m2") { report = (it as NearbyAnswer.Ok).value }
        assertEquals(NearbyReport("m2", "Kite", "M3XA", "tickets", 2000), report)
        node.reportText("nope") { assertEquals(NearbyError.UNKNOWN_MESSAGE, (it as NearbyAnswer.Failed).error) }
        node.setName("A") { assertEquals(NearbyError.BAD_NAME, (it as NearbyAnswer.Failed).error) }
        node.setName("admin") { assertEquals(NearbyError.RESERVED_NAME, (it as NearbyAnswer.Failed).error) }
        node.setName("Juniper") { assertEquals("Juniper" to "K7QD", (it as NearbyAnswer.Ok).value) }
        assertEquals("Juniper", node.status.name)
        var sent: Pair<String, Long>? = null
        node.send("hi there") { sent = (it as NearbyAnswer.Ok).value }
        assertEquals(3L, sent!!.second)
        node.markRead(3) { assertTrue(it is NearbyAnswer.Ok) }
        assertEquals(3L, node.markedReadSeq)
    }

    @Test fun fakeNodeCanRefuseEverything() {
        val node = FakeNearbyNode(failWith = NearbyError.OTHER, failRaw = "unknown command")
        node.status { assertTrue(it is NearbyAnswer.Failed) }
        node.read(null, 10) { assertTrue(it is NearbyAnswer.Failed) }
        assertNull(NearbyModel.row(NearbyRowInput(true, null, NearbyError.OTHER), NearbyXmlTexts))
    }

    @Test fun theQuietNoticeRule() {
        assertFalse(NearbyPrefs.mayNotify(false, 3, 0, 1000))
        assertFalse(NearbyPrefs.mayNotify(true, 0, 0, 1000))
        assertTrue(NearbyPrefs.mayNotify(true, 3, 0, 1000))
        assertFalse(NearbyPrefs.mayNotify(true, 3, 1000, 1000 + 9 * 60_000))
        assertTrue(NearbyPrefs.mayNotify(true, 3, 1000, 1000 + 10 * 60_000))
        assertTrue(NearbyPrefs.mayNotify(true, 3, 1000, 999)) // clock went back: may post once
    }

    @Test fun nearbyStartAndSwitchPreserveState() {
        val off = NearbyStart.fields(false, 0)
        assertFalse(off.getBoolean("nearby"))
        assertEquals(0, off.getInt("utc_offset_secs"))
        val on = NearbyStart.fields(true, 19800)
        assertTrue(on.getBoolean("nearby"))
        assertEquals(19800, on.getInt("utc_offset_secs"))
        val base = org.json.JSONObject("""{"name":"Android","listen":"0.0.0.0:0","relay":true,"contacts":[],"routes":[]}""")
        val savedOff = NodeSwitches.withSwitch(base, NodeSwitches.NEARBY, false)
        assertFalse(savedOff.getBoolean(NodeSwitches.NEARBY))
        val savedOn = NodeSwitches.withSwitch(savedOff, NodeSwitches.NEARBY, true)
        assertTrue(savedOn.getBoolean(NodeSwitches.NEARBY))
    }
}
