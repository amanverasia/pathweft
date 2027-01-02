package org.estudely.pathweft.mini

import org.estudely.pathweft.client.PathweftClient
import org.estudely.pathweft.client.PathweftProviderVerifier
import org.estudely.pathweft.client.PathweftResult
import org.estudely.pathweft.client.PathweftTransport
import org.estudely.pathweft.client.ProviderCheck
import org.json.JSONArray
import org.json.JSONObject
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import java.io.File
import java.nio.file.Files

/**
 * Find people nearby, received contact names, default phone name and list ordering through the
 * real MiniEngine and MiniProtocol on the JVM with a fake Pathweft transport and fake clock.
 */
class MiniNamesTest {
    private lateinit var root: File

    private val idA = "a".repeat(64)
    private val idB = "b".repeat(64)
    private val idC = "c".repeat(64)
    private val idD = "d".repeat(64)

    @Before
    fun setUp() {
        root = Files.createTempDirectory("mini-names").toFile()
    }

    @After
    fun tearDown() {
        root.deleteRecursively()
    }

    private class Message(val messageId: String, val source: String, val text: String, val at: Long)
    private class OutboxRecord(val messageId: String, val recipient: String)
    private class Sent(val to: String, val text: String, val at: Long)

    private inner class FakeNet {
        var now: Long = 1_000_000L
        private var counter = 0
        val nodes = LinkedHashMap<String, FakeNode>()

        inner class FakeNode(val id: String, val contacts: List<String>) {
            var online = true
            val inbox = ArrayList<Message>()
            val outbox = LinkedHashMap<String, OutboxRecord>()
            val sent = ArrayList<Sent>()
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

        fun inject(fromId: String, toId: String, text: String, at: Long = now) {
            nodes[toId]?.inbox?.add(Message(uuid(), fromId, text, at))
        }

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
                    node.sent.add(Sent(to, text, now))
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
            R.string.mini_pathweft_off -> "Pathweft is not answering right now."
            R.string.mini_access_lost -> "Pathweft access was removed."
            R.string.mini_not_installed -> "Pathweft is not installed on this phone."
            else -> "text:$id"
        }
    }

    private fun trustedVerifier(): PathweftProviderVerifier = PathweftProviderVerifier {
        ProviderCheck.Trusted("com.pathweft.app", "com.pathweft.app.apps", setOf("test"))
    }

