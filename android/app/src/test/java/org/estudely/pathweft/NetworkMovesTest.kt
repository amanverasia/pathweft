package org.estudely.pathweft

import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test
import org.w3c.dom.Element
import java.io.File
import java.util.Locale
import javax.xml.parsers.DocumentBuilderFactory

class NetworkMovesTest {
    private val xml = DocumentBuilderFactory.newInstance().newDocumentBuilder()
        .parse(File("src/main/res/values/network_moves.xml")).documentElement
    private val strings = xml.getElementsByTagName("string").let { nodes ->
        (0 until nodes.length).map { nodes.item(it) as Element }.associateBy { it.getAttribute("name") }
    }
    private val texts = object : MoveTexts {
        override fun text(id: MoveMsg, vararg args: Any): String =
            String.format(Locale.ENGLISH, strings.getValue("network_moves_" + id.name.lowercase()).textContent, *args)
    }

    private fun move(
        atMs: Long,
        contact: String = "c1",
        dir: MoveDir = MoveDir.OUT,
        over: MoveOver? = MoveOver.INTERNET,
        test: Boolean = false,
    ) = NetworkMove(atMs, contact, dir, over, test)

    private fun nameOf(id: String): String = when (id) {
        "c1" -> "Mira"
        "c2" -> "Dev"
        else -> ""
    }

    @Test fun parseHandlesMissingAndInvalidContainers() {
        assertTrue(NetworkMoves.parse(null).isEmpty())
        assertTrue(NetworkMoves.parse(JSONObject()).isEmpty())
        assertTrue(NetworkMoves.parse(JSONObject("""{"moves":null}""")).isEmpty())
        assertTrue(NetworkMoves.parse(JSONObject("""{"moves":{}}""")).isEmpty())
        assertTrue(NetworkMoves.parse(JSONObject("""{"moves":"nope"}""")).isEmpty())
        assertTrue(NetworkMoves.parse(JSONObject("""{"moves":42}""")).isEmpty())
    }

    @Test fun parseAcceptsAllDirsAndOversAndIgnoresUnknownFields() {
        val json = JSONObject(
            """{
                "moves": [
                    {"at_ms":100,"contact":"c1","dir":"out","over":"bluetooth","test":false,"extra":"ignored"},
                    {"at_ms":101,"contact":"c1","dir":"in","over":"lan","test":true,"nested":{"a":1}},
                    {"at_ms":102,"contact":"c1","dir":"out","over":"direct_wifi"},
                    {"at_ms":103,"contact":"c1","dir":"out","over":"internet","test":null},
                    {"at_ms":104,"contact":"c1","dir":"out","over":"other","test":"true"},
                    {"at_ms":105,"contact":"c1","dir":"out","over":"fixed","test":1},
                    {"at_ms":106,"contact":"c1","dir":"out","over":"mailbox"},
                    {"at_ms":107,"contact":"c1","dir":"out","over":"satellite"},
                    {"at_ms":108,"contact":"c1","dir":"out","over":null},
                    {"at_ms":109,"contact":"c1","dir":"out","over":123},
                    {"at_ms":3000000000,"contact":"c2","dir":"in"}
                ]
            }""",
        )
        assertEquals(
            listOf(
                NetworkMove(100L, "c1", MoveDir.OUT, MoveOver.BLUETOOTH, false),
                NetworkMove(101L, "c1", MoveDir.IN, MoveOver.LAN, true),
                NetworkMove(102L, "c1", MoveDir.OUT, MoveOver.DIRECT_WIFI, false),
                NetworkMove(103L, "c1", MoveDir.OUT, MoveOver.INTERNET, false),
                NetworkMove(104L, "c1", MoveDir.OUT, MoveOver.OTHER, false),
                NetworkMove(105L, "c1", MoveDir.OUT, MoveOver.FIXED, false),
                NetworkMove(106L, "c1", MoveDir.OUT, MoveOver.MAILBOX, false),
                NetworkMove(107L, "c1", MoveDir.OUT, null, false),
                NetworkMove(108L, "c1", MoveDir.OUT, null, false),
                NetworkMove(109L, "c1", MoveDir.OUT, null, false),
                NetworkMove(3000000000L, "c2", MoveDir.IN, null, false),
            ),
            NetworkMoves.parse(json),
        )
    }

