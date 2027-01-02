package org.estudely.pathweft.mini

import org.estudely.pathweft.client.PathweftClient
import org.estudely.pathweft.client.PathweftProviderVerifier
import org.estudely.pathweft.client.PathweftResult
import org.estudely.pathweft.client.PathweftTransport
import org.estudely.pathweft.client.ProviderCheck
import org.json.JSONArray
import org.json.JSONObject
import org.junit.After
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import java.io.File
import java.nio.file.Files
import java.util.Random

/**
 * Pass-on and page-library behaviour through the real [MiniEngine] and [MiniProtocol] on the JVM,
 * with a fake Pathweft transport and a fake clock (no Android, no sockets, no phones).
 */
class MiniEnginePassOnTest {
    private lateinit var root: File

    private val idA = "a".repeat(64)
    private val idB = "b".repeat(64)
    private val idC = "c".repeat(64)

    @Before
    fun setUp() {
        root = Files.createTempDirectory("mini-passon").toFile()
    }

    @After
    fun tearDown() {
        root.deleteRecursively()
    }

    private class Message(val messageId: String, val source: String, val text: String, val at: Long)
    private class OutboxRecord(val messageId: String, val recipient: String)

    private inner class FakeNet {
        var now: Long = 1_000_000L
        private var counter = 0
        val nodes = LinkedHashMap<String, FakeNode>()

        inner class FakeNode(val id: String, val contacts: List<String>) {
            var online = true
            val inbox = ArrayList<Message>()
            val outbox = LinkedHashMap<String, OutboxRecord>()
        }

        fun add(id: String, contacts: List<String>) {
            nodes[id] = FakeNode(id, contacts)
        }

        fun node(id: String): FakeNode = nodes.getValue(id)

        private fun uuid(): String {
            counter += 1
            val n = counter.toLong()
            return String.format("%08x-0000-4000-8000-%012x", n and 0xffffffffL, n)
        }

        private fun ok(result: JSONObject): String = JSONObject().put("ok", true).put("result", result).toString()
        private fun err(message: String): String = JSONObject().put("ok", false).put("error", message).toString()

        private fun outboxJson(id: String, recipient: String, state: String): JSONObject = JSONObject()
            .put("message_id", id)
            .put("recipient", recipient)
            .put("state", state)
            .put("created_at_ms", now)
            .put("expires_at_ms", now + 60_000L)
            .put("hops", 8)
            .put("attempts", 1)

        private fun inboxCommon(m: Message): JSONObject = JSONObject()
            .put("message_id", m.messageId)
            .put("source", m.source)
            .put("received_at_ms", m.at)
            .put("channel", "org.estudely.pathweft.mini")
            .put("plain_after_secure", false)

        fun transport(node: FakeNode): PathweftTransport = PathweftTransport { method, fields ->
            when (method) {
                "access_status" -> ok(
                    JSONObject()
                        .put("status", "approved")
                        .put("protocol_version", 1)
                        .put("protocol_status", "preview")
                        .put(
                            "features",
                            JSONArray(listOf("send", "queue", "outbox_cancel", "outbox_forget", "inbox", "groups", "contacts")),
                        ),
                )
                "contacts" -> ok(JSONObject().put("contacts", JSONArray(node.contacts)))
                "queue" -> {
                    val to = fields["to"] as String
                    val text = fields["message"] as String
                    val messageId = uuid()
                    val recipient = nodes[to]
                    if (recipient != null && recipient.online) {
                        recipient.inbox.add(Message(messageId, node.id, text, now))
                    }
                    node.outbox[messageId] = OutboxRecord(messageId, to)
                    ok(outboxJson(messageId, to, "queued"))
                }
                "outbox" -> {
                    val arr = JSONArray()
                    for (r in node.outbox.values) arr.put(outboxJson(r.messageId, r.recipient, "delivered"))
                    ok(JSONObject().put("entries", arr))
                }
                "outbox_forget" -> {
                    val id = fields["message_id"] as String
                    node.outbox.remove(id)
                    ok(JSONObject().put("forgotten", id))
                }
                "inbox" -> {
                    val arr = JSONArray()
                    for (m in node.inbox) arr.put(inboxCommon(m))
                    ok(JSONObject().put("entries", arr).put("expired", 0))
                }
                "inbox_read" -> {
                    val id = fields["message_id"] as String
                    val source = fields["source"] as String?
                    val m = node.inbox.firstOrNull { it.messageId == id && (source == null || it.source == source) }
                    if (m == null) err("unknown retained message") else ok(inboxCommon(m).put("text", m.text))
                }
                "inbox_forget" -> {
                    val id = fields["message_id"] as String
                    node.inbox.removeAll { it.messageId == id }
                    ok(JSONObject().put("forgotten", id))
                }
                else -> err("unexpected $method")
            }
        }
    }

