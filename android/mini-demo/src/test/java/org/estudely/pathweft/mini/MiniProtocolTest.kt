package org.estudely.pathweft.mini

import org.json.JSONObject
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.util.Random

class MiniProtocolTest {
    private val page: ByteArray = run {
        val rnd = Random(42)
        val alphabet = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789"
        val body = buildString {
            repeat(6000) { append(alphabet[rnd.nextInt(alphabet.length)]) }
        }
        """<!doctype html><html><head><title>Test</title></head><body><h1>Hello</h1><p>$body</p></body></html>""".toByteArray()
    }

    private fun prepared(html: ByteArray = page): MiniProtocol.OutgoingPage =
        (MiniProtocol.preparePage("test-page", "Test page", "#1f5f4a", html) as MiniProtocol.PrepareResult.Ok).page

    private fun partOf(msg: String): MiniProtocol.Wire.Part = MiniProtocol.parse(msg) as MiniProtocol.Wire.Part

    @Test
    fun splitAndJoinInOrder() {
        val out = prepared()
        assertTrue(out.count > 1)
        for (m in out.messages) assertTrue(MiniProtocol.utf8Length(m) <= MiniProtocol.MAX_MESSAGE_BYTES)
        val joiner = MiniProtocol.PartJoiner()
        for (m in out.messages) assertEquals(MiniProtocol.PartJoiner.Add.ADDED, joiner.add(partOf(m)))
        assertTrue(joiner.isComplete())
        assertArrayEquals(page, joiner.assembleHtml())
    }

    @Test
    fun joinInReverseOrderAndWithDoubles() {
        val out = prepared()
        val joiner = MiniProtocol.PartJoiner()
        for (m in out.messages.reversed()) assertEquals(MiniProtocol.PartJoiner.Add.ADDED, joiner.add(partOf(m)))
        // Every part again, twice.
        for (m in out.messages) assertEquals(MiniProtocol.PartJoiner.Add.DUPLICATE, joiner.add(partOf(m)))
        assertTrue(joiner.isComplete())
        assertArrayEquals(page, joiner.assembleHtml())
    }

    @Test
    fun shuffledPartsWithoutPartZeroFirstStillJoin() {
        val out = prepared()
        val shuffled = out.messages.drop(1) + out.messages.take(1)
        val joiner = MiniProtocol.PartJoiner()
        for (m in shuffled) joiner.add(partOf(m))
        assertTrue(joiner.isComplete())
        assertArrayEquals(page, joiner.assembleHtml())
    }

    @Test
    fun passOnTransferIdKeepsSameBytesHashChunksAndCount() {
        val direct = prepared()
        val gz = MiniProtocol.gzip(page)
        val passGzip = MiniProtocol.preparePageGzip("test-page", "Test page", "#1f5f4a", gz, passedOn = true) as MiniProtocol.PrepareResult.Ok
        val passPage = MiniProtocol.preparePage("test-page", "Test page", "#1f5f4a", page, passedOn = true) as MiniProtocol.PrepareResult.Ok
        assertFalse(MiniProtocol.isPassedOnTransfer(direct.transferId))
        assertTrue(MiniProtocol.isPassedOnTransfer(passPage.page.transferId))
        assertEquals(16, passPage.page.transferId.length)
        assertTrue(MiniProtocol.isValidTransferId(passPage.page.transferId))
        assertEquals(direct.hash, passPage.page.hash)
        assertEquals(direct.hash, passGzip.page.hash)
        assertEquals(direct.payloadB64, passPage.page.payloadB64)
        assertEquals(direct.payloadB64, passGzip.page.payloadB64)
        assertEquals(direct.count, passPage.page.count)
        assertEquals(direct.count, passGzip.page.count)
        assertEquals(direct.chunkSize, passPage.page.chunkSize)
        assertEquals(direct.messages.size, passPage.page.messages.size)
        // Every chunk is identical (only the transfer id and its p prefix differ).
        for (i in direct.messages.indices) {
            val a = JSONObject(direct.messages[i])
            val b = JSONObject(passPage.page.messages[i])
            assertEquals(a.getString("d"), b.getString("d"))
            assertEquals(a.getInt("n"), b.getInt("n"))
            assertEquals(a.getString("p"), b.getString("p"))
            assertEquals(a.getString("ti"), b.getString("ti"))
            assertEquals(a.getString("c"), b.getString("c"))
            assertTrue(b.getString("t").startsWith("p"))
            assertEquals(16, b.getString("t").length)
        }
        val joiner = MiniProtocol.PartJoiner()
        for (m in passPage.page.messages) {
            val part = partOf(m)
            assertTrue(MiniProtocol.isPassedOnTransfer(part.tid))
            assertEquals(MiniProtocol.PartJoiner.Add.ADDED, joiner.add(part))
        }
        assertTrue(joiner.isComplete())
        assertArrayEquals(page, joiner.assembleHtml())
        // An explicit hex transfer id cannot claim passed-on; explicit p id works for resends.
        assertTrue(MiniProtocol.preparePage("test-page", "Test page", "#1f5f4a", page, "abcd1234", passedOn = true) is MiniProtocol.PrepareResult.Err)
        val resent = MiniProtocol.partMessageFor(
            passPage.page.transferId, passPage.page.pageId, passPage.page.title, passPage.page.color,
            passPage.page.hash, passPage.page.count, passPage.page.chunkSize, passPage.page.payloadB64, 0,
        )
        assertEquals(passPage.page.messages[0], resent)
        assertTrue(MiniProtocol.isValidTransferId("p" + "a".repeat(15)))
        assertFalse(MiniProtocol.isValidTransferId("p" + "a".repeat(14)))
    }