    @Test fun theAnswerCarriesItsMoves() {
        val json = JSONObject("""{"moves":[{"at_ms":20,"contact":"c1","dir":"out","over":"lan"}]}""")
        assertEquals(listOf(NetworkMove(20L, "c1", MoveDir.OUT, MoveOver.LAN)), NetworkReply.parse(json).moves)
        assertTrue(NetworkReply.parse(JSONObject()).moves.isEmpty())
    }

    @Test fun parseSkipsMalformedRows() {
        val json = JSONObject(
            """{
                "moves": [
                    "not-an-object",
                    null,
                    {"contact":"c1","dir":"out"},
                    {"at_ms":-1,"contact":"c1","dir":"out"},
                    {"at_ms":1.5,"contact":"c1","dir":"out"},
                    {"at_ms":1.0,"contact":"c1","dir":"out"},
                    {"at_ms":"10","contact":"c1","dir":"out"},
                    {"at_ms":true,"contact":"c1","dir":"out"},
                    {"at_ms":10,"contact":"","dir":"out"},
                    {"at_ms":10,"contact":"   ","dir":"out"},
                    {"at_ms":10,"contact":99,"dir":"out"},
                    {"at_ms":10,"dir":"out"},
                    {"at_ms":10,"contact":"c1","dir":"sideways"},
                    {"at_ms":10,"contact":"c1","dir":"OUT"},
                    {"at_ms":10,"contact":"c1","dir":1},
                    {"at_ms":10,"contact":"c1"},
                    {"at_ms":20,"contact":"c1","dir":"out","over":"lan"}
                ]
            }""",
        )
        assertEquals(
            listOf(NetworkMove(20L, "c1", MoveDir.OUT, MoveOver.LAN, false)),
            NetworkMoves.parse(json),
        )
    }

    @Test fun sameSnapshotAndReopenNeverReplay() {
        val m1 = move(10_000L)
        val tracker = MoveTracker()
        val first = tracker.update(listOf(m1), 10_500L, animationsOn = true, ::nameOf, texts)
        assertEquals(listOf(m1), first.dots)
        assertEquals(m1, first.latest)
        assertEquals("Message to Mira left, by internet", first.text)

        val second = tracker.update(listOf(m1), 10_600L, animationsOn = true, ::nameOf, texts)
        assertTrue(second.dots.isEmpty())
        assertEquals(m1, second.latest)
        assertEquals("Message to Mira left, by internet", second.text)

        val reopened = MoveTracker(tracker.snapshot())
        val afterReopen = reopened.update(listOf(m1), 11_000L, animationsOn = true, ::nameOf, texts)
        assertTrue(afterReopen.dots.isEmpty())
        assertEquals(m1, afterReopen.latest)

        val m2 = move(11_100L, dir = MoveDir.IN, over = MoveOver.BLUETOOTH)
        val next = reopened.update(listOf(m2, m1), 11_200L, animationsOn = true, ::nameOf, texts)
        assertEquals(listOf(m2), next.dots)
        assertEquals(m2, next.latest)
        assertEquals("Mira’s phone confirmed a message", next.text)
        assertTrue(reopened.update(listOf(m2, m1), 11_300L, animationsOn = true, ::nameOf, texts).dots.isEmpty())
    }

    @Test fun backwardsClockAndDuplicateMillisecondEventsRunOnce() {
        val m1 = move(20_000L, over = MoveOver.LAN)
        val m2 = move(10_000L, contact = "c2", dir = MoveDir.IN, over = MoveOver.INTERNET)
        val tracker = MoveTracker()
        assertEquals(listOf(m1), tracker.update(listOf(m1), 20_500L, true, ::nameOf, texts).dots)
        assertEquals(listOf(m2), tracker.update(listOf(m2, m1), 10_500L, true, ::nameOf, texts).dots)
        assertTrue(tracker.update(listOf(m2, m1), 10_600L, true, ::nameOf, texts).dots.isEmpty())

        val dup = move(5_000L, over = MoveOver.BLUETOOTH)
        val dupTracker = MoveTracker()
        assertEquals(listOf(dup), dupTracker.update(listOf(dup), 5_100L, true, ::nameOf, texts).dots)
        assertEquals(listOf(dup), dupTracker.update(listOf(dup, dup), 5_200L, true, ::nameOf, texts).dots)
        assertTrue(dupTracker.update(listOf(dup, dup), 5_300L, true, ::nameOf, texts).dots.isEmpty())
    }