    private fun textProvider(): (Int, Array<out Any?>) -> String = { id, args ->
        when (id) {
            R.string.mini_you -> "You"
            R.string.mini_contact_id_hint -> "Contact ${args[0]}"
            R.string.mini_whos_page_mine -> "${args[0]} — your page, with ${args[1]}"
            R.string.mini_whos_page_from -> "${args[0]} — from ${args[1]}"
            R.string.mini_whos_page_passed -> "${args[0]} — passed on by ${args[1]}"
            R.string.mini_whos_page_with -> "${args[0]} — with ${args[1]}"
            R.string.mini_page_missing -> "This page is missing."
            R.string.mini_not_approved_send -> "Approve Pathweft access and a contact first."
            R.string.mini_page_empty -> "The page is empty."
            R.string.mini_page_raw_too_big -> "Page is too large: over 256 KB when opened (at most 24 KB)."
            R.string.mini_page_too_big -> "Page is too large: ${args[0]} KB of at most 24 KB."
            R.string.mini_colour_bad -> "Choose a colour."
            R.string.mini_pathweft_off -> "Pathweft is not answering right now."
            R.string.mini_access_lost -> "Pathweft access was removed."
            R.string.mini_not_installed -> "Pathweft is not installed on this phone."
            R.string.mini_transfer_failed_page -> "The page did not verify (wrong hash or size)."
            else -> "text:$id"
        }
    }

    private fun trustedVerifier(): PathweftProviderVerifier = PathweftProviderVerifier {
        ProviderCheck.Trusted("com.pathweft.app", "com.pathweft.app.apps", setOf("test"))
    }

    private fun engine(id: String, net: FakeNet): MiniEngine {
        val node = net.node(id)
        val client = PathweftClient(net.transport(node), trustedVerifier(), { false })
        val builtins = mapOf(
            "chess" to "<!doctype html><html><head><title>Chess</title></head><body></body></html>".toByteArray(),
        )
        return MiniEngine(
            store = MemoryStore(),
            pagesDir = File(root, id.take(4)),
            client = client,
            text = textProvider(),
            builtinPages = builtins,
            clock = { net.now },
        )
    }

    private fun driveUntil(
        net: FakeNet,
        engines: List<MiniEngine>,
        rounds: Int = 400,
        cond: () -> Boolean,
    ): Boolean {
        repeat(rounds) {
            if (cond()) return true
            net.now += 500L
            for (e in engines) e.tick()
        }
        return cond()
    }

    private fun createPage(engine: MiniEngine, title: String, html: ByteArray): String {
        val saved = engine.savePage(null, title, "", "#1f5f4a", html)
        assertNull(saved.error)
        return saved.pageId!!
    }

    private fun fingerprint(list: JSONArray): String {
        val parts = ArrayList<String>()
        for (i in 0 until list.length()) {
            val o = list.getJSONObject(i)
            parts.add("${o.optInt("seq")}|${o.optString("id")}|${o.optBoolean("mine")}|${o.optJSONObject("data")}")
        }
        return parts.joinToString(";")
    }

