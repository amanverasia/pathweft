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
import java.util.Calendar
import java.util.Locale
import java.util.TimeZone
import javax.xml.parsers.DocumentBuilderFactory

/** Loads the actual `res/values/delivery_check.xml` strings, plurals, and IDs for JVM tests. */
private object TestNowXmlTexts : TestNowTexts {
    private val strings = HashMap<String, String>()
    private val plurals = HashMap<String, Map<String, String>>()
    private val ids = HashSet<String>()
    val sectionByResource = LinkedHashMap<String, String>()

    init {
        val root = DocumentBuilderFactory.newInstance().newDocumentBuilder()
            .parse(File("src/main/res/values/delivery_check.xml")).documentElement
        var currentSection = ""
        for (i in 0 until root.childNodes.length) {
            val child = root.childNodes.item(i)
            if (child.nodeType == org.w3c.dom.Node.COMMENT_NODE) {
                currentSection = child.textContent.trim()
                continue
            }
            val node = child as? Element ?: continue
            val name = node.getAttribute("name")
            when (node.tagName) {
                "string" -> {
                    strings[name] = node.textContent
                    sectionByResource[name] = currentSection
                }
                "plurals" -> {
                    plurals[name] = (0 until node.childNodes.length)
                        .mapNotNull { node.childNodes.item(it) as? Element }
                        .associate { it.getAttribute("quantity") to it.textContent }
                    sectionByResource[name] = currentSection
                }
                "item" -> if (node.getAttribute("type") == "id") ids += name
            }
        }
    }

    fun has(name: String): Boolean = name in strings || name in plurals
    fun hasId(name: String): Boolean = name in ids
    fun rawString(name: String): String? = strings[name]

    override fun text(id: DeliveryCheckMsg, vararg args: Any): String =
        String.format(Locale.ENGLISH, strings.getValue(id.resource), *args)

    override fun plural(id: DeliveryCheckPlural, count: Int, vararg args: Any): String =
        String.format(Locale.ENGLISH, plurals.getValue(id.resource).getValue(if (count == 1) "one" else "other"), *args)

    override fun text(id: TestNowMsg, vararg args: Any): String =
        String.format(Locale.ENGLISH, strings.getValue(id.resource), *args)

    override fun plural(id: TestNowPlural, count: Int, vararg args: Any): String =
        String.format(Locale.ENGLISH, plurals.getValue(id.resource).getValue(if (count == 1) "one" else "other"), *args)
}

class DeliveryCheckTestNowModelTest {
    private val utc = TimeZone.getTimeZone("UTC")
    private val runMs = utcMs(2026, 12, 24, 18, 20)
    private val names = mapOf(
        "bea" to "Bea",
        "chen" to "Chen",
        "dev" to "Dev",
        "eli" to "Eli",
        "fay" to "Fay",
    )

    private fun utcMs(year: Int, month: Int, day: Int, hour: Int, minute: Int, second: Int = 0): Long =
        Calendar.getInstance(utc).apply {
            clear()
            set(year, month - 1, day, hour, minute, second)
        }.timeInMillis

    private fun ok(result: JSONObject): JSONObject = JSONObject().put("ok", true).put("result", result)
    private fun err(message: String): JSONObject = JSONObject().put("ok", false).put("error", message)

    // --- Resources & exact wording from docs/connections-design.md part 2 ---------------------

    @Test fun everyTestNowTextPluralAndIdExistsInResources() {
        assertEquals(TestNowMsg.entries.toSet(), TEST_NOW_STRINGS.keys)
        assertEquals(TestNowPlural.entries.toSet(), TEST_NOW_PLURALS.keys)
        for (msg in TestNowMsg.entries) assertTrue(msg.resource, TestNowXmlTexts.has(msg.resource))
        for (plural in TestNowPlural.entries) assertTrue(plural.resource, TestNowXmlTexts.has(plural.resource))
        for (msg in DeliveryCheckMsg.entries) assertTrue(msg.resource, TestNowXmlTexts.has(msg.resource))
        for (plural in DeliveryCheckPlural.entries) assertTrue(plural.resource, TestNowXmlTexts.has(plural.resource))

        val requiredIds = listOf(
            "delivery_check_test_heading",
            "delivery_check_test_intro",
            "delivery_check_test_now",
            "delivery_check_test_feedback",
            "delivery_check_test_summary",
            "delivery_check_test_empty",
            "delivery_check_people_list",
            "delivery_check_results_heading",
        )
        for (id in requiredIds) assertTrue(id, TestNowXmlTexts.hasId(id))

        assertFalse(TestNowXmlTexts.hasId("delivery_check_direct_slot"))
        val removedResources = listOf(
            "delivery_check_test_sent",
            "delivery_check_test_later",
            "delivery_check_test_still_waiting_count",
            "delivery_check_test_not_sent_count",
            "delivery_check_last_test_did_not_arrive_reason",
            "delivery_check_test_not_on",
            "delivery_check_test_check_off",
        )
        for (name in removedResources) assertFalse(name, TestNowXmlTexts.has(name))
    }

    /** The texts the owner has not seen in the design stay together, so none of them slips in unseen. */
    @Test fun textsOutsideTheDesignAreListed() {
        val expected = setOf(
            "delivery_check_elapsed_min",
            "delivery_check_elapsed_h",
            "delivery_check_last_test_did_not_arrive",
            "delivery_check_state_waiting_retry_title",
            "delivery_check_state_waiting_retry_text",
            "delivery_check_state_unknown_title",
            "delivery_check_step_no_way",
            "delivery_check_step_no_place",
            "delivery_check_note_no_place_yet",
            "delivery_check_step_did_not_arrive",
            "delivery_check_note_not_arrived_reason",
            "delivery_check_note_not_arrived_cancelled",
            "delivery_check_summary_not_arrived",
            "delivery_check_test_cooldown",
            "delivery_check_test_failed",
        )
        val section = "Not in the design: for the owner to see."
        assertEquals(expected, TestNowXmlTexts.sectionByResource.filterValues { it == section }.keys)
    }

