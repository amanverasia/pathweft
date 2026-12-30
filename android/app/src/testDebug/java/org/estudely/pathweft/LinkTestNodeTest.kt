package org.estudely.pathweft

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.DataInputStream
import java.util.concurrent.ConcurrentLinkedQueue
import kotlin.concurrent.thread

class LinkTestNodeTest {
    private var now = 0L

    /** One phone: its test node, and its end of each link's pipe, as the bridge sees it. */
    private inner class Phone(val run: Int) {
        val node = LinkTestNode(run) { now }
        val closed = ConcurrentLinkedQueue<String>()
        val pipes = HashMap<String, RawPipeStream>()

        fun open(slot: String): RawPipeStream = node.connect().also {
            pipes[slot] = it
            it.outputStream.write(BleRawPipeBridge.encodeAttachHeader("responder", slot))
        }

        fun alsoOn(slot: String): String? {
            val pipe = node.connect()
            pipe.outputStream.write(BleRawPipeBridge.encodeEnded(slot))
            val input = DataInputStream(pipe.inputStream)
            val answer = JSONObject(String(ByteArray(input.readInt()).also(input::readFully)))
            return if (answer.isNull("also_on")) null else answer.getString("also_on")
        }
    }

    /** A radio link that can stop carrying one direction while staying open, as seen on virtual phones. */
    private class Air {
        @Volatile var deadFrom: Phone? = null
    }

    private fun run(seconds: Int, vararg phones: Phone) = repeat(seconds) {
        now += 1_000
        phones.forEach { it.node.tick() }
        Thread.sleep(15)
    }

    /** The radio: what one end's node says reaches the other end's node, in small pieces. */
    private fun link(a: Phone, slotA: String, b: Phone, slotB: String, air: Air = Air()) {
        val one = a.open(slotA)
        val two = b.open(slotB)
        for ((from, to, name) in listOf(Triple(one, two, a to slotA), Triple(two, one, b to slotB))) {
            thread(isDaemon = true) {
                val bytes = ByteArray(700)
                while (true) {
                    val n = from.inputStream.read(bytes)
                    if (n <= 0) break
                    if (air.deadFrom !== name.first) to.outputStream.write(bytes, 0, n)
                }
                from.close()
                to.close()
                name.first.closed.add(name.second) // only now does its node know
            }
        }
    }

    private fun await(what: String, condition: () -> Boolean) {
        val end = System.currentTimeMillis() + 5_000
        while (!condition()) {
            assertTrue(what, System.currentTimeMillis() < end)
            Thread.sleep(5)
        }
    }

    @Test fun twoPhonesHearOfEachOtherAndPingDirectlyAndThroughAThird() {
        val a = Phone(10); val b = Phone(20); val c = Phone(30)
        link(a, "a1", b, "b1")
        link(b, "b2", c, "c1")
        await("run numbers") { a.node.neighbours() == listOf(20) && b.node.neighbours().toSet() == setOf(10, 30) }
        var ticks = 0
        await("round trips and a burst") {
            now += 1_000
            a.node.tick()
            ticks++
            Thread.sleep(20)
            a.node.delays().let { it.first.isNotEmpty() && it.second.isNotEmpty() } &&
                synchronized(a.node) { a.node.speeds.isNotEmpty() }
        }
        assertEquals(0, a.node.lost)
    }

    @Test fun theSmallerNumberClosesTheSecondLinkAndTheOtherEndHearsOfTheFirst() {
        val a = Phone(10); val b = Phone(20)
        link(a, "a1", b, "b1")
        await("first") { a.node.neighbours() == listOf(20) && b.node.neighbours() == listOf(10) }
        link(a, "a2", b, "b2")
        await("second closed") { "a2" in a.closed && "b2" in b.closed }
        assertFalse("a1" in a.closed)
        assertEquals(1, a.node.secondLinksClosed)
        assertEquals(0, b.node.secondLinksClosed)
        assertEquals("b1", b.alsoOn("b2"))
        assertEquals("a spare link that ends loses nobody", 0, a.node.phonesLost + b.node.phonesLost)
        a.pipes.getValue("a1").close()
        await("gone") { a.node.neighbours().isEmpty() }
        assertNull(a.alsoOn("a1"))
        await("lost on both ends") { b.node.neighbours().isEmpty() }
        assertEquals(1, a.node.phonesLost)
        assertEquals(1, b.node.phonesLost)
    }