    @Test
    fun passOnKeepsBytesAndHashAndOriginalSenderCanComeBack() {
        val net = FakeNet()
        net.add(idA, listOf(idB, idC))
        net.add(idB, listOf(idA, idC))
        net.add(idC, listOf(idA, idB))
        val a = engine(idA, net)
        val b = engine(idB, net)
        val c = engine(idC, net)
        assertTrue(driveUntil(net, listOf(a, b, c), 5) { a.approvedContacts().size == 2 })

        val html = ("<!doctype html><html><head><title>Trail map</title></head><body>" +
            "<h1>Trail map</h1><p>" + "x".repeat(500) + "</p></body></html>").toByteArray()
        val pageId = createPage(a, "Trail map", html)
        a.setAlias(idB, "Ben")
        b.setAlias(idA, "Asha")
        b.setAlias(idC, "Chitra")
        c.setAlias(idB, "Ben")
        assertNull(a.sendPage(idB, pageId))
        assertTrue(
            driveUntil(net, listOf(a, b)) {
                b.pageRecord(pageId)?.source == "received" && b.pageRecord(pageId)?.passedOn == false &&
                    a.transfersList().any { it.direction == "out" && it.contact == idB && it.status == "complete" }
            },
        )
        val recordB = b.pageRecord(pageId)!!
        assertEquals("received", recordB.source)
        assertEquals(idA, recordB.receivedFrom)
        assertFalse(recordB.passedOn)
        assertTrue(recordB.gzipPayload.isNotEmpty())
        assertArrayEquals(html, b.pageHtml(pageId))
        assertEquals("Trail map — from Asha", b.hostFor(pageId, idA, false)!!.title())
        val fromA = a.transfersList().first { it.direction == "out" && it.contact == idB && it.pageId == pageId }
        assertEquals("complete", fromA.status)
        assertFalse(MiniProtocol.isPassedOnTransfer(fromA.id))
        assertEquals(fromA.hash, MiniProtocol.sha256Hex(MiniProtocol.b64UrlDecode(recordB.gzipPayload)))

        // B's entry log with A gets an entry before A goes away.
        assertTrue(b.hostFor(pageId, idA, false)!!.post(JSONObject().put("t", "note").put("n", 1)))
        assertTrue(
            driveUntil(net, listOf(a, b)) {
                a.hostFor(pageId, idB, true)!!.list().length() == 1
            },
        )
        val logBefore = fingerprint(b.hostFor(pageId, idA, false)!!.list())

        // First sender A goes off (Pathweft/Bluetooth off): B still passes the page on to C.
        net.node(idA).online = false
        assertNull(b.sendPage(idC, pageId))
        val fromB = b.transfersList().first { it.direction == "out" && it.contact == idC && it.pageId == pageId }
        assertTrue("pass-on transfer id has the p prefix", MiniProtocol.isPassedOnTransfer(fromB.id))
        assertEquals(fromA.hash, fromB.hash)
        assertEquals(recordB.gzipPayload, fromB.payloadB64)
        assertEquals(fromA.count, fromB.count)
        assertTrue(
            driveUntil(net, listOf(b, c)) {
                c.pageRecord(pageId)?.source == "received" &&
                    b.transfersList().any { it.id == fromB.id && it.status == "complete" } &&
                    c.transfersList().any { it.direction == "in" && it.contact == idB && it.status == "complete" }
            },
        )
        val recordC = c.pageRecord(pageId)!!
        assertEquals("received", recordC.source)
        assertEquals(idB, recordC.receivedFrom)
        assertTrue(recordC.passedOn)
        assertEquals(fromA.hash, fromB.hash)
        assertEquals(recordB.gzipPayload, recordC.gzipPayload)
        assertArrayEquals(html, c.pageHtml(pageId))
        val titleC = c.hostFor(pageId, idB, false)!!.title()
        assertEquals("Trail map — passed on by Ben", titleC)
        assertFalse("must not claim the original sender as author", titleC.contains("Asha"))
        assertEquals(1, c.sharesFor(pageId).size)
        assertEquals(idB, c.sharesFor(pageId)[0].contact)
        assertFalse(c.sharesFor(pageId)[0].localStarter)

        // B's log with C is separate from its log with A.
        assertTrue(b.hostFor(pageId, idC, false)!!.post(JSONObject().put("t", "note").put("n", 2)))
        assertTrue(
            driveUntil(net, listOf(b, c)) {
                c.hostFor(pageId, idB, true)!!.list().length() == 1
            },
        )
        assertEquals(logBefore, fingerprint(b.hostFor(pageId, idA, false)!!.list()))
        assertEquals(1, b.hostFor(pageId, idC, false)!!.list().length())

        // A comes back: B's first log still works both ways, and A re-sending the page does not break it.
        net.node(idA).online = true
        assertTrue(b.hostFor(pageId, idA, false)!!.post(JSONObject().put("t", "note").put("n", 3)))
        assertTrue(
            driveUntil(net, listOf(a, b)) {
                a.hostFor(pageId, idB, true)!!.list().length() == 2
            },
        )
        assertTrue(a.hostFor(pageId, idB, true)!!.post(JSONObject().put("t", "note").put("n", 4)))
        assertTrue(
            driveUntil(net, listOf(a, b)) {
                b.hostFor(pageId, idA, false)!!.list().length() == 3
            },
        )
        val logWithA = fingerprint(b.hostFor(pageId, idA, false)!!.list())
        assertEquals(logWithA, fingerprint(b.hostFor(pageId, idA, false)!!.list()))
        assertFalse(logWithA.contains("\"n\":2"))
        assertTrue(logWithA.contains("\"n\":4"))
        // B's page record still says from A (not turned into a pass-on by C), and A keeps its own page.
        assertEquals(idA, b.pageRecord(pageId)!!.receivedFrom)
        assertFalse(b.pageRecord(pageId)!!.passedOn)
        assertEquals("pasted", a.pageRecord(pageId)!!.source)
        assertArrayEquals(html, a.pageHtml(pageId))
        // A sends the page to B again after returning: duplicate content keeps B's record and log.
        assertNull(a.sendPage(idB, pageId))
        assertTrue(
            driveUntil(net, listOf(a, b)) {
                a.transfersList().count { it.direction == "out" && it.contact == idB && it.status == "complete" } >= 1 &&
                    b.transfersList().none { it.direction == "in" && it.contact == idA && it.status == "active" }
            },
        )
        assertEquals(idA, b.pageRecord(pageId)!!.receivedFrom)
        assertFalse(b.pageRecord(pageId)!!.passedOn)
        assertEquals(logWithA, fingerprint(b.hostFor(pageId, idA, false)!!.list()))
        assertEquals(1, b.hostFor(pageId, idC, false)!!.list().length())
        assertTrue(c.hostFor(pageId, idB, true)!!.list().length() == 1)
    }