    @Test
    fun fortyTwoPartPageSplitsJoinsAndPassesOnWithSameHash() {
        val alphabet = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789"
        var html: ByteArray? = null
        for (n in 8_000..24_000 step 10) {
            val rnd = Random(4242)
            val body = buildString(n) { repeat(n) { append(alphabet[rnd.nextInt(alphabet.length)]) } }
            val cand = "<!doctype html><html><head><title>Big page</title></head><body><p>$body</p></body></html>".toByteArray()
            val p = MiniProtocol.preparePage("big42", "Big page", "#1f5f4a", cand)
            if (p is MiniProtocol.PrepareResult.Ok && p.page.count == 42) { html = cand; break }
        }
        assertNotNull(html)
        val direct = MiniProtocol.preparePage("big42", "Big page", "#1f5f4a", html!!) as MiniProtocol.PrepareResult.Ok
        assertEquals(42, direct.page.count)
        assertEquals(42, direct.page.messages.size)
        for (m in direct.page.messages) assertTrue(MiniProtocol.utf8Length(m) <= MiniProtocol.MAX_MESSAGE_BYTES)
        val gz = MiniProtocol.gzip(html)
        val pass = MiniProtocol.preparePageGzip("big42", "Big page", "#1f5f4a", gz, passedOn = true) as MiniProtocol.PrepareResult.Ok
        assertEquals(42, pass.page.count)
        assertEquals(direct.page.hash, pass.page.hash)
        assertEquals(direct.page.payloadB64, pass.page.payloadB64)
        assertEquals(direct.page.chunkSize, pass.page.chunkSize)
        val joiner = MiniProtocol.PartJoiner()
        for (m in pass.page.messages.reversed()) {
            val part = partOf(m)
            assertTrue(MiniProtocol.isPassedOnTransfer(part.tid))
            joiner.add(part)
        }
        assertTrue(joiner.isComplete())
        assertArrayEquals(html, joiner.assembleHtml())
    }

    @Test
    fun lossIsIncompleteAndAckReportsMissingParts() {
        val out = prepared()
        val joiner = MiniProtocol.PartJoiner()
        for (m in out.messages.drop(1)) joiner.add(partOf(m))
        assertFalse(joiner.isComplete())
        assertEquals(out.count - 1, joiner.receivedCount())
        assertEquals(1, joiner.received().first())
        val missing = (0 until out.count).toSet() - joiner.received()
        assertEquals(setOf(0), missing)
        try {
            joiner.assembleGzip()
            throw AssertionError("assembled with missing part")
        } catch (_: IllegalStateException) {
        }
        // The ack ranges travel as text and come back whole.
        val ackText = MiniProtocol.encodeRanges(joiner.received())
        assertEquals(joiner.received(), MiniProtocol.parseRanges(ackText, out.count))
        val msg = MiniProtocol.encodeAck(out.transferId, out.count, joiner.received(), false)!!
        val parsed = MiniProtocol.parse(msg) as MiniProtocol.Wire.Ack
        assertEquals(joiner.received(), parsed.ranges)
        assertFalse(parsed.done)
    }

    @Test
    fun resumeFromPersistedChunksCompletes() {
        val out = prepared()
        val joiner = MiniProtocol.PartJoiner()
        val half = out.count / 2
        for (i in 0 until half) joiner.add(partOf(out.messages[i]))
        // Save the state as the engine does, then restore into a fresh joiner.
        val chunks = joiner.chunks()
        val resumed = MiniProtocol.PartJoiner()
        resumed.restore(joiner.count, joiner.hash, joiner.pageId, joiner.title, joiner.color, chunks)
        assertEquals(half, resumed.receivedCount())
        for (i in half until out.count) resumed.add(partOf(out.messages[i]))
        assertTrue(resumed.isComplete())
        assertArrayEquals(page, resumed.assembleHtml())
    }

