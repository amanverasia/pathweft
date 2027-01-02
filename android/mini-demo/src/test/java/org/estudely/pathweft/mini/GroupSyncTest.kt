package org.estudely.pathweft.mini

import org.estudely.pathweft.client.GroupDelivery
import org.estudely.pathweft.client.GroupMessageRow
import org.estudely.pathweft.client.GroupMessagesPage
import org.estudely.pathweft.client.GroupOutboxPage
import org.estudely.pathweft.client.GroupOutboxRecord
import org.estudely.pathweft.client.GroupSendResult
import org.estudely.pathweft.client.GroupStatusPage
import org.estudely.pathweft.client.GroupSummary
import org.estudely.pathweft.client.PathweftError
import org.estudely.pathweft.client.PathweftResult
import org.json.JSONObject
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** A tiny fake Pathweft group network for GroupSync; no Android, no sockets. */
class GroupSyncTest {
    private val t = FakeClock(1_000_000L)
    private val builtins = listOf(
        BuiltinPage("counter", "Counter", "#254f43", "<!doctype html><title>Counter</title><p>0</p>".toByteArray()),
        BuiltinPage("draw", "Draw together", "#254f43", "<!doctype html><title>Draw</title><canvas></canvas>".toByteArray()),
    )
    private val net = FakeNet(t)

    private fun phone(name: String, id: String, contacts: List<String>): Phone {
        val store = MemoryStore()
        val node = net.addNode(name, id, contacts)
        return Phone(name, id, store, node)
    }

    private inner class Phone(val name: String, val id: String, val store: MemoryStore, val node: FakeNode) {
        var sync = GroupSync(store, FakeLink(node), builtins, { t.now }, { "n" + (net.nextId++) + "x" })
        fun restart() {
            sync = GroupSync(store, FakeLink(node), builtins, { t.now }, { "r" + (net.nextId++) + "x" })
        }
    }

    private fun drive(rounds: Int = 80, step: Long = 500, each: () -> Unit = {}) {
        repeat(rounds) {
            t.now += step
            net.expire()
            net.flush()
            each()
        }
    }

    private fun tickAll(vararg phones: Phone) { for (p in phones) p.sync.tick() }

    private fun threePhones(): Triple<Phone, Phone, Phone> {
        val a = phone("A", "a".repeat(64), listOf("b".repeat(64), "c".repeat(64)))
        val b = phone("B", "b".repeat(64), listOf("a".repeat(64), "c".repeat(64)))
        val c = phone("C", "c".repeat(64), listOf("a".repeat(64), "b".repeat(64)))
        return Triple(a, b, c)
    }

    private fun startTableOn(a: Phone, name: String, alias: String, vararg invite: String): String {
        val (info, err) = a.sync.startTable(name, alias, invite.toList())
        assertNull(err)
        assertNotNull(info)
        return info!!.group
    }

    @Test
    fun splitAndJoinPageArrivesInAnyOrderWithDoublesAndLoss() {
        val a = phone("A", "a".repeat(64), listOf("b".repeat(64)))
        val b = phone("B", "b".repeat(64), listOf("a".repeat(64)))
        val g = startTableOn(a, "Quiz night", "Asha", b.id)
        assertNull(b.sync.enterTable(g, "Quiz night", "Ravi"))
        net.online(a.node); net.online(b.node)
        tickAll(a, b); drive(8) { tickAll(a, b) }
        assertEquals(setOf("Asha"), b.sync.peers(g).values.toSet())

        // A custom page big enough to split into many parts (not a built-in).
        val rnd = java.util.Random(7)
        val html = ("<!doctype html><title>My page</title><main>" + (0 until 6000).joinToString("") { ('a' + rnd.nextInt(26)).toString() } + "</main>").toByteArray()
        assertNull(a.sync.startPage(g, "mypage", "My page", "#254f43", html))
        // B loses the first part delivery, and every other part is doubled and delivered reversed.
        net.dropParts(b.node, 1)
        net.duplicateAll = true
        net.reverseDeliveries = true
        drive(120) { tickAll(a, b) }
        // B asks for the missing part again and completes the exact page.
        assertArrayEquals(html, b.sync.pageHtml(g, "mypage"))
        val pages = b.sync.pages(g)
        assertEquals(1, pages.count { it.pageId == "mypage" })
        assertTrue(pages.first { it.pageId == "mypage" }.available)
        assertEquals("Asha", pages.first { it.pageId == "mypage" }.starterAlias)
        // A still has its own page and full starter flag after reading its own offer back.
        assertArrayEquals(html, a.sync.pageHtml(g, "mypage"))
        assertTrue(a.sync.contextFor(g, "mypage").getBoolean("starter"))
        assertEquals("Asha", a.sync.pageStarterAlias(g, "mypage"))
    }