    /** E-100 review F2: a link that carries one direction only is not a linked phone, on either end. */
    @Test fun aLinkDeadInOneDirectionIsSilentNotLinkedAndStaysOpen() {
        val a = Phone(10); val b = Phone(20); val air = Air()
        link(a, "a1", b, "b1", air)
        run(40, a, b)
        for (phone in listOf(a, b)) {
            assertEquals(1, phone.node.neighbours().size)
            assertEquals(0, phone.node.silentLinks())
        }
        air.deadFrom = a
        run(60, a, b)
        for (phone in listOf(a, b)) {
            assertEquals(emptyList<Int>(), phone.node.neighbours())
            assertEquals(1, phone.node.silentLinks())
            assertEquals(1, phone.node.silentLinksSeen())
            assertEquals(1, phone.node.phonesLost)
            assertTrue("never closed by the test", phone.closed.isEmpty())
            val record = phone.node.linkRecords(0).getJSONObject(0)
            assertTrue(record.getBoolean("open") && record.getBoolean("silent"))
            assertTrue(record.getLong("since_answer_s") >= 45)
            assertTrue(record.getLong("bytes_in") > 0 && record.getLong("bytes_out") > 0)
        }
        // b still hears a's side of nothing; a still hears b.
        assertTrue(a.node.linkRecords(0).getJSONObject(0).getLong("since_byte_s") < 15)
        assertTrue(b.node.linkRecords(0).getJSONObject(0).getLong("since_byte_s") >= 45)
        assertTrue(a.node.burstsStarted > a.node.burstsFinished)
    }

    @Test fun aSpareIsNotClosedWhenTheOlderLinkHasGoneQuiet() {
        val a = Phone(10); val b = Phone(20); val air = Air()
        link(a, "a1", b, "b1", air)
        run(20, a, b)
        air.deadFrom = b
        run(30, a, b)
        assertEquals(1, a.node.silentLinks())
        link(a, "a2", b, "b2")
        run(10, a, b)
        assertEquals(0, a.node.secondLinksClosed)
        assertFalse("a2" in a.closed)
        assertEquals(listOf(20), a.node.neighbours())
        assertEquals(listOf(10), b.node.neighbours())
    }

    @Test fun bothEndsOfAClosedSpareSayThatAnotherLinkRemained() {
        val a = Phone(10); val b = Phone(20)
        link(a, "a1", b, "b1")
        await("first") { a.node.neighbours() == listOf(20) && b.node.neighbours() == listOf(10) }
        link(a, "a2", b, "b2")
        await("second closed") { "a2" in a.closed && "b2" in b.closed }
        Thread.sleep(50)
        for (phone in listOf(a, b)) {
            val ended = phone.node.linkRecords(0).getJSONObject(0)
            assertFalse(ended.getBoolean("open"))
            assertTrue(ended.getBoolean("other_link_remained"))
        }
    }

    /** Hand one frame over, as the radio does. */
    private fun frame(from: RawPipeStream, to: RawPipeStream) {
        val bytes = ByteArray(8_192)
        val n = from.inputStream.read(bytes)
        assertTrue("a frame to hand over", n > 0)
        to.outputStream.write(bytes, 0, n)
    }

    /** The other end's hello reaches the closer before its own has left: it must still go out. */
    @Test fun closingASpareStillSendsWhatWasQueued() {
        val a = Phone(10); val b = Phone(20)
        val a1 = a.open("a1"); val b1 = b.open("b1")
        frame(a1, b1); frame(b1, a1)
        val a2 = a.open("a2"); val b2 = b.open("b2")
        frame(b2, a2) // a closes a2 now, with its own hello still waiting to be sent
        val bytes = ByteArray(8_192)
        while (true) {
            val n = a2.inputStream.read(bytes)
            if (n <= 0) break
            b2.outputStream.write(bytes, 0, n)
        }
        a2.close(); b2.close()
        for (phone in listOf(a, b)) {
            val ended = phone.node.linkRecords(0).getJSONObject(0)
            assertFalse(ended.getBoolean("open"))
            assertTrue("phone ${phone.run}", ended.getBoolean("other_link_remained"))
        }
    }