    @Test
    fun wrongHashIsRejected() {
        val out = prepared()
        val first = JSONObject(out.messages[0])
        val originalHash = first.getString("h")
        val otherHash = "0".repeat(64).takeIf { it != originalHash } ?: "1".repeat(64)
        first.put("h", otherHash)
        val joiner = MiniProtocol.PartJoiner()
        for (i in 1 until out.count) joiner.add(partOf(out.messages[i]))
        joiner.add(partOf(first.toString()))
        assertTrue(joiner.isComplete())
        try {
            joiner.assembleGzip()
            throw AssertionError("wrong hash accepted")
        } catch (e: IllegalArgumentException) {
            assertTrue(e.message!!.contains("hash"))
        }
    }

    @Test
    fun conflictingPartZeroHashAndCountAreBad() {
        val out = prepared()
        val joiner = MiniProtocol.PartJoiner()
        joiner.add(partOf(out.messages[0]))
        val otherHash = JSONObject(out.messages[0]).put("h", "f".repeat(64)).toString()
        assertEquals(MiniProtocol.PartJoiner.Add.BAD, joiner.add(partOf(otherHash)))
        val wrongCount = JSONObject(out.messages[1]).put("n", out.count + 1).toString()
        assertEquals(MiniProtocol.PartJoiner.Add.BAD, joiner.add(partOf(wrongCount)))
        val wrongPage = JSONObject(out.messages[1]).put("p", "other").toString()
        assertEquals(MiniProtocol.PartJoiner.Add.BAD, joiner.add(partOf(wrongPage)))
        val firstChunk = JSONObject(out.messages[0]).getString("d")
        val otherChunk = (if (firstChunk.first() == 'A') "B" else "A") + firstChunk.drop(1)
        val changedChunk = JSONObject(out.messages[0]).put("d", otherChunk).toString()
        assertEquals(MiniProtocol.PartJoiner.Add.BAD, joiner.add(partOf(changedChunk)))
    }

    @Test
    fun wrongChunkBytesFailHash() {
        val out = prepared()
        val joiner = MiniProtocol.PartJoiner()
        for (m in out.messages) joiner.add(partOf(m))
        // Replace the last chunk with different valid base64, keeping the original hash.
        val last = JSONObject(out.messages.last())
        val d = last.getString("d")
        last.put("d", (if (d.first() == 'A') "B" else "A") + d.drop(1))
        val tampered = MiniProtocol.PartJoiner()
        for (i in 0 until out.count - 1) tampered.add(partOf(out.messages[i]))
        tampered.add(partOf(last.toString()))
        try {
            tampered.assembleGzip()
            throw AssertionError("tampered chunk accepted")
        } catch (_: IllegalArgumentException) {
        }
    }

    @Test
    fun tooLargeGzippedPageIsRejectedWithClearReason() {
        val rnd = Random(7)
        val noise = ByteArray(30 * 1024).also { rnd.nextBytes(it) }
        val r = MiniProtocol.preparePage("big", "Big", "#1f5f4a", noise)
        assertTrue(r is MiniProtocol.PrepareResult.Err)
        assertTrue((r as MiniProtocol.PrepareResult.Err).reason.startsWith("too large"))
        assertTrue(r.reason.contains("24 KB"))
        val ok = ByteArray(20 * 1024).also { rnd.nextBytes(it) }
        assertTrue(MiniProtocol.preparePage("ok", "OK", "#1f5f4a", ok) is MiniProtocol.PrepareResult.Ok)
    }

    @Test
    fun hugeUncompressedPageRollsOutAsTooLargeAfterUnzip() {
        val zeros = ByteArray(300 * 1024)
        val out = prepared(zeros)
        val joiner = MiniProtocol.PartJoiner()
        for (m in out.messages) joiner.add(partOf(m))
        try {
            joiner.assembleHtml()
            throw AssertionError("uncompressed limit not enforced")
        } catch (e: IllegalArgumentException) {
            assertTrue(e.message!!.contains("too large"))
        }
    }