    @Test
    fun entriesArriveOutOfOrderAndDuplicatedButAllPhonesListTheSame() {
        val (a, b, c) = threePhones()
        val g = startTableOn(a, "Table", "Asha", b.id, c.id)
        assertNull(b.sync.enterTable(g, "Table", "Ravi"))
        assertNull(c.sync.enterTable(g, "Table", "Chitra"))
        net.online(a.node); net.online(b.node); net.online(c.node)
        drive(12) { tickAll(a, b, c) }
        assertTrue("Asha" in b.sync.peers(g).values)
        assertTrue("Ravi" in c.sync.peers(g).values)
        assertNull(a.sync.startPage(g, "counter", "Counter", "#254f43", builtins[0].html))
        drive(6) { tickAll(a, b, c) }

        val seqs = ArrayList<Int>()
        for (i in 1..6) {
            val seq = if (i % 2 == 0) b.sync.postEntry(g, "counter", JSONObject().put("t", "add").put("n", i))
            else c.sync.postEntry(g, "counter", JSONObject().put("t", "add").put("n", i))
            assertNotNull(seq); seqs.add(seq!!)
        }
        net.duplicateAll = true
        net.reverseDeliveries = true
        drive(60) { tickAll(a, b, c) }
        net.duplicateAll = false; net.reverseDeliveries = false
        val la = a.sync.listEntries(g, "counter")
        val lb = b.sync.listEntries(g, "counter")
        val lc = c.sync.listEntries(g, "counter")
        assertEquals(6, la.length())
        assertEquals(fingerprint(la), fingerprint(lb))
        assertEquals(fingerprint(lb), fingerprint(lc))
        // Every entry is once, not doubled.
        val ids = (0 until la.length()).map { la.getJSONObject(it).getString("id") }.toSet()
        assertEquals(6, ids.size)
        assertEquals(6, b.sync.listEntries(g, "counter").length())
    }

    @Test
    fun latePhoneCatchesUpPagesAndEntriesFromOldPages() {
        val (a, b, c) = threePhones()
        val g = startTableOn(a, "Table", "Asha", b.id, c.id)
        assertNull(b.sync.enterTable(g, "Table", "Ravi"))
        net.online(a.node); net.online(b.node)
        drive(10) { tickAll(a, b) }
        assertNull(a.sync.startPage(g, "draw", "Draw together", "#254f43", builtins[1].html))
        drive(8) { tickAll(a, b) }
        // More than one app-message page (32 rows) plus entries, all while C is away.
        for (i in 0 until 45) {
            val seq = if (i % 2 == 0) a.sync.postEntry(g, "draw", JSONObject().put("t", "p").put("k", i + 1).put("d", org.json.JSONArray().put(org.json.JSONArray().put(i % 256).put(1))))
            else b.sync.postEntry(g, "draw", JSONObject().put("t", "p").put("k", i + 1).put("d", org.json.JSONArray().put(org.json.JSONArray().put((i + 60) % 256).put(2))))
            assertNotNull(seq)
        }
        drive(120) { tickAll(a, b) }
        // C joins after all of it was posted and Pathweft delivers the stored history.
        assertNull(c.sync.enterTable(g, "Table", "Chitra"))
        net.online(c.node)
        net.catchUp(c.node)
        drive(80) { tickAll(a, b, c) }
        val lc = c.sync.listEntries(g, "draw")
        assertEquals(45, lc.length())
        assertEquals(fingerprint(a.sync.listEntries(g, "draw")), fingerprint(lc))
        assertTrue(c.sync.pages(g).any { it.pageId == "draw" && it.available })
        assertArrayEquals(builtins[1].html, c.sync.pageHtml(g, "draw"))
        assertTrue("Asha" in c.sync.peers(g).values && "Ravi" in c.sync.peers(g).values)
    }

    @Test
    fun starterGreetsPeersWhoJoinAfterItsFirstHelloWasSent() {
        val (a, b, c) = threePhones()
        // A starts a table before anyone accepted; its first hello is sent with only A in the group.
        val g = startTableOn(a, "Table", "Asha")
        net.online(a.node)
        drive(4) { tickAll(a) }
        // B and C accept later (Pathweft adds them to the group) and enter the table.
        net.addMember(g, b.node)
        net.addMember(g, c.node)
        assertNull(b.sync.enterTable(g, "Table", "Ravi"))
        assertNull(c.sync.enterTable(g, "Table", "Chitra"))
        net.online(b.node); net.online(c.node)
        drive(20) { tickAll(a, b, c) }
        assertEquals(setOf("Ravi", "Chitra"), a.sync.peers(g).values.toSet())
        assertEquals(setOf("Asha", "Chitra"), b.sync.peers(g).values.toSet())
        assertEquals(setOf("Asha", "Ravi"), c.sync.peers(g).values.toSet())
    }

    @Test
    fun postIsSavedFirstAndSurvivesFullOutboxThenIsSentWhenRoom() {
        val a = phone("A", "a".repeat(64), listOf("b".repeat(64)))
        val b = phone("B", "b".repeat(64), listOf("a".repeat(64)))
        val g = startTableOn(a, "Table", "Asha", b.id)
        assertNull(b.sync.enterTable(g, "Table", "Ravi"))
        net.online(a.node); net.online(b.node)
        drive(10) { tickAll(a, b) }
        assertNull(a.sync.startPage(g, "counter", "Counter", "#254f43", builtins[0].html))
        drive(6) { tickAll(a, b) }
        // Fill A's Pathweft outbox with 16 live records (8 s lifetime not yet passed).
        net.fillOutbox(a.node, 16)
        assertTrue(net.outboxSize(a.node, g) >= 16)
        val seq = a.sync.postEntry(g, "counter", JSONObject().put("t", "add").put("n", 9))
        assertNotNull("post must be accepted into the app log, not refused", seq)
        assertEquals(1, a.sync.listEntries(g, "counter").length())
        // Immediate tick is refused by the full outbox, but the entry stays queued and the local log keeps it.
        a.sync.tick()
        assertEquals(1, a.sync.listEntries(g, "counter").length())
        // Let the lifetime pass; cleanOutbox cancels/forgets old records and the post goes out.
        drive(160) { tickAll(a, b) }
        assertEquals(1, b.sync.listEntries(g, "counter").length())
        assertEquals(fingerprint(a.sync.listEntries(g, "counter")), fingerprint(b.sync.listEntries(g, "counter")))
        // Old records were freed; A's outbox is not stuck at the cap.
        assertTrue(net.outboxSize(a.node, g) < 16)
    }