    @Test
    fun samePageIdFromTwoPeopleKeepsFirstEntryLog() {
        val net = FakeNet()
        net.add(idA, listOf(idB, idC))
        net.add(idB, listOf(idA, idC))
        net.add(idC, listOf(idA, idB))
        val a = engine(idA, net)
        val b = engine(idB, net)
        val c = engine(idC, net)
        assertTrue(driveUntil(net, listOf(a, b, c), 5) { a.approvedContacts().size == 2 })

        val html = "<!doctype html><html><head><title>Shared</title></head><body><p>same page</p></body></html>".toByteArray()
        val pageId = createPage(a, "Shared", html)
        b.setAlias(idA, "Asha")
        b.setAlias(idC, "Chitra")
        a.setAlias(idB, "Ben")
        c.setAlias(idB, "Ben")
        c.setAlias(idA, "Asha")
        assertNull(a.sendPage(idB, pageId))
        assertNull(a.sendPage(idC, pageId))
        assertTrue(
            driveUntil(net, listOf(a, b, c)) {
                b.pageRecord(pageId)?.source == "received" && c.pageRecord(pageId)?.source == "received"
            },
        )
        assertFalse(b.pageRecord(pageId)!!.passedOn)
        assertFalse(c.pageRecord(pageId)!!.passedOn)
        assertEquals(idA, b.pageRecord(pageId)!!.receivedFrom)

        // B gets an entry log with A before C passes the same page id to B.
        assertTrue(b.hostFor(pageId, idA, false)!!.post(JSONObject().put("t", "first").put("n", 1)))
        assertTrue(driveUntil(net, listOf(a, b)) { a.hostFor(pageId, idB, true)!!.list().length() == 1 })
        val firstLog = fingerprint(b.hostFor(pageId, idA, false)!!.list())

        // C passes the same page id to B; it arrives from a different person.
        assertNull(c.sendPage(idB, pageId))
        val passTransfer = c.transfersList().first { it.direction == "out" && it.contact == idB && it.pageId == pageId }
        assertTrue(MiniProtocol.isPassedOnTransfer(passTransfer.id))
        assertTrue(
            driveUntil(net, listOf(c, b)) {
                b.sharesFor(pageId).any { it.contact == idC } &&
                    c.transfersList().any { it.id == passTransfer.id && it.status == "complete" }
            },
        )
        assertEquals(2, b.sharesFor(pageId).size)
        val shareA = b.shareFor(pageId, idA)!!
        val shareC = b.shareFor(pageId, idC)!!
        assertFalse(shareA.localStarter)
        assertFalse(shareC.localStarter)
        // The first entry log is intact, and the page record from A is kept.
        assertEquals(firstLog, fingerprint(b.hostFor(pageId, idA, false)!!.list()))
        assertEquals(idA, b.pageRecord(pageId)!!.receivedFrom)
        assertFalse(b.pageRecord(pageId)!!.passedOn)
        assertArrayEquals(html, b.pageHtml(pageId))

        // New entries from C stay in the second log and do not leak into the first.
        assertTrue(b.hostFor(pageId, idC, false)!!.post(JSONObject().put("t", "second").put("n", 2)))
        assertTrue(driveUntil(net, listOf(c, b)) { c.hostFor(pageId, idB, true)!!.list().length() == 1 })
        assertEquals(firstLog, fingerprint(b.hostFor(pageId, idA, false)!!.list()))
        assertEquals(1, b.hostFor(pageId, idC, false)!!.list().length())
        assertTrue(a.hostFor(pageId, idB, true)!!.list().length() == 1)
        // The first log still works after the second sender arrived.
        assertTrue(b.hostFor(pageId, idA, false)!!.post(JSONObject().put("t", "first").put("n", 3)))
        assertTrue(driveUntil(net, listOf(a, b)) { a.hostFor(pageId, idB, true)!!.list().length() == 2 })
        assertEquals(2, b.hostFor(pageId, idA, false)!!.list().length())
        assertEquals(1, b.hostFor(pageId, idC, false)!!.list().length())
    }