    @Test fun copyMatchesDesignWordForWord() {
        assertEquals("Tests and results", TestNowXmlTexts.rawString("delivery_check_what_is_sent"))
        assertEquals("Send the results now", TestNowXmlTexts.rawString("delivery_check_send_now"))
        assertEquals("Test messages", TestNowXmlTexts.text(TestNowMsg.TEST_HEADING))
        assertEquals(
            "They go the same way as real messages.\nThey never appear in your chats.",
            TestNowXmlTexts.rawString("delivery_check_test_intro")?.replace("\\n", "\n"),
        )
        assertEquals("Results", TestNowXmlTexts.text(TestNowMsg.RESULTS_HEADING))
        assertEquals("Send a test message now", TestNowXmlTexts.text(TestNowMsg.TEST_NOW))
        assertEquals("Testing…", TestNowXmlTexts.text(TestNowMsg.TESTING))
        assertEquals("Not sent", TestNowXmlTexts.text(TestNowMsg.NOT_SENT_BADGE))
        assertEquals("Waiting", TestNowXmlTexts.text(TestNowMsg.WAITING_BADGE))

        assertEquals("Taking part", TestNowXmlTexts.text(TestNowMsg.STATE_TAKING_PART_TITLE))
        assertEquals("No test yet.", TestNowXmlTexts.text(TestNowMsg.LAST_TEST_NONE))
        assertEquals("Asked, no answer yet", TestNowXmlTexts.text(TestNowMsg.STATE_WAITING_ANSWER_TITLE))
        assertEquals(
            "The question arrived. Help test delivery may be off there, or the app is too old.",
            TestNowXmlTexts.text(TestNowMsg.STATE_WAITING_ANSWER_TEXT),
        )
        assertEquals("Question on its way", TestNowXmlTexts.text(TestNowMsg.STATE_WAITING_DELIVERY_TITLE))
        assertEquals("Bea\u2019s phone has not confirmed it yet.", TestNowXmlTexts.text(TestNowMsg.STATE_WAITING_DELIVERY_TEXT, "Bea"))
        assertEquals("Will ask again", TestNowXmlTexts.text(TestNowMsg.STATE_WAITING_RETRY_TITLE))
        assertEquals(
            "Bea\u2019s phone did not confirm the question in time. Pathweft asks again by itself.",
            TestNowXmlTexts.text(TestNowMsg.STATE_WAITING_RETRY_TEXT, "Bea"),
        )
        assertEquals("No way there now", TestNowXmlTexts.text(TestNowMsg.STATE_NO_WAY_TITLE))
        assertEquals("Not nearby, and no internet chat with Bea.", TestNowXmlTexts.text(TestNowMsg.STATE_NO_WAY_TEXT, "Bea"))
        assertEquals(
            "Not nearby, and internet chat is not working right now.",
            TestNowXmlTexts.text(TestNowMsg.STATE_NO_WAY_INTERNET_TEXT),
        )
        assertEquals("Turned off there", TestNowXmlTexts.text(TestNowMsg.STATE_OFF_TITLE))
        assertEquals("Bea turned this off.", TestNowXmlTexts.text(TestNowMsg.STATE_OFF_TEXT, "Bea"))

        assertEquals("Sent", TestNowXmlTexts.text(TestNowMsg.STEP_SENT))
        assertEquals("Not sent yet", TestNowXmlTexts.text(TestNowMsg.STEP_NOT_SENT_YET))
        assertEquals("No way yet", TestNowXmlTexts.text(TestNowMsg.STEP_NO_WAY_YET))
        assertEquals("Arrived", TestNowXmlTexts.text(TestNowMsg.STEP_ARRIVED))
        assertEquals("Did not arrive", TestNowXmlTexts.text(TestNowMsg.STEP_DID_NOT_ARRIVE))
        assertEquals(
            "It goes out by itself when there is a way, for 24 hours.",
            TestNowXmlTexts.text(TestNowMsg.NOTE_NOT_SENT_YET),
        )
        assertEquals(
            "Waits at a relay until Bea\u2019s phone looks.",
            TestNowXmlTexts.text(TestNowMsg.NOTE_AT_RELAY, "Bea"),
        )
        assertEquals("Did not arrive in 24 hours", TestNowXmlTexts.text(TestNowMsg.NOTE_NOT_ARRIVED))
        assertEquals(
            "Nobody is taking part yet. Ask your contacts to turn on Help test delivery.",
            TestNowXmlTexts.text(TestNowMsg.TEST_EMPTY),
        )
        assertEquals("The last test message is still on its way.", TestNowXmlTexts.text(TestNowMsg.TEST_STILL_WAITING))
        assertEquals(
            "Your phone sends short test messages to your contacts who also turned this on \u2014 about 3 times a day (one at night), and whenever you tap \u201CSend a test message now\u201D. They never appear in your chats and make no sound.",
            TestNowXmlTexts.text(DeliveryCheckMsg.ON_P1),
        )
        assertEquals(
            "Your phone sends the Pathweft team the results once a day, or when you tap \u201CSend the results now\u201D: when each test message was due, left and arrived, a running number for each test message, which way it went, how often it was tried and why it failed, whether you sent it with the button, and the test numbers of both phones. Also your phone model, Android version, app version and time zone, when Pathweft started, and when internet chat could or could not use your connection, and why. Never your messages, names or keys. The results are encrypted so that only the team can read them. Cloudflare stores them for us and sees your IP address. We keep them for 90 days.",
            TestNowXmlTexts.text(DeliveryCheckMsg.ON_P2),
        )
        assertEquals(
            "No report has been made yet. Your phone prepares one report a day, or when you tap \u201CSend the results now\u201D.",
            TestNowXmlTexts.text(DeliveryCheckMsg.SENT_NONE_YET),
        )
    }

    // --- Person states ------------------------------------------------------------------------