    @Test
    fun restartInTheMiddleKeepsEntriesPageTransferAndQueue() {
        val a = phone("A", "a".repeat(64), listOf("b".repeat(64)))
        val b = phone("B", "b".repeat(64), listOf("a".repeat(64)))
        val g = startTableOn(a, "Table", "Asha", b.id)
        assertNull(b.sync.enterTable(g, "Table", "Ravi"))
        net.online(a.node); net.online(b.node)
        drive(10) { tickAll(a, b) }
        assertNull(a.sync.startPage(g, "counter", "Counter", "#254f43", builtins[0].html))
        net.reverseDeliveries = true
        drive(4) { tickAll(a, b) }
        // A posts, then the app process restarts before the entry can go out.
        net.holdSends(a.node)
        val seq = a.sync.postEntry(g, "counter", JSONObject().put("t", "add").put("n", 4))
        assertNotNull(seq)
        a.restart()
        assertEquals(1, a.sync.listEntries(g, "counter").length())
        // Still held: the queued entry survives on disk through another failed tick.
        a.sync.tick()
        net.releaseSends(a.node)
        // Custom split page started before restart also finishes after B restarts mid-transfer.
        val html = ("<!doctype html><title>Split</title>" + "z".repeat(4000)).toByteArray()
        assertNull(a.sync.startPage(g, "splitpage", "Split page", "#254f43", html))
        drive(12) { tickAll(a, b) }
        b.restart()
        net.reverseDeliveries = false
        drive(100) { tickAll(a, b) }
        assertArrayEquals(html, b.sync.pageHtml(g, "splitpage"))
        assertEquals(1, b.sync.listEntries(g, "counter").length())
        assertEquals(fingerprint(a.sync.listEntries(g, "counter")), fingerprint(b.sync.listEntries(g, "counter")))
        // The restarted A still sees its own table and page as ready.
        assertTrue(a.sync.tables().any { it.group == g })
        assertArrayEquals(html, a.sync.pageHtml(g, "splitpage"))
    }

    @Test
    fun offlinePeerAndMemberWhoLeavesBeforeReturnStillShare() {
        val (a, b, c) = threePhones()
        val g = startTableOn(a, "Table", "Asha", b.id, c.id)
        assertNull(b.sync.enterTable(g, "Table", "Ravi"))
        assertNull(c.sync.enterTable(g, "Table", "Chitra"))
        net.online(a.node); net.online(b.node); net.online(c.node)
        drive(10) { tickAll(a, b, c) }
        assertNull(a.sync.startPage(g, "counter", "Counter", "#254f43", builtins[0].html))
        drive(6) { tickAll(a, b, c) }
        // C goes away (Pathweft off): its node is offline and its app stops ticking.
        net.offline(c.node)
        // B posts, then B also goes away before C returns. A stays online and holds both.
        val sb = b.sync.postEntry(g, "counter", JSONObject().put("t", "add").put("n", 1))
        assertNotNull(sb)
        drive(20) { tickAll(a, b) }
        net.offline(b.node)
        val sa = a.sync.postEntry(g, "counter", JSONObject().put("t", "add").put("n", 2))
        assertNotNull(sa)
        drive(20) { tickAll(a) }
        // C returns: Pathweft catch-up hands C the stored rows, including B's.
        net.online(c.node)
        net.catchUp(c.node)
        drive(40) { tickAll(a, c) }
        assertEquals(2, c.sync.listEntries(g, "counter").length())
        assertEquals(fingerprint(a.sync.listEntries(g, "counter")), fingerprint(c.sync.listEntries(g, "counter")))
    }

    @Test
    fun sendRefusalKeepsQueuedEntryUntilItCanGo() {
        val a = phone("A", "a".repeat(64), listOf("b".repeat(64)))
        val b = phone("B", "b".repeat(64), listOf("a".repeat(64)))
        val g = startTableOn(a, "Table", "Asha", b.id)
        assertNull(b.sync.enterTable(g, "Table", "Ravi"))
        net.online(a.node); net.online(b.node)
        drive(10) { tickAll(a, b) }
        assertNull(a.sync.startPage(g, "counter", "Counter", "#254f43", builtins[0].html))
        drive(6) { tickAll(a, b) }
        net.failSends(a.node, 3, "the group outbox is full (16 records); remove a finished one with `pathweft group outbox-forget`")
        val seq = a.sync.postEntry(g, "counter", JSONObject().put("t", "add").put("n", 5))
        assertNotNull(seq)
        drive(40) { tickAll(a, b) }
        assertEquals(1, a.sync.listEntries(g, "counter").length())
        assertEquals(1, b.sync.listEntries(g, "counter").length())
        assertTrue(net.failedSends(a.node) == 0)
    }