    @Test
    fun postLimitIs380BytesCompactAndFitsEntryMessage() {
        val base = JSONObject().put("t", "m").put("pad", "")
        val overhead = MiniProtocol.utf8Length(base.toString())
        val filler = "x".repeat(MiniProtocol.MAX_POST_BYTES - overhead)
        val exact = JSONObject().put("t", "m").put("pad", filler)
        assertEquals(MiniProtocol.MAX_POST_BYTES, MiniProtocol.utf8Length(exact.toString()))
        assertEquals(exact.toString(), MiniProtocol.validatePostJson("  " + exact.toString() + "\n"))
        val over = JSONObject().put("t", "m").put("pad", filler + "x")
        assertNull(MiniProtocol.validatePostJson(over.toString()))
        assertNull(MiniProtocol.validatePostJson("[1,2]"))
        assertNull(MiniProtocol.validatePostJson("not json"))
        val longPageId = "a".repeat(32)
        val entryId = "0123456789abcdef"
        val msg = MiniProtocol.encodeEntry(longPageId, "s", 999_999, 1_999_999_999_999L, exact.toString(), entryId)
        assertNotNull(msg)
        assertTrue(MiniProtocol.utf8Length(msg!!) <= MiniProtocol.MAX_MESSAGE_BYTES)
        val parsed = MiniProtocol.parse(msg) as MiniProtocol.Wire.Entry
        assertEquals(longPageId, parsed.pageId)
        assertEquals(entryId, parsed.entryId)
        assertEquals(exact.toString(), parsed.dataJson)
    }

    @Test
    fun entryAndEntryAckRoundTripAndRejectBadInput() {
        val data = JSONObject().put("t", "m").put("n", 1).put("m", "e2e4").put("c", "abc").toString()
        val id = "0123456789abcdef"
        val msg = MiniProtocol.encodeEntry("chess", "s", 1, 123456L, data, id)!!
        val e = MiniProtocol.parse(msg) as MiniProtocol.Wire.Entry
        assertEquals("chess", e.pageId)
        assertEquals("s", e.role)
        assertEquals(1, e.seq)
        assertEquals(123456L, e.at)
        assertEquals(id, e.entryId)
        assertNull(MiniProtocol.encodeEntry("chess", "x", 1, 1L, data, id))
        assertNull(MiniProtocol.encodeEntry("chess", "s", 0, 1L, data, id))
        assertNull(MiniProtocol.encodeEntry("chess", "s", 1, 1L, data, "bad id!"))
        val ack = MiniProtocol.encodeEntryAck("chess", "s", 1)!!
        val pa = MiniProtocol.parse(ack) as MiniProtocol.Wire.EntryAck
        assertEquals("chess", pa.pageId)
        assertEquals("s", pa.role)
        assertEquals(1, pa.seq)
        assertNull(MiniProtocol.parse("{" + " ".repeat(600) + "}"))
        assertNull(MiniProtocol.parse("{\"k\":\"zzz\"}"))
    }

    @Test
    fun ackRangesEncodeParseAndSplit() {
        assertEquals("0-3,5,7-8", MiniProtocol.encodeRanges(setOf(0, 1, 2, 3, 5, 7, 8)))
        assertEquals(setOf(0, 1, 2, 3, 5, 7, 8), MiniProtocol.parseRanges("0-3,5,7-8", 9))
        assertTrue(MiniProtocol.parseRanges("", 9).isEmpty())
        try {
            MiniProtocol.parseRanges("0-9", 9)
            throw AssertionError("out of bounds accepted")
        } catch (_: IllegalArgumentException) {
        }
        try {
            MiniProtocol.parseRanges("1,1", 9)
            throw AssertionError("duplicate accepted")
        } catch (_: IllegalArgumentException) {
        }
        val sparse = (0 until 256 step 2).toSet()
        val split = MiniProtocol.encodeAcks("abcdef01", 256, sparse, false)
        assertTrue(split.isNotEmpty())
        val merged = HashSet<Int>()
        for (m in split) {
            assertTrue(MiniProtocol.utf8Length(m) <= MiniProtocol.MAX_MESSAGE_BYTES)
            merged.addAll((MiniProtocol.parse(m) as MiniProtocol.Wire.Ack).ranges)
        }
        assertEquals(sparse, merged)
        val done = MiniProtocol.encodeAck("abcdef01", 3, setOf(0, 1, 2), true)!!
        assertTrue((MiniProtocol.parse(done) as MiniProtocol.Wire.Ack).done)
    }

    @Test
    fun parseRejectsMalformedParts() {
        val out = prepared()
        val first = JSONObject(out.messages[0])
        assertNull(MiniProtocol.parse(JSONObject(first.toString()).put("d", "!!cam!!").toString()))
        assertNull(MiniProtocol.parse(JSONObject(first.toString()).put("p", "bad page").toString()))
        assertNull(MiniProtocol.parse(JSONObject(first.toString()).put("c", "red").toString()))
        assertNull(MiniProtocol.parse(JSONObject(first.toString()).put("n", 0).toString()))
        assertNull(MiniProtocol.parse(JSONObject(first.toString()).put("i", out.count).toString()))
        // Part 0 without a hash is not a part.
        assertNull(MiniProtocol.parse(JSONObject(first.toString()).remove("h").toString()))
    }
}