    @Test fun rendersEveryPersonStateIncludingInternetSetUpAndUnknown() {
        val now = utcMs(2026, 12, 24, 18, 20)
        val todayAt1620 = utcMs(2026, 12, 24, 16, 20)
        val yesterdayAt0915 = utcMs(2026, 12, 23, 9, 15)
        val earlierAt0705 = utcMs(2026, 12, 10, 7, 5)
        val longId = "contact_0123456789abcdef"

        val people = JSONArray()
            .put(
                JSONObject().put("id", "bea").put("state", "taking_part").put(
                    "last",
                    JSONObject().put("at_ms", todayAt1620).put("over", "bluetooth").put("took_ms", 1_100L).put("result", "delivered"),
                ),
            )
            .put(JSONObject().put("id", "chen").put("state", "taking_part").put("last", JSONObject.NULL))
            .put(JSONObject().put("id", "dev").put("state", "waiting_answer"))
            .put(JSONObject().put("id", "eli").put("state", "waiting_delivery"))
            .put(JSONObject().put("id", "mia").put("state", "waiting_retry"))
            .put(JSONObject().put("id", "fay").put("state", "no_way").put("internet_set_up", false))
            .put(JSONObject().put("id", "gia").put("state", "no_way").put("internet_set_up", true))
            .put(JSONObject().put("id", "hal").put("state", "off"))
            .put(JSONObject().put("id", longId).put("state", "future_state"))
            .put(
                JSONObject().put("id", "ian").put("state", "taking_part").put(
                    "last",
                    JSONObject().put("at_ms", yesterdayAt0915).put("over", "internet").put("took_ms", 6_000L).put("result", "delivered"),
                ),
            )
            .put(
                JSONObject().put("id", "joy").put("state", "taking_part").put(
                    "last",
                    JSONObject().put("at_ms", earlierAt0705).put("result", "expired").put("failure", "no_route"),
                ),
            )
            .put(
                JSONObject().put("id", "kay").put("state", "taking_part").put(
                    "last",
                    JSONObject().put("at_ms", todayAt1620).put("result", "something_new"),
                ),
            )

        val status = DeliveryCheckPeopleStatus.parse(JSONObject().put("people", people))
        assertTrue(status.hasPeople)
        val screen = DeliveryCheckTestNowModel.build(
            status,
            names + mapOf("gia" to "Gia", "hal" to "Hal", "ian" to "Ian", "joy" to "Joy", "kay" to "Kay", "mia" to "Mia"),
            now,
            utc,
            TestNowXmlTexts,
        )
        assertEquals(5, screen.participatingCount)
        assertTrue(screen.buttonEnabled)
        assertNull(screen.emptyNotice)
        assertNull(screen.summary)

        val r0 = screen.rows[0] as DeliveryCheckRowUi.State
        assertEquals("Taking part", r0.title)
        assertEquals("Last test today at 16:20: arrived by Bluetooth in 1.1 s", r0.subtitle)
        assertNull(r0.badge)

        val r1 = screen.rows[1] as DeliveryCheckRowUi.State
        assertEquals("Taking part", r1.title)
        assertEquals("No test yet.", r1.subtitle)
        assertNull(r1.badge)

        // Before any press/run, non-participating states do not show "Not sent".
        val r2 = screen.rows[2] as DeliveryCheckRowUi.State
        assertEquals("Asked, no answer yet", r2.title)
        assertEquals("The question arrived. Help test delivery may be off there, or the app is too old.", r2.subtitle)
        assertNull(r2.badge)

        val r3 = screen.rows[3] as DeliveryCheckRowUi.State
        assertEquals("Question on its way", r3.title)
        assertEquals("Eli\u2019s phone has not confirmed it yet.", r3.subtitle)
        assertNull(r3.badge)

        val rRetry = screen.rows[4] as DeliveryCheckRowUi.State
        assertEquals(TestNowPersonState.WAITING_RETRY, rRetry.state)
        assertEquals("Will ask again", rRetry.title)
        assertEquals("Mia\u2019s phone did not confirm the question in time. Pathweft asks again by itself.", rRetry.subtitle)
        assertNull(rRetry.badge)

        val r4 = screen.rows[5] as DeliveryCheckRowUi.State
        assertEquals("No way there now", r4.title)
        assertEquals("Not nearby, and no internet chat with Fay.", r4.subtitle)
        assertNull(r4.badge)

        val r5 = screen.rows[6] as DeliveryCheckRowUi.State
        assertEquals("No way there now", r5.title)
        assertEquals("Not nearby, and internet chat is not working right now.", r5.subtitle)
        assertNull(r5.badge)

        val r6 = screen.rows[7] as DeliveryCheckRowUi.State
        assertEquals("Turned off there", r6.title)
        assertEquals("Hal turned this off.", r6.subtitle)
        assertNull(r6.badge)

        val r7 = screen.rows[8] as DeliveryCheckRowUi.State
        assertEquals("contact_0123…", r7.name)
        assertEquals(TestNowPersonState.UNKNOWN, r7.state)
        assertEquals("Status unknown", r7.title)
        assertNull(r7.subtitle)
        assertNull(r7.badge)

        val r8 = screen.rows[9] as DeliveryCheckRowUi.State
        assertEquals("Last test yesterday at 09:15: arrived by internet relay in 6 s", r8.subtitle)

        val r9 = screen.rows[10] as DeliveryCheckRowUi.State
        assertEquals("Last test 10 Dec at 07:05: did not arrive", r9.subtitle)

        val r10 = screen.rows[11] as DeliveryCheckRowUi.State
        assertNull(r10.subtitle)

        // When a run exists, non-participating states show "Not sent".
        val withRun = DeliveryCheckTestNowModel.build(
            status,
            names + mapOf("gia" to "Gia", "hal" to "Hal", "ian" to "Ian", "joy" to "Joy", "kay" to "Kay", "mia" to "Mia"),
            now,
            utc,
            TestNowXmlTexts,
            activeRunStartedMs = now,
        )
        assertEquals("Not sent", (withRun.rows[2] as DeliveryCheckRowUi.State).badge)
        assertEquals("Not sent", (withRun.rows[4] as DeliveryCheckRowUi.State).badge)
        assertNull((withRun.rows[0] as DeliveryCheckRowUi.State).badge)
    }

    @Test fun unknownLastResultNeverLeaksRawCode() {
        val now = utcMs(2026, 12, 24, 18, 20)
        val status = DeliveryCheckPeopleStatus.parse(
            JSONObject().put(
                "people",
                JSONArray().put(
                    JSONObject().put("id", "bea").put("state", "taking_part").put(
                        "last",
                        JSONObject().put("at_ms", now).put("result", "internal_weird_code"),
                    ),
                ),
            ),
        )
        val row = DeliveryCheckTestNowModel.build(status, names, now, utc, TestNowXmlTexts).rows.single() as DeliveryCheckRowUi.State
        assertNull(row.subtitle)
        assertFalse(row.description.contains("internal_weird_code"))
    }

    // --- Test stages & ways -------------------------------------------------------------------

    @Test fun rendersEveryTestStageAndTalkBackDescription() {
        val started = utcMs(2026, 12, 24, 18, 20, 0)
        val now = utcMs(2026, 12, 24, 18, 20, 4)

        val people = JSONArray()
            .put(
                JSONObject().put("id", "bea").put("state", "taking_part").put(
                    "test",
                    JSONObject().put("started_ms", started).put("stage", "not_sent"),
                ),
            )
            .put(
                JSONObject().put("id", "chen").put("state", "taking_part").put(
                    "test",
                    JSONObject().put("started_ms", started).put("stage", "at_relay").put("left_ms", started + 1_000L).put("over", "internet"),
                ),
            )
            .put(
                JSONObject().put("id", "dev").put("state", "taking_part").put(
                    "test",
                    JSONObject().put("started_ms", started).put("stage", "left").put("left_ms", started + 2_000L).put("over", "bluetooth"),
                ),
            )
            .put(
                JSONObject().put("id", "eli").put("state", "taking_part").put(
                    "test",
                    JSONObject().put("started_ms", started).put("stage", "arrived").put("left_ms", started + 500L).put("over", "lan").put("took_ms", 2_400L),
                ),
            )
            .put(
                JSONObject().put("id", "fay").put("state", "taking_part").put(
                    "test",
                    JSONObject().put("started_ms", started).put("stage", "not_arrived").put("error", "no_route"),
                ),
            )
            .put(
                JSONObject().put("id", "gia").put("state", "taking_part").put(
                    "test",
                    JSONObject().put("started_ms", started).put("stage", "not_arrived").put("left_ms", started + 1_000L).put("over", "internet"),
                ),
            )
            .put(
                JSONObject().put("id", "hal").put("state", "taking_part").put(
                    "test",
                    JSONObject().put("started_ms", started).put("stage", "some_new_stage").put("over", "bluetooth"),
                ),
            )

        val status = DeliveryCheckPeopleStatus.parse(JSONObject().put("people", people))
        val screen = DeliveryCheckTestNowModel.build(status, names + mapOf("gia" to "Gia", "hal" to "Hal"), now, utc, TestNowXmlTexts)

        // not_sent
        val notSent = screen.rows[0] as DeliveryCheckRowUi.Progress
        assertEquals("Waiting", notSent.badge)
        assertEquals("Not sent yet", notSent.steps[0].label)
        assertEquals(TestNowStepState.PENDING, notSent.steps[0].state)
        assertEquals("No way yet", notSent.steps[1].label)
        assertEquals(TestNowStepState.PENDING, notSent.steps[1].state)
        assertEquals("Arrived", notSent.steps[2].label)
        assertEquals(TestNowStepState.PENDING, notSent.steps[2].state)
        assertEquals("It goes out by itself when there is a way, for 24 hours.", notSent.note)
        assertFalse(notSent.isInternet)
        assertTrue(notSent.description, notSent.description.contains("Bea"))
        assertTrue(notSent.description, notSent.description.contains("Waiting"))
        assertTrue(notSent.description, notSent.description.contains("Not sent yet"))

        // at_relay: ticking elapsed badge omitted from TalkBack description
        val atRelay = screen.rows[1] as DeliveryCheckRowUi.Progress
        assertEquals("3 s…", atRelay.badge)
        assertFalse(atRelay.description, atRelay.description.contains("3 s…"))
        assertEquals(TestNowStepState.DONE, atRelay.steps[0].state)
        assertEquals("Internet relay", atRelay.steps[1].label)
        assertEquals(TestNowStepState.DONE, atRelay.steps[1].state)
        assertTrue(atRelay.steps[1].isInternet)
        assertTrue(atRelay.isInternet)
        assertEquals("Waits at a relay until Chen\u2019s phone looks.", atRelay.note)

        // left: ticking elapsed badge omitted from TalkBack description
        val left = screen.rows[2] as DeliveryCheckRowUi.Progress
        assertEquals("2 s…", left.badge)
        assertFalse(left.description, left.description.contains("2 s…"))
        assertEquals("Sent", left.steps[0].label)
        assertEquals(TestNowStepState.DONE, left.steps[0].state)
        assertEquals("Bluetooth", left.steps[1].label)
        assertEquals(TestNowStepState.DONE, left.steps[1].state)
        assertEquals(TestNowStepState.PENDING, left.steps[2].state)
        assertNull(left.note)
        assertFalse(left.isInternet)

        // arrived: tookMs kept in TalkBack description
        val arrived = screen.rows[3] as DeliveryCheckRowUi.Progress
        assertEquals("2.4 s", arrived.badge)
        assertTrue(arrived.description, arrived.description.contains("2.4 s"))
        assertEquals(TestNowStepState.DONE, arrived.steps[0].state)
        assertEquals("Wi-Fi", arrived.steps[1].label)
        assertEquals(TestNowStepState.DONE, arrived.steps[1].state)
        assertEquals("Arrived", arrived.steps[2].label)
        assertEquals(TestNowStepState.DONE, arrived.steps[2].state)
        assertNull(arrived.note)

        // not_arrived without leftMs, with reason
        val notArrivedNoLeft = screen.rows[4] as DeliveryCheckRowUi.Progress
        assertNull(notArrivedNoLeft.badge)
        assertEquals("Not sent", notArrivedNoLeft.steps[0].label)
        assertEquals(TestNowStepState.FAILED, notArrivedNoLeft.steps[0].state)
        assertEquals("No way", notArrivedNoLeft.steps[1].label)
        assertEquals(TestNowStepState.PENDING, notArrivedNoLeft.steps[1].state)
        assertEquals("Did not arrive", notArrivedNoLeft.steps[2].label)
        assertEquals(TestNowStepState.FAILED, notArrivedNoLeft.steps[2].state)
        assertEquals("Did not arrive in 24 hours (no path found).", notArrivedNoLeft.note)

        // not_arrived with leftMs, no reason
        val notArrivedAfterLeft = screen.rows[5] as DeliveryCheckRowUi.Progress
        assertEquals(TestNowStepState.DONE, notArrivedAfterLeft.steps[0].state)
        assertEquals("Internet relay", notArrivedAfterLeft.steps[1].label)
        assertEquals(TestNowStepState.DONE, notArrivedAfterLeft.steps[1].state)
        assertEquals(TestNowStepState.FAILED, notArrivedAfterLeft.steps[2].state)
        assertEquals("Did not arrive in 24 hours", notArrivedAfterLeft.note)

        // unknown stage
        val unknown = screen.rows[6] as DeliveryCheckRowUi.Progress
        assertEquals(TestNowStage.UNKNOWN, unknown.stage)
        assertNull(unknown.badge)
        assertEquals(TestNowStepState.PENDING, unknown.steps[0].state)
        assertEquals(TestNowStepState.PENDING, unknown.steps[1].state)
        assertEquals(TestNowStepState.PENDING, unknown.steps[2].state)
        assertEquals("Status unknown", unknown.note)
    }