    @Test
    fun unknownPageEntryCreatesPlaceholderAndOfferFixesIt() {
        val a = phone("A", "a".repeat(64), listOf("b".repeat(64)))
        val b = phone("B", "b".repeat(64), listOf("a".repeat(64)))
        val g = startTableOn(a, "Table", "Asha", b.id)
        assertNull(b.sync.enterTable(g, "Table", "Ravi"))
        net.online(a.node); net.online(b.node)
        drive(10) { tickAll(a, b) }
        // Both host their pages; A never starts counter? Actually B receives entries before offer.
        assertNull(a.sync.startPage(g, "draw", "Draw together", "#254f43", builtins[1].html))
        drive(6) { tickAll(a, b) }
        // C sends a valid entry for a page B does not know yet.
        val c = phone("C", "c".repeat(64), listOf("b".repeat(64)))
        net.addMember(g, c.node)
        assertNull(c.sync.enterTable(g, "Table", "Chitra"))
        net.online(c.node)
        net.deliverLater = true
        assertNotNull(c.sync.postEntry(g, "notyet", JSONObject().put("t", "x")))
        // Posting to a page not in C's table log is allowed by the engine; B keeps it.
        net.deliverLater = false
        drive(10) { tickAll(a, b, c) }
        val l = b.sync.listEntries(g, "notyet")
        assertEquals(1, l.length())
        assertEquals("Chitra", l.getJSONObject(0).getJSONObject("from").getString("alias"))
    }

    @Test
    fun appSyncSharesEntriesWithoutPathweftCatchUpAndWhenAuthorLeft() {
        val (a, b, c) = threePhones()
        val g = startTableOn(a, "Table", "Asha", b.id, c.id)
        assertNull(b.sync.enterTable(g, "Table", "Ravi"))
        assertNull(c.sync.enterTable(g, "Table", "Chitra"))
        net.online(a.node); net.online(b.node); net.online(c.node)
        drive(14) { tickAll(a, b, c) }
        assertNull(a.sync.startPage(g, "draw", "Draw together", "#254f43", builtins[1].html))
        drive(8) { tickAll(a, b, c) }

        // C's Pathweft goes off and its app notices (one failed tick).
        net.offline(c.node)
        c.sync.tick()
        // B posts, A receives; then B goes off too. A posts another.
        assertNotNull(b.sync.postEntry(g, "draw", JSONObject().put("t", "p").put("k", 1).put("d", org.json.JSONArray().put(org.json.JSONArray().put(1).put(1)))))
        drive(24) { tickAll(a, b) }
        assertEquals(1, a.sync.listEntries(g, "draw").length())
        net.offline(b.node)
        b.sync.tick()
        assertNotNull(a.sync.postEntry(g, "draw", JSONObject().put("t", "p").put("k", 2).put("d", org.json.JSONArray().put(org.json.JSONArray().put(2).put(2)))))
        drive(24) { tickAll(a) }
        // B is now stale for more than STALE_PEER_MS when C returns.
        repeat(30) { t.now += 500; net.expire(); net.flush() }
        // C returns; Pathweft catch-up is NOT used. C's own ask makes A resend its own entry and B's.
        net.online(c.node)
        drive(140) { tickAll(a, c) }
        assertEquals(2, c.sync.listEntries(g, "draw").length())
        assertEquals(fingerprint(a.sync.listEntries(g, "draw")), fingerprint(c.sync.listEntries(g, "draw")))
        // B returns later and gets A's second entry too through its own ask.
        net.online(b.node)
        drive(100) { tickAll(a, b, c) }
        assertEquals(2, b.sync.listEntries(g, "draw").length())
        assertEquals(fingerprint(a.sync.listEntries(g, "draw")), fingerprint(b.sync.listEntries(g, "draw")))
    }

    @Test
    fun ownAskIsRepeatedWhenTheFirstAskNeverArrives() {
        val (a, b, c) = threePhones()
        val g = startTableOn(a, "Table", "Asha", b.id, c.id)
        assertNull(b.sync.enterTable(g, "Table", "Ravi"))
        assertNull(c.sync.enterTable(g, "Table", "Chitra"))
        net.online(a.node); net.online(b.node); net.online(c.node)
        drive(14) { tickAll(a, b, c) }
        assertNull(a.sync.startPage(g, "draw", "Draw together", "#254f43", builtins[1].html))
        drive(8) { tickAll(a, b, c) }
        // C goes off and its app notices, then A posts new entries.
        net.offline(c.node)
        c.sync.tick()
        assertNotNull(a.sync.postEntry(g, "draw", JSONObject().put("t", "p").put("k", 1)))
        drive(8) { tickAll(a, b) }
        // C returns, but its first ask is lost on the way to A.
        net.online(c.node)
        net.dropNext(a.node, 1)
        drive(80) { tickAll(a, b, c) }
        assertEquals(1, c.sync.listEntries(g, "draw").length())
        assertEquals(fingerprint(a.sync.listEntries(g, "draw")), fingerprint(c.sync.listEntries(g, "draw")))
    }

    @Test
    fun hostStorageAndContextUseNamesNeverIds() {
        val a = phone("A", "a".repeat(64), listOf("b".repeat(64)))
        val b = phone("B", "b".repeat(64), listOf("a".repeat(64)))
        val g = startTableOn(a, "Table", "Asha", b.id)
        assertNull(b.sync.enterTable(g, "Table", "Ravi"))
        net.online(a.node); net.online(b.node)
        drive(10) { tickAll(a, b) }
        assertNull(a.sync.startPage(g, "counter", "Counter", "#254f43", builtins[0].html))
        drive(6) { tickAll(a, b) }
        val host = b.sync.hostFor(g, "counter")
        assertNotNull(host)
        val ctx = host!!.context()
        assertEquals("Ravi", ctx.getJSONObject("me").getString("alias"))
        assertEquals("Table", ctx.getString("name"))
        // Storage stays local per phone and validates limits.
        assertNull(host.storageSet("k", "value"))
        assertEquals("value", host.storageGet("k"))
        assertTrue(host.post(JSONObject().put("n", 1)))
        assertEquals("Ravi", b.sync.listEntries(g, "counter").getJSONObject(0).getJSONObject("from").getString("alias"))
    }

