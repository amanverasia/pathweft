package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import java.time.Instant
import java.time.ZoneId
import java.util.Locale

class RawLogTest {
    private fun ms(text: String) = Instant.parse(text).toEpochMilli()
    private val now = ms("2026-12-16T12:32:00Z")
    private val anna = "%064x".format(1)
    private val stranger = "%064x".format(2)
    private val times = NetworkTimes(ZoneId.of("UTC"), Locale.ENGLISH, is24Hour = true)

    private fun event(
        at: String,
        what: String,
        contact: String? = null,
        hops: Int? = null,
        count: Long? = null,
        over: String? = null,
        transport: String? = null,
    ) = JSONObject().put("at_ms", ms(at)).put("what", what).also { row ->
        contact?.let { row.put("contact", it) }
        hops?.let { row.put("hops", it) }
        count?.let { row.put("count", it) }
        over?.let { row.put("over", it) }
        transport?.let { row.put("transport", it) }
    }

    private fun lines(vararg events: JSONObject, at: NetworkTimes = times) =
        RawLog.lines(JSONObject().put("people", JSONArray()).put("lately", JSONArray(events.toList())), mapOf(anna to "Anna"), at, now,
            XmlTexts, SettingsXmlTexts).map { it.time + "  " + it.text }

    @Test fun everyKindOfLineNewestFirstAsTheNodeSendsIt() {
        assertEquals(listOf(
            "12:31:05  Anna’s device confirmed a message",
            "12:29:00  Found a path to Anna, 2 hops",
            "12:28:00  Found a path to Anna, direct",
            "12:27:00  Found a path to Anna",
            "12:25:00  Lost the path to Anna",
            "12:20:00  Passed on 3 packets",
            "12:19:00  Passed on 1 packet",
            "12:10:00  Link opened over Bluetooth",
            "12:09:00  Link closed over Same Wi-Fi",
            "12:08:50  Link opened over Wi-Fi Aware",
            "12:08:40  Link closed over Wi-Fi Direct",
            "12:08:30  Link opened over Direct Wi-Fi",
            "12:08:00  Link opened over another connection",
        ), lines(
            event("2026-12-16T12:31:05Z", "confirmed", anna),
            event("2026-12-16T12:29:00Z", "path_found", anna, hops = 2),
            event("2026-12-16T12:28:00Z", "path_found", anna, hops = 1),
            event("2026-12-16T12:27:00Z", "path_found", anna),
            event("2026-12-16T12:25:00Z", "path_lost", anna),
            event("2026-12-16T12:20:00Z", "passed_on", count = 3),
            event("2026-12-16T12:19:00Z", "passed_on"),
            event("2026-12-16T12:10:00Z", "link_opened", over = "bluetooth"),
            event("2026-12-16T12:09:00Z", "link_closed", over = "lan"),
            event("2026-12-16T12:08:50Z", "link_opened", over = "direct_wifi", transport = "wifi_aware"),
            event("2026-12-16T12:08:40Z", "link_closed", over = "direct_wifi", transport = "wifi_direct"),
            event("2026-12-16T12:08:30Z", "link_opened", over = "direct_wifi"),
            event("2026-12-16T12:08:00Z", "link_opened", over = "other"),
        ))
    }

    @Test fun somebodyWithoutANameIsNamedByTheStartOfTheirIdAndNeverByAllOfIt() {
        val shown = lines(event("2026-12-16T12:31:00Z", "confirmed", stranger)).single()
        assertEquals("12:31:00  000000000000…’s device confirmed a message", shown)
        assertFalse(shown.contains(stranger))
    }

    @Test fun anEarlierDayIsNamedAndTheTwelveHourClockIsFollowed() {
        assertEquals(listOf("15 Dec, 21:04:00  Lost the path to Anna"), lines(event("2026-12-15T21:04:00Z", "path_lost", anna)))
        val twelve = NetworkTimes(ZoneId.of("UTC"), Locale.US, is24Hour = false)
        assertEquals(listOf("9:04:00 PM  Lost the path to Anna"), lines(event("2026-12-16T21:04:00Z", "path_lost", anna), at = twelve))
    }

    @Test fun aLineOfAKindThisAppDoesNotKnowShowsItsWordAndBrokenLinesAreLeftOut() {
        assertEquals(listOf("12:00:00  something_new"), lines(
            event("2026-12-16T12:00:00Z", "something_new"),
            JSONObject().put("what", "confirmed"),
            JSONObject().put("at_ms", now),
        ))
        assertTrue(RawLog.lines(JSONObject(), emptyMap(), times, now, XmlTexts, SettingsXmlTexts).isEmpty())
    }
}