    @Test fun mapsEveryWayIncludingNullAndUnknown() {
        assertEquals(TestNowWay.BLUETOOTH, TestNowWay.parse("bluetooth"))
        assertEquals(TestNowWay.WIFI, TestNowWay.parse("lan"))
        assertEquals(TestNowWay.WIFI, TestNowWay.parse("direct_wifi"))
        assertEquals(TestNowWay.INTERNET, TestNowWay.parse("internet"))
        assertEquals(TestNowWay.OTHER, TestNowWay.parse("other"))
        assertEquals(TestNowWay.OTHER, TestNowWay.parse("fixed"))
        assertEquals(TestNowWay.OTHER, TestNowWay.parse("mailbox"))
        assertEquals(TestNowWay.OTHER, TestNowWay.parse("satellite"))
        assertNull(TestNowWay.parse(null))
        assertNull(TestNowWay.parse(""))

        val started = utcMs(2026, 12, 24, 18, 20)
        val cases = listOf(
            "bluetooth" to "Bluetooth",
            "lan" to "Wi-Fi",
            "direct_wifi" to "Wi-Fi",
            "internet" to "Internet relay",
            "other" to "Another way",
            "fixed" to "Another way",
            "mailbox" to "Another way",
            "satellite" to "Another way",
            null to "Another way",
        )
        for ((wire, expectedLabel) in cases) {
            val testObj = JSONObject().put("started_ms", started).put("stage", "arrived")
            if (wire != null) testObj.put("over", wire)
            val status = DeliveryCheckPeopleStatus.parse(
                JSONObject().put("people", JSONArray().put(JSONObject().put("id", "bea").put("state", "taking_part").put("test", testObj))),
            )
            val row = DeliveryCheckTestNowModel.build(status, names, started + 1_000L, utc, TestNowXmlTexts).rows.single() as DeliveryCheckRowUi.Progress
            assertEquals("way=$wire", expectedLabel, row.steps[1].label)
            assertEquals("isInternet for $wire", wire == "internet", row.steps[1].isInternet)
        }

        // over == null across stages: AT_RELAY -> Internet relay, LEFT/ARRIVED/NOT_ARRIVED+leftMs -> Another way, not arrived -> No way, else No way yet.
        val nullWayCases = listOf(
            Triple("at_relay", started + 100L, "Internet relay" to true),
            Triple("left", started + 100L, "Another way" to false),
            Triple("arrived", started + 100L, "Another way" to false),
            Triple("not_arrived", started + 100L, "Another way" to false),
            Triple("not_arrived", null, "No way" to false),
            Triple("not_sent", null, "No way yet" to false),
            Triple("unknown_stage", null, "No way yet" to false),
        )
        for ((stage, leftMs, expected) in nullWayCases) {
            val testObj = JSONObject().put("started_ms", started).put("stage", stage)
            if (leftMs != null) testObj.put("left_ms", leftMs)
            val status = DeliveryCheckPeopleStatus.parse(
                JSONObject().put("people", JSONArray().put(JSONObject().put("id", "bea").put("state", "taking_part").put("test", testObj))),
            )
            val row = DeliveryCheckTestNowModel.build(status, names, started + 1_000L, utc, TestNowXmlTexts).rows.single() as DeliveryCheckRowUi.Progress
            assertEquals("stage=$stage leftMs=$leftMs", expected.first, row.steps[1].label)
            assertEquals("isInternet stage=$stage leftMs=$leftMs", expected.second, row.steps[1].isInternet)
        }
    }

    // --- Malformed / missing / empty / old core -----------------------------------------------