    /** Nothing takes what is queued for the spare: it ends all the same. */
    @Test fun aSpareOnAStuckLinkEndsWithinAFixedTime() {
        val a = Phone(10); val b = Phone(20)
        val a1 = a.open("a1"); val b1 = b.open("b1")
        frame(a1, b1); frame(b1, a1)
        a.open("a2"); val b2 = b.open("b2")
        frame(b2, a.pipes.getValue("a2"))
        now += 3_000
        a.node.tick()
        val ended = a.node.linkRecords(0).getJSONObject(0)
        assertFalse(ended.getBoolean("open"))
        assertTrue(ended.getBoolean("other_link_remained"))
    }

    @Test fun aBurstIsCountedAsWhatItSends() {
        assertEquals(32_000, LinkTestNode.BURST_BYTES)
    }

    @Test fun theScreenSaysWhatOthersLearn() {
        assertTrue(LinkTestActivity.RECORDS.contains("random numbers of the phones linked to yours"))
        assertTrue(LinkTestActivity.RECORDS.contains("go to the other phones by Bluetooth"))
    }

    /** E-100 review F4. */
    @Test fun aRunEndsAfterTenMinutesOrWhenTheScreenStaysAway() {
        val end = LinkTestEnd(1_000)
        assertNull(end.due(600_999))
        assertEquals(LinkTestEnd.TIME, end.due(601_000))
        end.left(5_000)
        assertNull(end.returned(34_999))
        assertNull("back in time, so it goes on", end.due(100_000))
        end.left(100_000)
        end.left(120_000) // the first leaving counts
        assertNull(end.due(129_999))
        assertEquals(LinkTestEnd.LEFT, end.due(130_000))
        assertEquals(LinkTestEnd.LEFT, end.returned(200_000))
    }

    @Test fun theLinkTestRecordsTheStackGuessButDoesNotObeyIt() {
        assertFalse(LinkTestRun.limitsFor(8).appliesStackCeiling)
        assertTrue(BleLinkLimits.SHIPPED.appliesStackCeiling)
    }

    @Test fun theSharedFileHoldsOnlyWhatIsListed() {
        val node = LinkTestNode(5) { now }
        val trace = BleTrace({ now })
        val record = LinkTestRecord(5, "Model", "14", LinkTestRun.limitsFor(8), 0, 80)
        record.sample(0, 2, 1, listOf(7), 1)
        record.left(1_000)
        record.returned(2_000)
        now = 3_000
        trace.add("closed") {
            put("reason", "read failed for AA:BB:CC:DD:EE:FF").put("address", "AA:BB:CC:DD:EE:FF").put("age_ms", 9)
                .put("second_link", false)
        }
        val file = record.json(now, 79, node, trace.json(), LinkTestEnd.TIME).toString()
        assertFalse("only the dialling end knows it, so it is left out", file.contains("\"second_link\""))
        assertEquals("time", JSONObject(file).getString("ended"))
        assertEquals("[[1,2]]", JSONObject(file).getJSONArray("away_s").toString())
        assertFalse(file, file.contains("AA:BB") || file.contains("address\""))
        val json = JSONObject(file)
        assertEquals(setOf("test", "run", "model", "android", "total", "kept_accepted", "kept_dialled", "seconds",
            "battery_start", "battery_end", "samples", "counts", "events", "round_trip_ms", "burst_bytes_per_s",
            "second_links_closed", "phones_lost", "links", "silent_links", "bursts_started", "bursts_unfinished",
            "stack_ceiling_applied", "ended", "away_s"), json.keys().asSequence().toSet())
        assertEquals("read failed for [address]", json.getJSONArray("events").getJSONObject(0).getString("reason"))
        assertEquals(5, json.getInt("kept_accepted"))
    }
}