    private fun sentAsks(p: Phone): Int = p.node.messages.count {
        it.author == p.id && (GroupProtocol.parse(it.text ?: "") is GroupProtocol.Wire.Ask)
    }

    private fun sentBulks(p: Phone): Int = p.node.messages.count {
        it.author == p.id && (GroupProtocol.parse(it.text ?: "") is GroupProtocol.Wire.Bulk)
    }

    @Test
    fun leavingAndReturningWithoutLinkDownCatchesUpBothWays() {
        val (a, b, c) = threePhones()
        val g = startTableOn(a, "Table", "Asha", b.id, c.id)
        assertNull(b.sync.enterTable(g, "Table", "Ravi"))
        assertNull(c.sync.enterTable(g, "Table", "Chitra"))
        net.online(a.node); net.online(b.node); net.online(c.node)
        drive(14) { tickAll(a, b, c) }
        assertNull(a.sync.startPage(g, "counter", "Counter", "#254f43", builtins[0].html))
        drive(10) { tickAll(a, b, c) }
        // Table screens are open on all three. Let the join catch-up window expire first.
        a.sync.setRoomOpen(g); b.sync.setRoomOpen(g); c.sync.setRoomOpen(g)
        drive(60) { tickAll(a, b, c) }
        // C loses its radio but Pathweft and the app keep running (its local calls still succeed).
        net.radioOff(c.node)
        assertNotNull(a.sync.postEntry(g, "counter", JSONObject().put("t", "add").put("n", 1)))
        drive(8) { tickAll(a, b, c) }
        // C makes an entry while away with the same local counter it knows.
        assertNotNull(c.sync.postEntry(g, "counter", JSONObject().put("t", "add").put("n", 2)))
        drive(12) { tickAll(a, b, c) }
        assertNotNull(b.sync.postEntry(g, "counter", JSONObject().put("t", "add").put("n", 3)))
        // Stay away past the old 15 s catch-up window and the entry lifetime.
        drive(120) { tickAll(a, b, c) }
        assertEquals(2, a.sync.listEntries(g, "counter").length())
        net.radioOn(c.node)
        // No Pathweft catch-up: the periodic ask while the table is open brings everything.
        drive(40) { tickAll(a, b, c) }
        assertEquals(3, a.sync.listEntries(g, "counter").length())
        assertEquals(3, b.sync.listEntries(g, "counter").length())
        assertEquals(3, c.sync.listEntries(g, "counter").length())
        assertEquals(fingerprint(a.sync.listEntries(g, "counter")), fingerprint(c.sync.listEntries(g, "counter")))
        assertEquals(fingerprint(b.sync.listEntries(g, "counter")), fingerprint(c.sync.listEntries(g, "counter")))
    }

    @Test
    fun askClosesGapWithLowerCounterThanOneAlreadyHeld() {
        val a = phone("A", "a".repeat(64), listOf("b".repeat(64)))
        val b = phone("B", "b".repeat(64), listOf("a".repeat(64)))
        val g = startTableOn(a, "Table", "Asha", b.id)
        assertNull(b.sync.enterTable(g, "Table", "Ravi"))
        net.online(a.node); net.online(b.node)
        drive(12) { tickAll(a, b) }
        assertNull(a.sync.startPage(g, "draw", "Draw together", "#254f43", builtins[1].html))
        drive(8) { tickAll(a, b) }
        drive(60) { tickAll(a, b) }
        // Drop the first entry delivery to B; B then holds k=2 and k=3 but missed k=1.
        net.dropNext(b.node, 1)
        for (k in 1..3) {
            assertNotNull(a.sync.postEntry(g, "draw", JSONObject().put("t", "p").put("k", k)
                .put("d", org.json.JSONArray().put(org.json.JSONArray().put(k).put(1)))))
        }
        drive(30) { tickAll(a, b) }
        assertEquals(2, b.sync.listEntries(g, "draw").length())
        b.sync.setRoomOpen(g)
        drive(20) { tickAll(a, b) }
        assertEquals(3, b.sync.listEntries(g, "draw").length())
        assertEquals(fingerprint(a.sync.listEntries(g, "draw")), fingerprint(b.sync.listEntries(g, "draw")))
    }

    @Test
    fun largeLogAskStillClosesALowerCounterGapWithin512Bytes() {
        val a = phone("A", "a".repeat(64), listOf("b".repeat(64)))
        val b = phone("B", "b".repeat(64), listOf("a".repeat(64)))
        val g = startTableOn(a, "Table", "Asha", b.id)
        assertNull(b.sync.enterTable(g, "Table", "Ravi"))
        net.online(a.node); net.online(b.node)
        drive(12) { tickAll(a, b) }
        assertNull(a.sync.startPage(g, "draw", "Draw together", "#254f43", builtins[1].html))
        drive(8) { tickAll(a, b) }
        drive(60) { tickAll(a, b) }
        net.dropNext(b.node, 1)
        for (k in 1..30) {
            assertNotNull(a.sync.postEntry(g, "draw", JSONObject().put("t", "p").put("k", k)
                .put("d", org.json.JSONArray().put(org.json.JSONArray().put(k).put(1)))))
        }
        drive(80) { tickAll(a, b) }
        assertEquals(29, b.sync.listEntries(g, "draw").length())
        val asksBefore = sentAsks(b)
        b.sync.setRoomOpen(g)
        drive(24) { tickAll(a, b) }
        val askMsg = b.node.messages.lastOrNull {
            it.author == b.id && (GroupProtocol.parse(it.text ?: "") is GroupProtocol.Wire.Ask)
        }
        val parsed = GroupProtocol.parse(askMsg?.text ?: "") as? GroupProtocol.Wire.Ask
        assertNotNull(parsed)
        assertTrue(parsed!!.bloom != null)
        assertTrue(MiniProtocol.utf8Length(askMsg!!.text ?: "") <= MiniProtocol.MAX_MESSAGE_BYTES)
        assertTrue(sentAsks(b) > asksBefore)
        assertEquals(30, b.sync.listEntries(g, "draw").length())
        assertEquals(fingerprint(a.sync.listEntries(g, "draw")), fingerprint(b.sync.listEntries(g, "draw")))
    }