    @Test fun toleratesOldCoreEmptyPeopleAndMalformedRows() {
        val now = utcMs(2026, 12, 24, 18, 20)

        assertFalse(DeliveryCheckPeopleStatus.parse(null).hasPeople)
        assertFalse(DeliveryCheckPeopleStatus.parse(JSONObject()).hasPeople)
        assertFalse(DeliveryCheckPeopleStatus.parse(JSONObject().put("people", JSONObject.NULL)).hasPeople)
        assertFalse(DeliveryCheckPeopleStatus.parse(JSONObject().put("people", "not-an-array")).hasPeople)

        val oldScreen = DeliveryCheckTestNowModel.build(DeliveryCheckPeopleStatus.ABSENT, names, now, utc, TestNowXmlTexts)
        assertFalse(oldScreen.hasPeople)
        assertFalse(oldScreen.buttonEnabled)
        assertNull(oldScreen.emptyNotice)
        assertNull(oldScreen.summary)
        assertTrue(oldScreen.rows.isEmpty())

        val emptyStatus = DeliveryCheckPeopleStatus.parse(JSONObject().put("people", JSONArray()))
        val emptyScreen = DeliveryCheckTestNowModel.build(emptyStatus, names, now, utc, TestNowXmlTexts)
        assertTrue(emptyScreen.hasPeople)
        assertEquals(0, emptyScreen.participatingCount)
        assertFalse(emptyScreen.buttonEnabled)
        assertEquals("Nobody is taking part yet. Ask your contacts to turn on Help test delivery.", emptyScreen.emptyNotice)

        val noisyPeople = JSONArray()
            .put(JSONObject.NULL)
            .put("bad-row")
            .put(JSONObject()) // missing id
            .put(JSONObject().put("id", 42).put("state", "taking_part")) // non-string id
            .put(JSONObject().put("id", "bea").put("state", 99).put("internet_set_up", "yes").put("last", "bad").put("test", 123))
        val noisyStatus = DeliveryCheckPeopleStatus.parse(JSONObject().put("people", noisyPeople))
        assertTrue(noisyStatus.hasPeople)
        assertEquals(1, noisyStatus.people.size)
        assertEquals(TestNowPersonState.UNKNOWN, noisyStatus.people[0].state)
        assertFalse(noisyStatus.people[0].internetSetUp)
        assertNull(noisyStatus.people[0].last)
        assertNull(noisyStatus.people[0].test)
    }

    // --- Summary line -------------------------------------------------------------------------

    @Test fun summaryOmitsZerosAndHandlesMixedAllArrivedNotArrivedAndNone() {
        val started = utcMs(2026, 12, 24, 18, 20)
        val now = started + 5_000L

        fun buildWithStages(vararg stages: String): String? {
            val arr = JSONArray()
            stages.forEachIndexed { idx, stage ->
                arr.put(
                    JSONObject().put("id", "p$idx").put("state", "taking_part")
                        .put("test", JSONObject().put("started_ms", started).put("stage", stage)),
                )
            }
            return DeliveryCheckTestNowModel.build(
                DeliveryCheckPeopleStatus.parse(JSONObject().put("people", arr)),
                emptyMap(),
                now,
                utc,
                TestNowXmlTexts,
            ).summary
        }

        assertEquals("18:20 · Arrived 1 · On the way 2 · Waiting 1", buildWithStages("arrived", "left", "at_relay", "not_sent"))
        assertEquals("18:20 · Arrived 2", buildWithStages("arrived", "arrived"))
        assertEquals("18:20 · Did not arrive 1", buildWithStages("not_arrived"))
        assertEquals("18:20 · Arrived 1 · Did not arrive 1", buildWithStages("arrived", "not_arrived"))
        assertNull(buildWithStages("some_unknown_stage"))
        assertNull(buildWithStages())

        // Finding 13: summary shows HH:mm today, Yesterday at HH:mm yesterday, 20 Dec at HH:mm older day.
        val yesterdayNow = utcMs(2026, 12, 25, 9, 0)
        val olderNow = utcMs(2026, 12, 24, 9, 0)
        val olderStart = utcMs(2026, 12, 20, 18, 20)
        fun summaryFor(startMs: Long, nowMs: Long): String? = DeliveryCheckTestNowModel.build(
            DeliveryCheckPeopleStatus.parse(
                JSONObject().put("people", JSONArray().put(
                    JSONObject().put("id", "p0").put("state", "taking_part")
                        .put("test", JSONObject().put("started_ms", startMs).put("stage", "arrived")),
                )),
            ),
            emptyMap(),
            nowMs,
            utc,
            TestNowXmlTexts,
        ).summary

        assertEquals("18:20 · Arrived 1", summaryFor(started, now))
        assertEquals("Yesterday at 18:20 · Arrived 1", summaryFor(started, yesterdayNow))
        assertEquals("20 Dec at 18:20 · Arrived 1", summaryFor(olderStart, olderNow))
    }

    // --- Testing…, 60 s timeout, backwards clock, cooldown & polling --------------------------