    @Test fun blockingAndUnblockingContactsDoNotCauseFalseReplay() {
        val a = move(1_000L, contact = "c1")
        val b = move(2_000L, contact = "c2")
        val c = move(3_000L, contact = "c3")
        val d = move(4_000L, contact = "c1", dir = MoveDir.IN)
        val tracker = MoveTracker()

        assertEquals(listOf(c), tracker.update(listOf(c, b, a), 3_100L, true, ::nameOf, texts).dots)
        // Middle contact b disappears (blocked).
        assertTrue(tracker.update(listOf(c, a), 3_200L, true, ::nameOf, texts).dots.isEmpty())
        // New event d arrives while b is still blocked.
        assertEquals(listOf(d), tracker.update(listOf(d, c, a), 4_100L, true, ::nameOf, texts).dots)
        // Middle contact b reappears (unblocked): must not replay anything.
        assertTrue(tracker.update(listOf(d, c, b, a), 4_200L, true, ::nameOf, texts).dots.isEmpty())
        // Empty reply clears displayed text but remembers seen moves.
        val empty = tracker.update(emptyList(), 4_300L, true, ::nameOf, texts)
        assertTrue(empty.dots.isEmpty())
        assertNull(empty.latest)
        assertNull(empty.text)
        assertTrue(tracker.update(listOf(d, c, b, a), 4_400L, true, ::nameOf, texts).dots.isEmpty())

        // Older unblocked contact reappearing before a seen move does not replay either.
        val reopened = MoveTracker(listOf(a, c))
        assertTrue(reopened.update(listOf(c, b, a), 3_500L, true, ::nameOf, texts).dots.isEmpty())
        assertEquals(listOf(d), reopened.update(listOf(d, c, b, a), 4_100L, true, ::nameOf, texts).dots)
    }

    @Test fun evictionRollForwardOnlyTreatsNewRowAsFreshAndCapsSnapshot() {
        val all = (1L..70L).map { i -> move(10_000L + i * 10L, contact = "c$i", over = MoveOver.LAN) }
        val tracker = MoveTracker()
        val first20 = all.take(20).asReversed()
        assertEquals(listOf(all[19]), tracker.update(first20, 10_300L, true, ::nameOf, texts).dots)
        assertTrue(tracker.update(first20, 10_310L, true, ::nameOf, texts).dots.isEmpty())

        for (end in 20 until all.size) {
            val window = all.subList(end - 19, end + 1).asReversed()
            val update = tracker.update(window, all[end].atMs + 50L, true, ::nameOf, texts)
            assertEquals(listOf(all[end]), update.dots)
            assertTrue(tracker.update(window, all[end].atMs + 60L, true, ::nameOf, texts).dots.isEmpty())
        }
        assertEquals(MoveTracker.MAX_SEEN, tracker.snapshot().size)
        assertEquals(all.takeLast(MoveTracker.MAX_SEEN), tracker.snapshot())
    }

    @Test fun ageLimitAndUnknownWayControlDot() {
        val m = move(10_000L)
        assertEquals(listOf(m), MoveTracker().update(listOf(m), 14_999L, true, ::nameOf, texts).dots)
        assertTrue(MoveTracker().update(listOf(m), 15_000L, true, ::nameOf, texts).dots.isEmpty())
        assertTrue(MoveTracker().update(listOf(m), 70_000L, true, ::nameOf, texts).dots.isEmpty())
        assertTrue(MoveTracker().update(listOf(m), 9_999L, true, ::nameOf, texts).dots.isEmpty())

        val unknownOver = move(10_000L, over = null)
        val update = MoveTracker().update(listOf(unknownOver), 10_500L, true, ::nameOf, texts)
        assertTrue(update.dots.isEmpty())
        assertEquals(unknownOver, update.latest)
        assertEquals("Message to Mira left", update.text)
    }