    @Test
    fun noIdleAsksWhenNoTableScreenIsOpen() {
        val a = phone("A", "a".repeat(64), listOf("b".repeat(64)))
        val b = phone("B", "b".repeat(64), listOf("a".repeat(64)))
        val g = startTableOn(a, "Table", "Asha", b.id)
        assertNull(b.sync.enterTable(g, "Table", "Ravi"))
        net.online(a.node); net.online(b.node)
        assertNull(a.sync.startPage(g, "draw", "Draw together", "#254f43", builtins[1].html))
        drive(80) { tickAll(a, b) }
        val before = sentAsks(a)
        drive(80) { tickAll(a, b) }
        assertEquals(before, sentAsks(a))
        // Opening the room asks at once; closing it stops the periodic asks again.
        a.sync.setRoomOpen(g)
        drive(4) { tickAll(a) }
        assertTrue(sentAsks(a) > before)
        a.sync.setRoomOpen(null)
        drive(40) { tickAll(a, b) }
        val afterClose = sentAsks(a)
        drive(80) { tickAll(a, b) }
        assertEquals(afterClose, sentAsks(a))
    }

    @Test
    fun severalPeersDoNotEndlesslyAnswerAndOneHolderCoversAStaleAuthor() {
        val a = phone("A", "a".repeat(64), listOf("b".repeat(64), "c".repeat(64), "d".repeat(64)))
        val b = phone("B", "b".repeat(64), listOf("a".repeat(64), "c".repeat(64), "d".repeat(64)))
        val c = phone("C", "c".repeat(64), listOf("a".repeat(64), "b".repeat(64), "d".repeat(64)))
        val d = phone("D", "d".repeat(64), listOf("a".repeat(64), "b".repeat(64), "c".repeat(64)))
        val g = startTableOn(a, "Table", "Asha", b.id, c.id, d.id)
        assertNull(b.sync.enterTable(g, "Table", "Ravi"))
        assertNull(c.sync.enterTable(g, "Table", "Chitra"))
        assertNull(d.sync.enterTable(g, "Table", "Dev"))
        net.online(a.node); net.online(b.node); net.online(c.node); net.online(d.node)
        drive(14) { tickAll(a, b, c, d) }
        assertNull(a.sync.startPage(g, "draw", "Draw together", "#254f43", builtins[1].html))
        drive(60) { tickAll(a, b, c, d) }
        for (p in listOf(a, b, c, d)) p.sync.setRoomOpen(g)
        drive(60) { tickAll(a, b, c, d) }
        val bulkBefore = listOf(a, b, c, d).sumOf { sentBulks(it) }
        drive(60) { tickAll(a, b, c, d) }
        assertEquals(bulkBefore, listOf(a, b, c, d).sumOf { sentBulks(it) })

        // B posts while C is away; then B leaves too, so only A and D hold B's entry.
        net.radioOff(c.node)
        assertNotNull(b.sync.postEntry(g, "draw", JSONObject().put("t", "p").put("k", 1)
            .put("d", org.json.JSONArray().put(org.json.JSONArray().put(1).put(1)))))
        drive(20) { tickAll(a, b, c, d) }
        net.radioOff(b.node)
        drive(40) { tickAll(a, c, d) }
        val beforeA = sentBulks(a)
        val beforeD = sentBulks(d)
        net.radioOn(c.node)
        c.sync.setRoomOpen(g)
        drive(24) { tickAll(a, c, d) }
        val replies = (sentBulks(a) - beforeA) + (sentBulks(d) - beforeD)
        assertEquals(1, replies)
        assertEquals(1, c.sync.listEntries(g, "draw").length())
    }

    @Test
    fun pagesAreOrderedNewestFirst() {
        val a = phone("A", "a".repeat(64), listOf("b".repeat(64)))
        val b = phone("B", "b".repeat(64), listOf("a".repeat(64)))
        val g = startTableOn(a, "Table", "Asha", b.id)
        assertNull(b.sync.enterTable(g, "Table", "Ravi"))
        net.online(a.node); net.online(b.node)
        drive(10) { tickAll(a, b) }
        assertNull(a.sync.startPage(g, "counter", "Counter", "#254f43", builtins[0].html))
        drive(6) { tickAll(a, b) }
        t.now += 5_000L
        assertNull(a.sync.startPage(g, "draw", "Draw together", "#254f43", builtins[1].html))
        drive(12) { tickAll(a, b) }
        assertEquals(listOf("draw", "counter"), a.sync.pages(g).map { it.pageId })
        assertEquals(listOf("draw", "counter"), b.sync.pages(g).map { it.pageId })
        assertEquals("Asha", b.sync.pages(g).first().starterAlias)
        assertTrue(b.sync.pages(g).first().startedAt > b.sync.pages(g).last().startedAt)
    }

    private fun fingerprint(arr: org.json.JSONArray): List<String> {
        val out = ArrayList<String>()
        for (i in 0 until arr.length()) {
            val o = arr.getJSONObject(i)
            out.add(o.getString("id") + "|" + o.getJSONObject("from").getString("id") + "|" + o.getJSONObject("data").toString())
        }
        return out.sorted()
    }