    @Test fun testingTimeoutBackwardsClockCooldownAndPollingInterval() {
        val t0 = utcMs(2026, 12, 24, 18, 20, 0)
        fun onePerson(stage: String?, startedMs: Long? = t0): DeliveryCheckPeopleStatus {
            val person = JSONObject().put("id", "bea").put("state", "taking_part")
            if (stage != null) {
                val test = JSONObject().put("stage", stage)
                if (startedMs != null) test.put("started_ms", startedMs)
                person.put("test", test)
            }
            return DeliveryCheckPeopleStatus.parse(JSONObject().put("people", JSONArray().put(person)))
        }

        // In flight before poll returns test.
        val inFlight = DeliveryCheckTestNowModel.build(onePerson(null), names, t0, utc, TestNowXmlTexts, testNowInFlight = true)
        assertTrue(inFlight.isTesting)
        assertEquals("Testing…", inFlight.buttonText)
        assertFalse(inFlight.buttonEnabled)
        assertEquals(1_000L, inFlight.pollIntervalMs)

        // Just tapped, before first poll populates test.
        val justTapped = DeliveryCheckTestNowModel.build(onePerson(null), names, t0 + 1_000L, utc, TestNowXmlTexts, activeRunStartedMs = t0)
        assertTrue(justTapped.isTesting)
        assertEquals(1_000L, justTapped.pollIntervalMs)

        // In progress at 59 s: still Testing….
        val at59s = DeliveryCheckTestNowModel.build(onePerson("left", t0), names, t0 + 59_999L, utc, TestNowXmlTexts)
        assertTrue(at59s.isTesting)
        assertEquals("Testing…", at59s.buttonText)
        assertFalse(at59s.buttonEnabled)
        assertEquals(1_000L, at59s.pollIntervalMs)

        // Still in progress at 60 s: Testing… ends, row stays live, poll slows to 5 s.
        val at60s = DeliveryCheckTestNowModel.build(onePerson("left", t0), names, t0 + 60_000L, utc, TestNowXmlTexts)
        assertFalse(at60s.isTesting)
        assertEquals("Send a test message now", at60s.buttonText)
        assertTrue(at60s.buttonEnabled)
        assertEquals(5_000L, at60s.pollIntervalMs)

        // All arrived ends Testing… immediately.
        val arrived = DeliveryCheckTestNowModel.build(onePerson("arrived", t0), names, t0 + 3_000L, utc, TestNowXmlTexts, activeRunStartedMs = t0)
        assertFalse(arrived.isTesting)
        assertEquals("Send a test message now", arrived.buttonText)
        assertTrue(arrived.buttonEnabled)
        assertEquals(5_000L, arrived.pollIntervalMs)

        // 30 s cooldown disables button, while polling stays at 5 s once nothing is running.
        val cooling = DeliveryCheckTestNowModel.build(
            onePerson("arrived", t0),
            names,
            t0 + 10_000L,
            utc,
            TestNowXmlTexts,
            nextPressMs = t0 + 30_000L,
        )
        assertFalse(cooling.isTesting)
        assertFalse(cooling.buttonEnabled)
        assertEquals(5_000L, cooling.pollIntervalMs)

        // Cooldown expired re-enables button and stays at 5 s poll.
        val cooled = DeliveryCheckTestNowModel.build(
            onePerson("arrived", t0),
            names,
            t0 + 30_000L,
            utc,
            TestNowXmlTexts,
            nextPressMs = t0 + 30_000L,
        )
        assertTrue(cooled.buttonEnabled)
        assertEquals(5_000L, cooled.pollIntervalMs)

        // Repeat press when older arrived rows are still present stays Testing… until newer run rows arrive.
        val repeatStale = DeliveryCheckTestNowModel.build(
            onePerson("arrived", t0),
            names,
            t0 + 31_000L,
            utc,
            TestNowXmlTexts,
            activeRunStartedMs = t0 + 30_000L,
        )
        assertTrue(repeatStale.isTesting)
        assertEquals("Testing…", repeatStale.buttonText)
        assertEquals(1_000L, repeatStale.pollIntervalMs)

        // NOT_ARRIVED without left_ms labels step 1 as "Not sent".
        val neverLeft = DeliveryCheckPeopleStatus.parse(
            JSONObject().put(
                "people",
                JSONArray().put(
                    JSONObject()
                        .put("id", "fay")
                        .put("state", "taking_part")
                        .put(
                            "test",
                            JSONObject()
                                .put("started_ms", t0)
                                .put("stage", "not_arrived")
                                .put("left_ms", JSONObject.NULL)
                                .put("error", "no_route"),
                        ),
                ),
            ),
        )
        val neverLeftRow = DeliveryCheckTestNowModel.build(neverLeft, mapOf("fay" to "Fay"), t0 + 1_000L, utc, TestNowXmlTexts)
            .rows.single() as DeliveryCheckRowUi.Progress
        assertEquals("Not sent", neverLeftRow.steps[0].label)
        assertEquals(TestNowStepState.FAILED, neverLeftRow.steps[0].state)
        assertFalse(neverLeftRow.description.contains("Sent,"))

        // Cancelled not_arrived omits "in 24 hours".
        val cancelled = DeliveryCheckPeopleStatus.parse(
            JSONObject().put(
                "people",
                JSONArray().put(
                    JSONObject()
                        .put("id", "fay")
                        .put("state", "taking_part")
                        .put(
                            "test",
                            JSONObject()
                                .put("started_ms", t0)
                                .put("stage", "not_arrived")
                                .put("error", "cancelled"),
                        ),
                ),
            ),
        )
        val cancelledRow = DeliveryCheckTestNowModel.build(cancelled, mapOf("fay" to "Fay"), t0 + 1_000L, utc, TestNowXmlTexts)
            .rows.single() as DeliveryCheckRowUi.Progress
        assertEquals("Did not arrive (cancelled).", cancelledRow.note)
        assertFalse(cancelledRow.note!!.contains("24 hours"))

        // Damaged status ignores people and falls back to old-core mode.
        val damaged = DeliveryCheckStatus.parse(
            JSONObject().put("ok", true).put(
                "result",
                JSONObject()
                    .put("available", true)
                    .put("on", true)
                    .put("damaged", true)
                    .put("people", JSONArray()),
            ),
            "0123456789abcdef0123456789abcdef",
        )
        assertFalse(damaged.hasPeople)
        assertTrue(damaged.people.isEmpty())

        // Finding 5: clock jumped back 3 s stays Testing… and elapsed badge clamps at 0 s….
        val back3s = DeliveryCheckTestNowModel.build(onePerson("left", t0), names, t0 - 3_000L, utc, TestNowXmlTexts)
        assertTrue(back3s.isTesting)
        assertEquals("0 s…", (back3s.rows.single() as DeliveryCheckRowUi.Progress).badge)

        // Finding 5: clock jumped back 1 h clears Testing… and cooldown.
        val back1h = DeliveryCheckTestNowModel.build(
            onePerson("left", t0),
            names,
            t0 - 3_600_000L,
            utc,
            TestNowXmlTexts,
            nextPressMs = t0 + 30_000L,
        )
        assertFalse(back1h.isTesting)
        assertTrue(back1h.buttonEnabled)
        assertEquals(5_000L, back1h.pollIntervalMs)

        // Finding 9: 5-min-old waiting test + fresh activeRunStartedMs stays Testing….
        val oldWaitingPlusFresh = DeliveryCheckTestNowModel.build(
            onePerson("left", t0 - 300_000L),
            names,
            t0 + 1_000L,
            utc,
            TestNowXmlTexts,
            activeRunStartedMs = t0,
        )
        assertTrue(oldWaitingPlusFresh.isTesting)
        assertEquals("Testing…", oldWaitingPlusFresh.buttonText)
        assertEquals(1_000L, oldWaitingPlusFresh.pollIntervalMs)

        // Finding 10: `later` person with immediate `not_sent` test (shared started_ms) keeps Testing… after another arrives.
        val laterStillWaiting = DeliveryCheckPeopleStatus.parse(
            JSONObject().put(
                "people",
                JSONArray()
                    .put(JSONObject().put("id", "bea").put("state", "taking_part").put(
                        "test", JSONObject().put("started_ms", t0).put("stage", "arrived").put("took_ms", 1_000L),
                    ))
                    .put(JSONObject().put("id", "chen").put("state", "taking_part").put(
                        "test", JSONObject().put("started_ms", t0).put("stage", "not_sent"),
                    )),
            ),
        )
        val laterScreen = DeliveryCheckTestNowModel.build(
            laterStillWaiting,
            names,
            t0 + 2_000L,
            utc,
            TestNowXmlTexts,
            activeRunStartedMs = t0,
        )
        assertTrue(laterScreen.isTesting)
        assertEquals("Testing…", laterScreen.buttonText)
        assertEquals(1_000L, laterScreen.pollIntervalMs)
    }

    // --- Elapsed badge, row structure equality & scale/name edge cases ------------------------

    private fun one(
        state: TestNowPersonState,
        stage: TestNowStage? = null,
        leftMs: Long? = null,
        error: String? = null,
    ) = DeliveryCheckPeopleStatus(
        hasPeople = true,
        people = listOf(
            TestNowPerson(
                id = "bea",
                state = state,
                test = stage?.let { TestNowProgress(startedMs = runMs, stage = it, leftMs = leftMs, error = error) },
            ),
        ),
    )

    private fun screen(status: DeliveryCheckPeopleStatus) =
        DeliveryCheckTestNowModel.build(status, names, runMs + 2_000L, utc, TestNowXmlTexts)

    @Test fun anEndedTestGivesWayToTheStateOfAPersonWhoNoLongerTakesPart() {
        for (stage in listOf(TestNowStage.ARRIVED, TestNowStage.NOT_ARRIVED)) {
            val off = screen(one(TestNowPersonState.OFF, stage))
            val row = off.rows.single() as DeliveryCheckRowUi.State
            assertEquals("Turned off there", row.title)
            val duringARun = DeliveryCheckTestNowModel.build(
                one(TestNowPersonState.OFF, stage), names, runMs, utc, TestNowXmlTexts, testNowInFlight = true,
            )
            assertNull("the test did go, so not \"Not sent\"", (duringARun.rows.single() as DeliveryCheckRowUi.State).badge)
            assertNull("the summary counts what the rows show", off.summary)
            assertTrue(screen(one(TestNowPersonState.TAKING_PART, stage)).rows.single() is DeliveryCheckRowUi.Progress)
        }
        // One that is still on its way stays, and counts.
        val going = screen(one(TestNowPersonState.OFF, TestNowStage.LEFT))
        assertTrue(going.rows.single() is DeliveryCheckRowUi.Progress)
        assertTrue(going.summary!!, going.summary.endsWith("On the way 1"))
    }