    @Test fun anEventIsNewOnceAndAnOlderOneIsNotNewWhenItComesBack() {
        val a = move(1_000L, contact = "c1")
        val b = move(2_000L, contact = "c2", over = null)
        val tracker = MoveTracker()
        fun isNew(vararg moves: NetworkMove) = tracker.update(moves.toList(), 90_000L, false, ::nameOf, texts).isNew
        assertFalse(isNew())
        assertTrue(isNew(a))
        assertFalse(isNew(a))
        assertTrue(isNew(b, a))
        // The other person was blocked: the older event is the latest again.
        assertFalse(isNew(a))
        assertFalse(isNew(b, a))
        // Somebody's older event comes back below the latest.
        assertFalse(isNew(b, move(1_500L, contact = "c3"), a))
    }

    @Test fun animationsOffSuppressesDotWithoutReplayingLater() {
        val m = move(10_000L)
        val tracker = MoveTracker()
        val off = tracker.update(listOf(m), 10_500L, animationsOn = false, ::nameOf, texts)
        assertTrue(off.dots.isEmpty())
        assertEquals(m, off.latest)
        assertEquals("Message to Mira left, by internet", off.text)

        val turnedOn = tracker.update(listOf(m), 10_600L, animationsOn = true, ::nameOf, texts)
        assertTrue(turnedOn.dots.isEmpty())
        assertEquals(m, turnedOn.latest)
        assertEquals("Message to Mira left, by internet", turnedOn.text)
    }

    @Test fun outAndInInOnePollAnimateInOrderAndCapAtTwo() {
        val outMove = move(10_000L, dir = MoveDir.OUT, over = MoveOver.LAN)
        val inMove = move(10_100L, dir = MoveDir.IN, over = MoveOver.LAN)
        val roundTrip = MoveTracker().update(listOf(inMove, outMove), 10_200L, true, ::nameOf, texts)
        assertEquals(listOf(outMove, inMove), roundTrip.dots)
        assertEquals(inMove, roundTrip.latest)
        assertEquals("Mira’s phone confirmed a message", roundTrip.text)

        val out1 = move(10_000L, dir = MoveDir.OUT, over = MoveOver.BLUETOOTH)
        val in1 = move(10_100L, dir = MoveDir.IN, over = MoveOver.BLUETOOTH)
        val out2 = move(10_200L, dir = MoveDir.OUT, over = MoveOver.INTERNET)
        val in2 = move(10_300L, dir = MoveDir.IN, over = MoveOver.INTERNET)
        assertEquals(
            listOf(out2, in2),
            MoveTracker().update(listOf(in2, out2, in1, out1), 10_400L, true, ::nameOf, texts).dots,
        )
    }

    @Test fun newestRowWithoutOverDoesNotSuppressEarlierEligibleDot() {
        val outLan = move(10_000L, dir = MoveDir.OUT, over = MoveOver.LAN)
        val inNoOver = move(10_100L, dir = MoveDir.IN, over = null)
        val update = MoveTracker().update(listOf(inNoOver, outLan), 10_200L, true, ::nameOf, texts)
        assertEquals(listOf(outLan), update.dots)
        assertEquals(inNoOver, update.latest)
        assertEquals("Mira’s phone confirmed a message", update.text)
    }

    @Test fun fixedRouteAndMailboxAreOnlyWords() {
        for (over in listOf(MoveOver.FIXED, MoveOver.MAILBOX)) {
            val out = move(10_000L, over = over)
            val alone = MoveTracker().update(listOf(out), 10_200L, true, ::nameOf, texts)
            assertTrue(alone.dots.isEmpty())
            assertEquals(NetworkMoves.describe(out, ::nameOf, texts), alone.text)
            assertTrue(MoveTracker().update(listOf(move(10_000L, dir = MoveDir.IN, over = over)), 10_200L, true, ::nameOf, texts).dots.isEmpty())
            // Not the "out" of a pair either, and no reason to leave out an earlier dot.
            val back = move(10_100L, dir = MoveDir.IN, over = MoveOver.LAN)
            assertEquals(listOf(back), MoveTracker().update(listOf(back, out), 10_200L, true, ::nameOf, texts).dots)
            val before = move(9_900L, over = MoveOver.LAN)
            assertEquals(listOf(before), MoveTracker().update(listOf(out, before), 10_200L, true, ::nameOf, texts).dots)
        }
    }