    private class FakeClock(var now: Long)

    private class FakeNode(val name: String, val id: String, val contacts: List<String>) {
        val messages = ArrayList<GroupMessageRow>() // oldest first as delivered/stored
        val incoming = ArrayList<GroupMessageRow>()
        val outbox = ArrayList<FakeOutboxRecord>()
        var online = false
        var radioOff = false
        var held = false
        var failCount = 0
        var failMessage = ""
        var dropNextDeliveries = 0
        var dropPartDeliveries = 0
    }

    private class FakeOutboxRecord(
        val group: String,
        val messageId: String,
        val kind: String,
        val seq: Long,
        val createdAtMs: Long,
        val expiresAtMs: Long,
        val fanoutCopies: Int,
        val deliveries: MutableList<FakeDelivery>,
    )

    private class FakeDelivery(var member: String, var state: String)
    private class FakeGroup(val id: String, var name: String, val members: LinkedHashSet<String>, val seq: LongArray = longArrayOf(0))

    private inner class FakeNet(val clock: FakeClock) {
        var nextId = 1
        var duplicateAll = false
        var reverseDeliveries = false
        var deliverLater = false
        val nodes = LinkedHashMap<String, FakeNode>()
        val nodeByContact = HashMap<String, FakeNode>()
        val groups = LinkedHashMap<String, FakeGroup>()

        fun addNode(name: String, id: String, contacts: List<String>): FakeNode {
            val n = FakeNode(name, id, contacts)
            nodes[id] = n
            nodeByContact[id] = n
            return n
        }

        fun online(n: FakeNode) { n.online = true }
        fun offline(n: FakeNode) { n.online = false }
        fun radioOff(n: FakeNode) { n.radioOff = true }
        fun radioOn(n: FakeNode) { n.radioOff = false }
        fun holdSends(n: FakeNode) { n.held = true }
        fun releaseSends(n: FakeNode) { n.held = false }
        fun failSends(n: FakeNode, times: Int, message: String) { n.failCount = times; n.failMessage = message }
        fun failedSends(n: FakeNode): Int = n.failCount
        fun dropNext(n: FakeNode, times: Int) { n.dropNextDeliveries = times }
        fun dropParts(n: FakeNode, times: Int) { n.dropPartDeliveries = times }
        fun outboxSize(n: FakeNode, group: String): Int = n.outbox.count { it.group == group }

        fun addMember(group: String, n: FakeNode) {
            groups[group]?.members?.add(n.id)
        }

        fun fillOutbox(n: FakeNode, count: Int) {
            val g = groups.values.firstOrNull() ?: return
            repeat(count) {
                val id = "f" + (nextId++).toString().padStart(30, '0')
                n.outbox.add(FakeOutboxRecord(g.id, id, "message", 0, clock.now, clock.now + GroupSync.LIFETIME_MS, 1,
                    mutableListOf(FakeDelivery("other", "queued"))))
            }
        }

        fun expire() {
            for (n in nodes.values) {
                for (r in n.outbox) {
                    if (clock.now >= r.expiresAtMs) {
                        for (d in r.deliveries) if (d.state !in TERMINAL) d.state = "expired"
                    }
                }
            }
        }

        fun flush() {
            if (deliverLater) return
            for (n in nodes.values) {
                if (n.incoming.isEmpty()) continue
                val batch = if (reverseDeliveries) n.incoming.reversed() else n.incoming.toList()
                n.incoming.clear()
                for (row in batch) {
                    if (n.messages.none { it.messageId == row.messageId || (it.author == row.author && it.seq == row.seq) }) {
                        n.messages.add(row.copy(receivedAtMs = clock.now))
                    }
                    if (duplicateAll) {
                        // Same message id again: GroupSync must ignore the double.
                        n.messages.add(row.copy(receivedAtMs = clock.now))
                    }
                    // Mark matching outbox rows delivered on this member for realism.
                    for (m in nodes.values) for (r in m.outbox) {
                        if (r.messageId == row.messageId) for (d in r.deliveries) if (d.member == n.id) d.state = "delivered"
                    }
                }
            }
        }

        fun catchUp(n: FakeNode) {
            // Pathweft catch-up serves the group's stored history oldest rows on older pages.
            val g = groups.values.firstOrNull { n.id in it.members } ?: return
            for (src in nodes.values) {
                if (src.id !in g.members) continue
                for (row in src.messages) {
                    if (row.text == null) continue
                    // Only rows from the shared group history (all fake messages here are group messages).
                    if (n.messages.none { it.messageId == row.messageId }) {
                        n.messages.add(row.copy(receivedAtMs = clock.now))
                    }
                }
            }
        }

        fun createGroup(name: String, owner: FakeNode): FakeGroup {
            val raw = owner.id.take(24) + Integer.toHexString(name.hashCode()) + "0000000000000000000000000000000000000000000000000000000000000000"
            val id = raw.take(64)
            val g = FakeGroup(id, name, linkedSetOf(owner.id))
            groups[id] = g
            return g
        }

        fun send(from: FakeNode, group: String, text: String, lifetimeMs: Long): PathweftResult<GroupSendResult> {
            if (from.held) return PathweftResult.Err(PathweftError(PathweftError.Kind.TIMED_OUT, "held"))
            if (from.failCount > 0) {
                from.failCount--
                return PathweftResult.Err(PathweftError(PathweftError.Kind.REFUSED, from.failMessage))
            }
            val g = groups[group] ?: return PathweftResult.Err(PathweftError(PathweftError.Kind.INVALID_REQUEST, "unknown group"))
            if (from.outbox.count { it.group == group } >= 16) {
                return PathweftResult.Err(PathweftError(PathweftError.Kind.REFUSED, "the group outbox is full (16 records); remove a finished one with `pathweft group outbox-forget`"))
            }
            val seq = ++g.seq[0]
            val msgId = "m" + (nextId++).toString().padStart(31, '0')
            val row = GroupMessageRow(msgId, from.id, seq, clock.now, "message", text, true, emptyList())
            from.messages.add(row)
            val deliveries = ArrayList<FakeDelivery>()
            for (member in g.members) if (member != from.id) deliveries.add(FakeDelivery(member, "queued"))
            from.outbox.add(FakeOutboxRecord(group, msgId, "message", seq, clock.now, clock.now + lifetimeMs, g.members.size - 1, deliveries))
            if (g.members.isNotEmpty() && !from.radioOff) {
                for (member in g.members) {
                    if (member == from.id) continue
                    val peer = nodes[member] ?: continue
                    if (!peer.online || peer.radioOff) continue
                    if (peer.dropNextDeliveries > 0) { peer.dropNextDeliveries--; continue }
                    if (peer.dropPartDeliveries > 0 && text.contains("\"k\":\"p\"")) {
                        peer.dropPartDeliveries--; continue
                    }
                    peer.incoming.add(row)
                }
            }
            return PathweftResult.Ok(GroupSendResult(true, msgId, seq, g.members.size - 1, 0, emptyList(), emptyList(), null))
        }

        fun messagesFor(n: FakeNode, group: String, start: Long?): PathweftResult<GroupMessagesPage> {
            if (!n.online) return PathweftResult.Err(PathweftError(PathweftError.Kind.REFUSED, "Pathweft is not running"))
            val rows = n.messages.reversed() // newest first
            val s = (start ?: 0L).toInt()
            val page = rows.drop(s).take(32)
            val next = if (s + page.size < rows.size) (s + page.size).toLong() else null
            return PathweftResult.Ok(GroupMessagesPage(page, next))
        }

        fun outboxFor(n: FakeNode, group: String): PathweftResult<GroupOutboxPage> {
            val recs = n.outbox.filter { it.group == group }.map {
                GroupOutboxRecord(it.messageId, it.kind, it.seq, it.createdAtMs, it.expiresAtMs, it.fanoutCopies,
                    it.deliveries.map { d -> GroupDelivery(d.member, d.state) }, emptyList())
            }
            return PathweftResult.Ok(GroupOutboxPage(recs, null))
        }

        fun outboxForgetFor(n: FakeNode, group: String, messageId: String): PathweftResult<Boolean> {
            val r = n.outbox.firstOrNull { it.group == group && it.messageId == messageId }
                ?: return PathweftResult.Err(PathweftError(PathweftError.Kind.REFUSED, "unknown group outbox record"))
            if (r.deliveries.any { it.state !in TERMINAL && it.state != "unconfirmed" }) {
                return PathweftResult.Err(PathweftError(PathweftError.Kind.REFUSED, "the record still has copies queued or in flight; cancel it first"))
            }
            n.outbox.remove(r)
            return PathweftResult.Ok(true)
        }

        fun outboxCancelFor(n: FakeNode, group: String, messageId: String): PathweftResult<Int> {
            val r = n.outbox.firstOrNull { it.group == group && it.messageId == messageId }
                ?: return PathweftResult.Err(PathweftError(PathweftError.Kind.REFUSED, "unknown group outbox record"))
            var count = 0
            for (d in r.deliveries) if (d.state == "queued") { d.state = "cancelled"; count++ }
            return PathweftResult.Ok(count)
        }
    }