    @Test fun aTestInLineForAPlaceNeverSaysThatThereIsNoWay() {
        fun row(stage: TestNowStage, error: String?) =
            screen(one(TestNowPersonState.TAKING_PART, stage, error = error)).rows.single() as DeliveryCheckRowUi.Progress
        val inLine = row(TestNowStage.NOT_SENT, "probe_places_full")
        assertEquals("No free place", inLine.steps[1].label)
        assertEquals("It goes out by itself when a place is free, for 24 hours.", inLine.note)
        val ended = row(TestNowStage.NOT_ARRIVED, "probe_places_full")
        assertEquals("No free place", ended.steps[1].label)
        assertEquals("Did not arrive in 24 hours (could not be sent).", ended.note)
        assertEquals("No way yet", row(TestNowStage.NOT_SENT, null).steps[1].label)
    }

    @Test fun aStoppedNodeKeepsThePollingAndTheRun() {
        assertTrue(TestNowPoll.NODE_STOPPED.keepsPolling)
        assertTrue(TestNowPoll.NODE_STOPPED.keepsRun)
        assertTrue(TestNowPoll.NODE_STOPPED.showsUnavailable(hasPage = true, failedBefore = false))
        assertTrue(TestNowPoll.NO_ANSWER.keepsPolling)
        assertFalse(TestNowPoll.CHECK_OFF.keepsPolling)
        assertFalse(TestNowPoll.CHECK_OFF.keepsRun)
    }

    @Test fun noAnswerKeepsThePageAndLeavesTheFirstOneEmptyUntilTheRetry() {
        assertFalse(TestNowPoll.NO_ANSWER.showsUnavailable(hasPage = true, failedBefore = true))
        assertFalse(TestNowPoll.NO_ANSWER.showsUnavailable(hasPage = false, failedBefore = false))
        assertTrue(TestNowPoll.NO_ANSWER.showsUnavailable(hasPage = false, failedBefore = true))
    }

    @Test fun aFailedNameLookupIsMadeAgainAndNeverShowsAnId() {
        val ids = setOf("bea", "eli")
        val failed = TestNowNames().after(null, ids)
        assertTrue(failed.needsLookup(ids))
        assertEquals(mapOf("bea" to "A contact", "eli" to "A contact"), failed.shown(ids, "A contact"))

        val found = failed.after(mapOf("bea" to "Bea"), ids)
        assertFalse(found.needsLookup(ids))
        // Eli has no name on this phone: shown like everywhere in the app, by the short ID.
        assertEquals(mapOf("bea" to "Bea"), found.shown(ids, "A contact"))

        // Somebody new: asked again, and again after a failure; the known names stay.
        val more = ids + "sam"
        assertTrue(found.needsLookup(more))
        assertTrue(found.after(null, more).needsLookup(more))
        assertEquals(mapOf("bea" to "Bea", "sam" to "A contact"), found.after(null, more).shown(more, "A contact"))
        assertTrue(found.forNewVisit().needsLookup(ids))
        assertEquals("Bea", found.forNewVisit().after(null, ids).shown(ids, "A contact")["bea"])
    }

    @Test fun aSentTestThatDidNotArriveNeverReadsAsUnsent() {
        fun note(leftMs: Long?, error: String): String? {
            val status = one(TestNowPersonState.TAKING_PART, TestNowStage.NOT_ARRIVED, leftMs = leftMs, error = error)
            return (screen(status).rows.single() as DeliveryCheckRowUi.Progress).note
        }
        for (error in listOf("missing", "interrupted", "connect_failed", "no_route")) {
            assertEquals(error, "Did not arrive in 24 hours", note(runMs + 100L, error))
        }
        assertEquals("Did not arrive in 24 hours (no receipt arrived).", note(runMs + 100L, "receipt_timeout"))
        assertEquals("Did not arrive (cancelled).", note(runMs + 100L, "cancelled"))
        assertEquals("Did not arrive in 24 hours (no path found).", note(null, "no_route"))
    }

    @Test fun formatsElapsedMsAcrossBoundaries() {
        assertEquals("0 s…", DeliveryCheckTestNowModel.formatElapsedMs(0L, TestNowXmlTexts))
        assertEquals("0 s…", DeliveryCheckTestNowModel.formatElapsedMs(-500L, TestNowXmlTexts))
        assertEquals("59 s…", DeliveryCheckTestNowModel.formatElapsedMs(59_999L, TestNowXmlTexts))
        assertEquals("1 min…", DeliveryCheckTestNowModel.formatElapsedMs(60_000L, TestNowXmlTexts))
        assertEquals("59 min…", DeliveryCheckTestNowModel.formatElapsedMs(3_599_000L, TestNowXmlTexts))
        assertEquals("1 h…", DeliveryCheckTestNowModel.formatElapsedMs(3_600_000L, TestNowXmlTexts))
        assertEquals("5 h…", DeliveryCheckTestNowModel.formatElapsedMs(18_000_000L, TestNowXmlTexts))
    }

    @Test fun onlyTheRunningTimeLeavesARowInPlace() {
        val t0 = utcMs(2026, 12, 24, 18, 20, 0)
        fun rowAt(stage: String, nowMs: Long, tookMs: Long? = null, noteError: String? = null): DeliveryCheckRowUi.Progress {
            val test = JSONObject().put("started_ms", t0).put("left_ms", t0).put("stage", stage).put("over", "internet")
            if (tookMs != null) test.put("took_ms", tookMs)
            if (noteError != null) test.put("error", noteError)
            val status = DeliveryCheckPeopleStatus.parse(
                JSONObject().put("people", JSONArray().put(JSONObject().put("id", "bea").put("state", "taking_part").put("test", test))),
            )
            return DeliveryCheckTestNowModel.build(status, names, nowMs, utc, TestNowXmlTexts).rows.single() as DeliveryCheckRowUi.Progress
        }

        val left1 = rowAt("left", t0 + 1_000L)
        val left2 = rowAt("left", t0 + 2_000L)
        assertTrue(left1.differsOnlyInBadge(left2))
        assertFalse(left1.badge == left2.badge)

        val relay1 = rowAt("at_relay", t0 + 1_000L)
        val relay2 = rowAt("at_relay", t0 + 5_000L)
        assertTrue(relay1.differsOnlyInBadge(relay2))
        assertFalse(relay1.differsOnlyInBadge(left1))

        val arrived1 = rowAt("arrived", t0 + 2_000L, tookMs = 1_200L)
        val arrived2 = rowAt("arrived", t0 + 2_000L, tookMs = 1_300L)
        assertFalse(arrived1.differsOnlyInBadge(arrived2))

        val stepChanged = left1.copy(steps = left1.steps.map { it.copy(label = "Changed") })
        assertFalse(left1.differsOnlyInBadge(stepChanged))

        val noteChanged = left1.copy(note = "Note")
        assertFalse(left1.differsOnlyInBadge(noteChanged))

        val stateA = DeliveryCheckRowUi.State("bea", "Bea", TestNowPersonState.OFF, "t", "s", null, "d")
        val stateB = stateA.copy(badge = "Not sent")
        assertFalse(stateA.differsOnlyInBadge(stateB))
        assertFalse(stateA.differsOnlyInBadge(left1))
    }