    @Test fun singleDotAndContactPairingRules() {
        val out1 = move(10_000L, dir = MoveDir.OUT, over = MoveOver.LAN)
        val out2 = move(10_100L, dir = MoveDir.OUT, over = MoveOver.INTERNET)
        val in1 = move(10_050L, dir = MoveDir.IN, over = MoveOver.BLUETOOTH)
        val in2 = move(10_150L, dir = MoveDir.IN, over = MoveOver.INTERNET)

        assertEquals(listOf(out2), MoveTracker().update(listOf(out2, out1), 10_200L, true, ::nameOf, texts).dots)
        assertEquals(listOf(out2), MoveTracker().update(listOf(out2, in1), 10_200L, true, ::nameOf, texts).dots)
        assertEquals(listOf(in2), MoveTracker().update(listOf(in2, in1), 10_200L, true, ::nameOf, texts).dots)

        val outMira = move(10_000L, contact = "c1", dir = MoveDir.OUT, over = MoveOver.LAN)
        val outDev = move(10_050L, contact = "c2", dir = MoveDir.OUT, over = MoveOver.BLUETOOTH)
        val inMira = move(10_100L, contact = "c1", dir = MoveDir.IN, over = MoveOver.LAN)

        assertEquals(
            listOf(outMira, inMira),
            MoveTracker().update(listOf(inMira, outDev, outMira), 10_200L, true, ::nameOf, texts).dots,
        )
        assertEquals(
            listOf(outDev, inMira),
            MoveTracker().update(listOf(inMira, outDev), 10_200L, true, ::nameOf, texts).dots,
        )
    }

    @Test fun wordsMatchDesignCopyAndFallbackToShortId() {
        assertEquals("Message to Mira left, by internet", NetworkMoves.describe(move(1L, over = MoveOver.INTERNET), ::nameOf, texts))
        assertEquals("Mira’s phone confirmed a message", NetworkMoves.describe(move(1L, dir = MoveDir.IN, over = MoveOver.INTERNET), ::nameOf, texts))
        assertEquals("Test message to Mira left, by Bluetooth", NetworkMoves.describe(move(1L, over = MoveOver.BLUETOOTH, test = true), ::nameOf, texts))
        assertEquals("Message to Mira left", NetworkMoves.describe(move(1L, over = null), ::nameOf, texts))
        assertEquals("Test message to Mira left", NetworkMoves.describe(move(1L, over = null, test = true), ::nameOf, texts))
        assertEquals("Mira’s phone confirmed a test message", NetworkMoves.describe(move(1L, dir = MoveDir.IN, over = null, test = true), ::nameOf, texts))

        val expectedWays = listOf(
            MoveOver.BLUETOOTH to "Bluetooth",
            MoveOver.LAN to "the same Wi-Fi",
            MoveOver.DIRECT_WIFI to "Wi-Fi without a router",
            MoveOver.INTERNET to "internet",
            MoveOver.OTHER to "another way",
            MoveOver.FIXED to "a fixed route",
            MoveOver.MAILBOX to "a mailbox",
        )
        for ((over, phrase) in expectedWays) {
            assertEquals(phrase, NetworkMoves.overText(over, texts))
            assertEquals(
                "Message to Mira left, by $phrase",
                NetworkMoves.describe(move(1L, over = over, test = false), ::nameOf, texts),
            )
            assertEquals(
                "Test message to Mira left, by $phrase",
                NetworkMoves.describe(move(1L, over = over, test = true), ::nameOf, texts),
            )
        }

        val longId = "0123456789abcdef0123"
        assertEquals(
            "Message to ${SavedMessages.shortId(longId)} left, by a mailbox",
            NetworkMoves.describe(move(1L, contact = longId, over = MoveOver.MAILBOX), ::nameOf, texts),
        )
    }

    @Test fun everyStringHasItsEntryInTheResources() {
        assertEquals(MoveMsg.values().toSet(), MOVE_STRINGS.keys)
        val values = R.string::class.java.fields.associate { it.getInt(null) to it.name }
        for ((id, resource) in MOVE_STRINGS) assertEquals("network_moves_" + id.name.lowercase(), values[resource])
        assertEquals(strings.keys, MOVE_STRINGS.values.map { values[it] }.toSet())
    }
}