    @Test
    fun fortyTwoPartPagePassesOnWithSameBytesHashAndCount() {
        val html = findFortyTwoPartPage()
        val direct = MiniProtocol.preparePage("big42", "Big page", "#1f5f4a", html) as MiniProtocol.PrepareResult.Ok
        assertEquals(42, direct.page.count)

        val net = FakeNet()
        net.add(idA, listOf(idB, idC))
        net.add(idB, listOf(idA, idC))
        net.add(idC, listOf(idA, idB))
        val a = engine(idA, net)
        val b = engine(idB, net)
        val c = engine(idC, net)
        assertTrue(driveUntil(net, listOf(a, b, c), 5) { a.approvedContacts().size == 2 })

        val pageId = createPage(a, "Big page", html)
        a.setAlias(idB, "Ben")
        b.setAlias(idA, "Asha")
        b.setAlias(idC, "Chitra")
        c.setAlias(idB, "Ben")
        assertNull(a.sendPage(idB, pageId))
        assertTrue(
            driveUntil(net, listOf(a, b), 600) {
                b.pageRecord(pageId)?.source == "received" &&
                    b.transfersList().any { it.direction == "in" && it.contact == idA && it.status == "complete" } &&
                    a.transfersList().any { it.direction == "out" && it.contact == idB && it.status == "complete" }
            },
        )
        val outA = a.transfersList().first { it.direction == "out" && it.contact == idB && it.pageId == pageId }
        val inB = b.transfersList().first { it.direction == "in" && it.contact == idA && it.pageId == pageId }
        assertEquals(42, outA.count)
        assertEquals(42, inB.count)
        val recordB = b.pageRecord(pageId)!!
        assertEquals(outA.hash, MiniProtocol.sha256Hex(MiniProtocol.b64UrlDecode(recordB.gzipPayload)))
        assertArrayEquals(html, b.pageHtml(pageId))

        // A goes away; B passes the 42-part page on to C.
        net.node(idA).online = false
        assertNull(b.sendPage(idC, pageId))
        val outB = b.transfersList().first { it.direction == "out" && it.contact == idC && it.pageId == pageId }
        assertTrue(MiniProtocol.isPassedOnTransfer(outB.id))
        assertEquals(42, outB.count)
        assertEquals(outA.hash, outB.hash)
        assertEquals(recordB.gzipPayload, outB.payloadB64)
        assertTrue(
            driveUntil(net, listOf(b, c), 600) {
                c.pageRecord(pageId)?.source == "received" &&
                    c.transfersList().any { it.direction == "in" && it.contact == idB && it.status == "complete" } &&
                    b.transfersList().any { it.id == outB.id && it.status == "complete" }
            },
        )
        val recordC = c.pageRecord(pageId)!!
        assertTrue(recordC.passedOn)
        assertEquals(idB, recordC.receivedFrom)
        assertEquals(outA.hash, outB.hash)
        assertEquals(recordB.gzipPayload, recordC.gzipPayload)
        assertArrayEquals(html, c.pageHtml(pageId))
        assertEquals(42, c.transfersList().first { it.direction == "in" && it.contact == idB && it.pageId == pageId }.count)
        assertEquals("Big page — passed on by Ben", c.hostFor(pageId, idB, false)!!.title())
    }

    private fun findFortyTwoPartPage(): ByteArray {
        val alphabet = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789"
        for (n in 8_000..24_000 step 10) {
            val rnd = Random(4242)
            val body = buildString(n) { repeat(n) { append(alphabet[rnd.nextInt(alphabet.length)]) } }
            val html = "<!doctype html><html><head><title>Big page</title></head><body><p>$body</p></body></html>".toByteArray()
            val p = MiniProtocol.preparePage("big42", "Big page", "#1f5f4a", html)
            if (p is MiniProtocol.PrepareResult.Ok && p.page.count == 42) return html
        }
        throw AssertionError("could not build a 42-part page")
    }
}