    private inner class FakeLink(val node: FakeNode) : GroupLink {
        override fun status(start: Long?): PathweftResult<GroupStatusPage> {
            val list = net.groups.values.filter { node.id in it.members }
                .map { GroupSummary(it.id, it.name, true, false) }
            return PathweftResult.Ok(GroupStatusPage(list, null))
        }
        override fun create(name: String): PathweftResult<String> = PathweftResult.Ok(net.createGroup(name, node).id)
        override fun add(group: String, contact: String): PathweftResult<Boolean> {
            val g = net.groups[group] ?: return PathweftResult.Err(PathweftError(PathweftError.Kind.INVALID_REQUEST, "unknown group"))
            g.members.add(contact)
            return PathweftResult.Ok(true)
        }
        override fun send(group: String, text: String, lifetimeMs: Long): PathweftResult<GroupSendResult> =
            net.send(node, group, text, lifetimeMs)
        override fun messages(group: String, start: Long?): PathweftResult<GroupMessagesPage> =
            net.messagesFor(node, group, start)
        override fun outbox(group: String, start: Long?): PathweftResult<GroupOutboxPage> =
            net.outboxFor(node, group)
        override fun outboxForget(group: String, messageId: String): PathweftResult<Boolean> =
            net.outboxForgetFor(node, group, messageId)
        override fun outboxCancel(group: String, messageId: String): PathweftResult<Int> =
            net.outboxCancelFor(node, group, messageId)
        override fun forget(group: String, messageId: String): PathweftResult<Boolean> = PathweftResult.Ok(true)
        override fun contacts(): PathweftResult<List<String>> = PathweftResult.Ok(node.contacts)
    }

    companion object {
        private val TERMINAL = setOf("delivered", "expired", "cancelled", "cancelled_removed")
    }
}