    private fun engine(id: String, net: FakeNet, model: String = "Pixel 9a"): MiniEngine {
        val node = net.node(id)
        val client = PathweftClient(net.transport(node), trustedVerifier(), { false })
        return MiniEngine(
            store = MemoryStore(),
            pagesDir = File(root, id.take(4)),
            client = client,
            text = textProvider(),
            builtinPages = emptyMap(),
            clock = { net.now },
            defaultMyName = { model },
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

    private fun nameAsks(net: FakeNet, id: String): List<MiniProtocol.Wire.NameAsk> =
        net.node(id).sent.mapNotNull { MiniProtocol.parse(it.text) }.filterIsInstance<MiniProtocol.Wire.NameAsk>()

    private fun nameAnswers(net: FakeNet, id: String): List<MiniProtocol.Wire.NameAnswer> =
        net.node(id).sent.mapNotNull { MiniProtocol.parse(it.text) }.filterIsInstance<MiniProtocol.Wire.NameAnswer>()

    @Test
    fun nameMessagesEncodeDecodeAndRejectBadInput() {
        val ask = MiniProtocol.encodeNameAsk("Sam")!!
        assertTrue(MiniProtocol.utf8Length(ask) <= MiniProtocol.MAX_MESSAGE_BYTES)
        assertEquals(MiniProtocol.Wire.NameAsk("Sam"), MiniProtocol.parse(ask))
        val answer = MiniProtocol.encodeNameAnswer("Pixel 9a")!!
        assertTrue(MiniProtocol.utf8Length(answer) <= MiniProtocol.MAX_MESSAGE_BYTES)
        assertEquals(MiniProtocol.Wire.NameAnswer("Pixel 9a"), MiniProtocol.parse(answer))
        val messy = MiniProtocol.encodeNameAsk("  Sa\u0007m\n ")!!
        assertEquals(MiniProtocol.Wire.NameAsk("Sa m"), MiniProtocol.parse(messy))
        val long = "A".repeat(200)
        val longMsg = MiniProtocol.encodeNameAsk(long)!!
        assertTrue(MiniProtocol.utf8Length(longMsg) <= MiniProtocol.MAX_MESSAGE_BYTES)
        val parsedLong = MiniProtocol.parse(longMsg) as MiniProtocol.Wire.NameAsk
        assertEquals("A".repeat(MiniProtocol.MAX_NAME_BYTES), parsedLong.name)
        val emoji = MiniProtocol.encodeNameAnswer("\uD83D\uDE00".repeat(40))!!
        assertTrue(MiniProtocol.utf8Length(emoji) <= MiniProtocol.MAX_MESSAGE_BYTES)
        val parsedEmoji = MiniProtocol.parse(emoji) as MiniProtocol.Wire.NameAnswer
        assertTrue(MiniProtocol.utf8Length(parsedEmoji.name) <= MiniProtocol.MAX_NAME_BYTES)
        assertFalse(parsedEmoji.name.any { it == '\uFFFD' })
        assertNull(MiniProtocol.encodeNameAsk("   "))
        assertNull(MiniProtocol.encodeNameAnswer("\u0001\u0002"))
        assertNull(MiniProtocol.parse("""{"k":"n","q":1,"a":1,"n":"Sam"}"""))
        assertNull(MiniProtocol.parse("""{"k":"n","q":2,"n":"Sam"}"""))
        assertNull(MiniProtocol.parse("""{"k":"n","a":2,"n":"Sam"}"""))
        assertNull(MiniProtocol.parse("""{"k":"n","q":1}"""))
        assertNull(MiniProtocol.parse("""{"k":"n","q":1,"n":"   "}"""))
        assertNull(MiniProtocol.parse("""{"k":"n","q":1,"n":["x"]}"""))
        assertNull(MiniProtocol.parse("not json"))
        assertNull(MiniProtocol.parse(ask + " " + " ".repeat(600)))
        assertNull(MiniProtocol.parse("""{"k":"unknown"}"""))
    }

    @Test
    fun tapSendsQuestionAndQuestionGetsExactlyOneAnswerNoLoop() {
        val net = FakeNet()
        net.add(idA, listOf(idB))
        net.add(idB, listOf(idA))
        val a = engine(idA, net, "Pixel 9a")
        val b = engine(idB, net, "Pixel 8")
        assertTrue(driveUntil(net, listOf(a, b)) {
            a.approvedContacts().toSet() == setOf(idB) && b.approvedContacts().toSet() == setOf(idA)
        })
        repeat(10) {
            net.now += 1000L
            a.tick()
            b.tick()
        }
        assertTrue(net.node(idA).sent.isEmpty())
        assertTrue(net.node(idB).sent.isEmpty())
        a.findPeopleNearby()
        assertTrue(a.findingNames())
        assertTrue(driveUntil(net, listOf(a, b)) {
            a.receivedName(idB) == "Pixel 8" && b.receivedName(idA) == "Pixel 9a" && !a.findingNames()
        })
        assertEquals(1, nameAsks(net, idA).size)
        assertEquals(0, nameAnswers(net, idA).size)
        assertEquals(0, nameAsks(net, idB).size)
        assertEquals(1, nameAnswers(net, idB).size)
        repeat(20) {
            net.now += 1000L
            a.tick()
            b.tick()
        }
        assertEquals(1, net.node(idA).sent.size)
        assertEquals(1, net.node(idB).sent.size)
    }

    @Test
    fun answersAtMostOncePerContactPerFiveSeconds() {
        val net = FakeNet()
        net.add(idA, listOf(idB))
        net.add(idB, listOf(idA))
        val b = engine(idB, net, "Pixel 8")
        assertTrue(driveUntil(net, listOf(b)) { b.approvedContacts().toSet() == setOf(idA) })
        val ask = MiniProtocol.encodeNameAsk("Sam")!!
        val t0 = net.now
        net.inject(idA, idB, ask, t0)
        b.tick()
        assertEquals(1, nameAnswers(net, idB).size)
        net.now = t0 + 4999L
        net.inject(idA, idB, ask, net.now)
        b.tick()
        assertEquals(1, nameAnswers(net, idB).size)
        net.now = t0 + 5000L
        net.inject(idA, idB, ask, net.now)
        b.tick()
        assertEquals(2, nameAnswers(net, idB).size)
        assertEquals("Sam", b.receivedName(idA))
    }

    @Test
    fun retriesStopAfterTwoRepeatsWithoutAnswer() {
        val net = FakeNet()
        net.add(idA, listOf(idB))
        net.add(idB, listOf(idA))
        val a = engine(idA, net)
        assertTrue(driveUntil(net, listOf(a)) { a.approvedContacts().toSet() == setOf(idB) })
        net.node(idB).online = false
        a.findPeopleNearby()
        driveUntil(net, listOf(a), 160) { false }
        val asks = nameAsks(net, idA)
        assertEquals(3, asks.size)
        assertFalse(a.findingNames())
        val times = net.node(idA).sent.filter { MiniProtocol.parse(it.text) is MiniProtocol.Wire.NameAsk }.map { it.at }
        assertEquals(3, times.size)
        assertTrue(times[1] - times[0] >= MiniEngine.NAME_ASK_RETRY_MS)
        assertTrue(times[2] - times[1] >= MiniEngine.NAME_ASK_RETRY_MS)
        val sentAfter = net.node(idA).sent.size
        repeat(60) {
            net.now += 1000L
            a.tick()
        }
        assertEquals(sentAfter, net.node(idA).sent.size)
        assertEquals(3, nameAsks(net, idA).size)
    }

    @Test
    fun handTypedNameWinsOverReceivedName() {
        val net = FakeNet()
        net.add(idA, listOf(idB))
        net.add(idB, listOf(idA))
        val a = engine(idA, net)
        val b = engine(idB, net, "Pixel 8")
        assertTrue(driveUntil(net, listOf(a, b)) {
            a.approvedContacts().toSet() == setOf(idB) && b.approvedContacts().toSet() == setOf(idA)
        })
        a.setAlias(idB, "Ravi")
        a.findPeopleNearby()
        assertTrue(driveUntil(net, listOf(a, b)) {
            a.receivedName(idB) == "Pixel 8" && !a.findingNames()
        })
        assertEquals("Ravi", a.contactName(idB))
        assertEquals("Ravi", a.displayName(idB))
        a.setAlias(idB, "Ben")
        assertEquals("Ben", a.displayName(idB))
        a.deleteAlias(idB)
        assertEquals("Pixel 8", a.displayName(idB))
    }

    @Test
    fun duplicateNamesShowNumber() {
        val net = FakeNet()
        net.add(idA, listOf(idB, idC))
        net.add(idB, listOf(idA))
        net.add(idC, listOf(idA))
        val a = engine(idA, net)
        val b = engine(idB, net, "Sam")
        val c = engine(idC, net, "Sam")
        assertTrue(driveUntil(net, listOf(a, b, c)) {
            a.approvedContacts().toSet() == setOf(idB, idC) &&
                b.approvedContacts().isNotEmpty() && c.approvedContacts().isNotEmpty()
        })
        a.findPeopleNearby()
        assertTrue(driveUntil(net, listOf(a, b, c)) {
            a.receivedName(idB) == "Sam" && a.receivedName(idC) == "Sam"
        })
        assertEquals("Sam", a.displayName(idB))
        assertEquals("Sam 2", a.displayName(idC))
        val named = a.namedContacts()
        assertEquals(listOf("Sam", "Sam 2"), named.map { it.label })
        assertEquals(listOf(idB, idC), named.map { it.contact })
    }

    @Test
    fun defaultOwnNameIsPhoneModelAndLaterTypedNameIsUsedFromThenOn() {
        val net = FakeNet()
        net.add(idA, listOf(idB))
        net.add(idB, listOf(idA))
        val a = engine(idA, net, "Pixel 9a")
        assertTrue(driveUntil(net, listOf(a)) { a.approvedContacts().toSet() == setOf(idB) })
        assertEquals("Pixel 9a", a.myAlias())
        a.findPeopleNearby()
        assertTrue(driveUntil(net, listOf(a), 20) { nameAsks(net, idA).size == 1 })
        assertEquals("Pixel 9a", nameAsks(net, idA)[0].name)
        a.setMyAlias("Asha")
        assertEquals("Asha", a.myAlias())
        assertTrue(driveUntil(net, listOf(a), 60) { nameAsks(net, idA).size >= 2 })
        assertEquals("Asha", nameAsks(net, idA)[1].name)
        a.setMyAlias("")
        assertEquals("Pixel 9a", a.myAlias())
    }

    @Test
    fun nothingSentWithoutTap() {
        val net = FakeNet()
        net.add(idA, listOf(idB))
        net.add(idB, listOf(idA))
        val a = engine(idA, net)
        assertTrue(driveUntil(net, listOf(a)) { a.approvedContacts().toSet() == setOf(idB) })
        repeat(30) {
            net.now += 1000L
            a.tick()
        }
        assertTrue(net.node(idA).sent.isEmpty())
        assertFalse(a.findingNames())
        a.findPeopleNearby()
        assertTrue(driveUntil(net, listOf(a), 20) { net.node(idA).sent.isNotEmpty() })
        assertEquals(1, nameAsks(net, idA).size)
    }

    @Test
    fun namedContactsComeFirstAndUnnamedStayOrdered() {
        val net = FakeNet()
        net.add(idA, listOf(idB, idC, idD))
        net.add(idB, listOf(idA))
        net.add(idC, listOf(idA))
        net.add(idD, listOf(idA))
        val a = engine(idA, net)
        val b = engine(idB, net, "Zara")
        val c = engine(idC, net, "Asha")
        assertTrue(driveUntil(net, listOf(a, b, c)) {
            a.approvedContacts().toSet() == setOf(idB, idC, idD) &&
                b.approvedContacts().isNotEmpty() && c.approvedContacts().isNotEmpty()
        })
        a.findPeopleNearby()
        assertTrue(driveUntil(net, listOf(a, b, c)) {
            a.receivedName(idB) == "Zara" && a.receivedName(idC) == "Asha"
        })
        val named = a.namedContacts()
        assertEquals(listOf("Asha", "Zara"), named.map { it.label })
        assertEquals(listOf(idC, idB), named.map { it.contact })
        assertEquals(listOf(idD), a.unnamedContacts())
        a.setAlias(idD, "Ben")
        assertEquals(listOf("Asha", "Ben", "Zara"), a.namedContacts().map { it.label })
        assertEquals(emptyList<String>(), a.unnamedContacts())
        assertTrue(a.isReady())
        a.deleteAlias(idD)
        assertTrue(a.isReady())
        assertTrue(a.isReady(listOf(idB, idD)))
        assertFalse(a.isReady(listOf(idD)))
        assertFalse(a.isReady(emptyList()))
    }

    /** Found on real phones: an open game kept "waiting" because the page never heard of the delivery. */
    @Test
    fun openPageHearsWhenItsEntryWasDelivered() {
        val net = FakeNet()
        net.add(idA, listOf(idB))
        net.add(idB, listOf(idA))
        val a = engine(idA, net)
        val b = engine(idB, net)
        val both = listOf(a, b)
        assertTrue(driveUntil(net, both) { a.approvedContacts().isNotEmpty() && b.approvedContacts().isNotEmpty() })
        val page = a.savePage(null, "Game", "text", "", null).pageId!!
        assertNull(a.sendPage(idB, page))
        assertTrue(driveUntil(net, both) { b.pageRecord(page) != null })

        val waiting = ArrayList<Int>()
        val host = a.hostFor(page, idB, localStarter = true)!!
        host.setListener(object : PageHostListener {
            override fun onPost() = Unit
            override fun onState(state: JSONObject) { waiting.add(state.getInt("waiting")) }
            override fun onClosed(reason: String) = Unit
        })
        net.node(idB).online = false
        assertTrue(host.post(JSONObject().put("m", "e2e4")))
        repeat(4) { net.now += 500L; both.forEach { it.tick() } }
        assertEquals(1, waiting.last())
        net.node(idB).online = true
        assertTrue(driveUntil(net, both) { waiting.last() == 0 })
        assertEquals(0, host.state().getInt("waiting"))
    }
}