    @Test fun handlesFortyPeopleLongNameAndDuplicateDisplayNames() {
        val t0 = utcMs(2026, 12, 24, 18, 20, 0)
        val longName = "Alexandria-Bartholomew-Chrysanthemum-Fitzgerald-Montgomery"
        val people = JSONArray()
        val contactNames = HashMap<String, String>()
        for (i in 0 until 40) {
            val id = "person_$i"
            people.put(
                JSONObject().put("id", id).put("state", "taking_part").put(
                    "test", JSONObject().put("started_ms", t0).put("stage", if (i % 2 == 0) "arrived" else "left"),
                ),
            )
            contactNames[id] = when (i) {
                0 -> longName
                1, 2 -> "Sam"
                else -> "Person $i"
            }
        }
        val status = DeliveryCheckPeopleStatus.parse(JSONObject().put("people", people))
        val screen = DeliveryCheckTestNowModel.build(status, contactNames, t0 + 3_000L, utc, TestNowXmlTexts)
        assertEquals(40, screen.participatingCount)
        assertEquals(40, screen.rows.size)
        assertEquals(40, screen.rows.map { it.id }.toSet().size)
        assertEquals(longName, screen.rows[0].name)
        assertEquals("Sam", screen.rows[1].name)
        assertEquals("Sam", screen.rows[2].name)
        assertEquals("18:20 · Arrived 20 · On the way 20", screen.summary)
    }

    // --- Duration formatting ------------------------------------------------------------------

    @Test fun formatsTookMsAcrossBoundaries() {
        assertEquals("0 s", DeliveryCheckTestNowModel.formatTookMs(-100L, TestNowXmlTexts))
        assertEquals("0.4 s", DeliveryCheckTestNowModel.formatTookMs(400L, TestNowXmlTexts))
        assertEquals("1 s", DeliveryCheckTestNowModel.formatTookMs(1_000L, TestNowXmlTexts))
        assertEquals("1.1 s", DeliveryCheckTestNowModel.formatTookMs(1_120L, TestNowXmlTexts))
        assertEquals("2.4 s", DeliveryCheckTestNowModel.formatTookMs(2_440L, TestNowXmlTexts))
        assertEquals("5 s", DeliveryCheckTestNowModel.formatTookMs(4_960L, TestNowXmlTexts))
        assertEquals("6 s", DeliveryCheckTestNowModel.formatTookMs(6_200L, TestNowXmlTexts))
        assertEquals("59 s", DeliveryCheckTestNowModel.formatTookMs(59_499L, TestNowXmlTexts))
        assertEquals("1 min", DeliveryCheckTestNowModel.formatTookMs(59_500L, TestNowXmlTexts))
        assertEquals("2 min", DeliveryCheckTestNowModel.formatTookMs(125_000L, TestNowXmlTexts))
        assertEquals("1 h", DeliveryCheckTestNowModel.formatTookMs(3_590_000L, TestNowXmlTexts))
        assertEquals("2 h", DeliveryCheckTestNowModel.formatTookMs(7_200_000L, TestNowXmlTexts))
    }

    // --- check_test_now reply parsing & plain feedback ----------------------------------------

    @Test fun parsesTestNowReplyAndNeverLeaksRawErrorCodes() {
        val sentOne = DeliveryCheckTestNowReply.parse(
            ok(JSONObject().put("sent", JSONArray().put("bea")).put("next_press_ms", 123_456L)),
        )
        assertTrue(sentOne.ok)
        assertEquals(listOf("bea"), sentOne.sent)
        assertEquals(123_456L, sentOne.nextPressMs)
        assertNull(DeliveryCheckTestNowModel.feedbackForReply(sentOne, TestNowXmlTexts))

        val mixed = DeliveryCheckTestNowReply.parse(
            ok(
                JSONObject()
                    .put("sent", JSONArray().put("bea").put("chen"))
                    .put("later", JSONArray().put("dev"))
                    .put("still_waiting", JSONArray().put("eli").put("fay"))
                    .put("not_sent", JSONArray().put("gia")),
            ),
        )
        assertNull(DeliveryCheckTestNowModel.feedbackForReply(mixed, TestNowXmlTexts))

        val stillWaitingOnly = DeliveryCheckTestNowReply.parse(
            ok(JSONObject().put("still_waiting", JSONArray().put("bea"))),
        )
        assertEquals(
            "The last test message is still on its way.",
            DeliveryCheckTestNowModel.feedbackForReply(stillWaitingOnly, TestNowXmlTexts),
        )

        val laterAndWaiting = DeliveryCheckTestNowReply.parse(
            ok(JSONObject().put("later", JSONArray().put("dev")).put("still_waiting", JSONArray().put("bea"))),
        )
        assertNull(DeliveryCheckTestNowModel.feedbackForReply(laterAndWaiting, TestNowXmlTexts))

        val emptyOk = DeliveryCheckTestNowReply.parse(ok(JSONObject()))
        assertNull(DeliveryCheckTestNowModel.feedbackForReply(emptyOk, TestNowXmlTexts))

        assertEquals(
            "Wait a moment before sending another test message.",
            DeliveryCheckTestNowModel.feedbackForReply(DeliveryCheckTestNowReply.parse(err("cooldown")), TestNowXmlTexts),
        )
        assertEquals(
            "Turn Pathweft on first.",
            DeliveryCheckTestNowModel.feedbackForReply(DeliveryCheckTestNowReply.parse(err("node is stopped")), TestNowXmlTexts),
        )
        assertEquals(
            "Help test delivery is off or unavailable right now.",
            DeliveryCheckTestNowModel.feedbackForReply(DeliveryCheckTestNowReply.parse(err("delivery check is unavailable")), TestNowXmlTexts),
        )
        // Anything else is one plain sentence.
        for (alias in listOf("check:busy", "check:timeout", "unknown native operation")) {
            val reply = DeliveryCheckTestNowReply.parse(err(alias))
            assertEquals(alias, TestNowErrorKind.UNKNOWN, reply.errorKind)
            assertEquals("Could not send a test message. Try again.", DeliveryCheckTestNowModel.feedbackForReply(reply, TestNowXmlTexts))
        }

        val rawError = "internal_sql_error_xyz_99"
        val unknownReply = DeliveryCheckTestNowReply.parse(err(rawError))
        assertFalse(unknownReply.ok)
        assertEquals(TestNowErrorKind.UNKNOWN, unknownReply.errorKind)
        val unknownText = DeliveryCheckTestNowModel.feedbackForReply(unknownReply, TestNowXmlTexts)
        assertNotNull(unknownText)
        assertEquals("Could not send a test message. Try again.", unknownText)
        assertFalse(unknownText!!.contains(rawError))

        val nullReply = DeliveryCheckTestNowReply.parse(null)
        assertNotNull(nullReply.errorKind)
        assertEquals("Could not send a test message. Try again.", DeliveryCheckTestNowModel.feedbackForReply(nullReply, TestNowXmlTexts))

        val missingResult = DeliveryCheckTestNowReply.parse(JSONObject().put("ok", true))
        assertFalse(missingResult.ok)
        assertEquals("Could not send a test message. Try again.", DeliveryCheckTestNowModel.feedbackForReply(missingResult, TestNowXmlTexts))
    }
}
