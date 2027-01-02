package org.estudely.pathweft.mini

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class MiniBridgeTest {
    private val peerB = "b".repeat(64)
    private val peerA = "a".repeat(64)

    @Test
    fun seqIsOddForStarterAndEvenForPeerAndIdsAreUnique() {
        val store = MemoryStore()
        val bridge = MiniBridge(store)
        val s1 = bridge.post(peerB, "chess", true, """{"t":"m","n":1}""", 100L)!!
        val s2 = bridge.post(peerB, "chess", true, """{"t":"m","n":2}""", 200L)!!
        assertEquals(1, s1)
        assertEquals(3, s2)
        val p1 = bridge.post(peerA, "chess", false, """{"t":"m","n":1}""", 150L)!!
        val p2 = bridge.post(peerA, "chess", false, """{"t":"m","n":2}""", 250L)!!
        assertEquals(2, p1)
        assertEquals(4, p2)
        val ids = (bridge.list(peerB, "chess", true) + bridge.list(peerA, "chess", false)).map { it.id }
        assertEquals(4, ids.size)
        assertEquals(4, ids.toSet().size)
        for (id in ids) assertTrue(MiniProtocol.isValidEntryId(id))
    }

    @Test
    fun entriesTravelBothWaysWithMineAndFromRoles() {
        val storeA = MemoryStore()
        val storeB = MemoryStore()
        val a = MiniBridge(storeA)
        val b = MiniBridge(storeB)
        val seqA = a.post(peerB, "chess", true, """{"t":"m","m":"e2e4"}""", 100L)!!
        val ownA = a.ownEntry(peerB, "chess", true, seqA)!!
        val received = b.receiveEntry(peerA, "chess", "s", seqA, 100L, ownA.dataJson, ownA.id)!!
        assertTrue(received.isNew)
        assertFalse(received.localStarter)
        assertEquals(1, b.list(peerA, "chess", false).size)
        val viewB = b.list(peerA, "chess", false)[0]
        assertFalse(viewB.mine)
        assertEquals("s", viewB.role)
        assertEquals(ownA.id, viewB.id)

        val seqB = b.post(peerA, "chess", false, """{"t":"m","m":"e7e5"}""", 120L)!!
        assertEquals(2, seqB)
        val ownB = b.ownEntry(peerA, "chess", false, seqB)!!
        val recvA = a.receiveEntry(peerB, "chess", "p", seqB, 120L, ownB.dataJson, ownB.id)!!
        assertTrue(recvA.isNew)
        assertTrue(recvA.localStarter)
        assertEquals(2, a.list(peerB, "chess", true).size)
        val viewA = a.list(peerB, "chess", true).first { it.seq == 2 }
        assertFalse(viewA.mine)
        assertTrue(a.list(peerB, "chess", true).first { it.seq == 1 }.mine)
    }

    @Test
    fun samePageIdFromTwoContactsKeepsSeparateEntryLogs() {
        val store = MemoryStore()
        val bridge = MiniBridge(store)
        val peerC = "c".repeat(64)
        val a1 = bridge.receiveEntry(peerA, "shared", "s", 1, 100L, """{"t":"first","n":1}""", "id-a1")!!
        assertTrue(a1.isNew)
        val bOwn = bridge.post(peerA, "shared", false, """{"t":"first","n":2}""", 110L)!!
        assertEquals(2, bOwn)
        assertEquals(2, bridge.list(peerA, "shared", false).size)
        // The same page id arrives from a different person: its own log, not a reset of the first.
        val c1 = bridge.receiveEntry(peerC, "shared", "s", 1, 120L, """{"t":"second","n":1}""", "id-c1")!!
        assertTrue(c1.isNew)
        assertEquals(2, bridge.list(peerA, "shared", false).size)
        assertEquals(1, bridge.list(peerC, "shared", false).size)
        assertEquals("id-a1", bridge.list(peerA, "shared", false).first { !it.mine }.id)
        assertEquals("id-c1", bridge.list(peerC, "shared", false).first { !it.mine }.id)
        val cOwn = bridge.post(peerC, "shared", false, """{"t":"second","n":2}""", 130L)!!
        assertEquals(2, cOwn)
        assertEquals(2, bridge.list(peerA, "shared", false).size)
        assertEquals(2, bridge.list(peerC, "shared", false).size)
        // An own post to C's log does not touch the entry log with A.
        assertEquals(listOf("id-a1"), bridge.list(peerA, "shared", false).filter { !it.mine }.map { it.id })
        // Same page id arriving from A after C still goes to A's log.
        val a2 = bridge.receiveEntry(peerA, "shared", "s", 3, 140L, """{"t":"first","n":3}""", "id-a2")!!
        assertTrue(a2.isNew)
        assertEquals(3, bridge.list(peerA, "shared", false).size)
        assertEquals(2, bridge.list(peerC, "shared", false).size)
    }

    @Test
    fun duplicateDeliveryIsStoredOnceAndReportedNotNew() {
        val store = MemoryStore()
        val bridge = MiniBridge(store)
        val first = bridge.receiveEntry(peerA, "poll", "s", 1, 50L, """{"t":"v","n":1}""", "id-one")!!
        assertTrue(first.isNew)
        val again = bridge.receiveEntry(peerA, "poll", "s", 1, 50L, """{"t":"v","n":1}""", "id-one")!!
        assertFalse(again.isNew)
        assertEquals(1, bridge.list(peerA, "poll", false).size)
        // A different id on the same role+seq is still the same entry (first one wins).
        val other = bridge.receiveEntry(peerA, "poll", "s", 1, 90L, """{"t":"v","n":2}""", "id-two")!!
        assertFalse(other.isNew)
        assertEquals(1, bridge.list(peerA, "poll", false).size)
        assertNull(bridge.receiveEntry(peerA, "poll", "s", 1, 50L, """{"t":"v"}""", "bad id!"))
        // Role "p" is the other side's log (this phone is the starter there), so it is accepted separately.
        assertNotNull(bridge.receiveEntry(peerA, "poll", "p", 1, 50L, """{"t":"v"}""", "id-three"))
    }

    @Test
    fun listIsOrderedByTimeThenSeq() {
        val store = MemoryStore()
        val bridge = MiniBridge(store)
        bridge.receiveEntry(peerA, "poll", "s", 3, 300L, """{"n":3}""", "id-3")
        bridge.receiveEntry(peerA, "poll", "s", 1, 100L, """{"n":1}""", "id-1")
        bridge.receiveEntry(peerA, "poll", "s", 2, 200L, """{"n":2}""", "id-2")
        bridge.receiveEntry(peerA, "poll", "s", 5, 200L, """{"n":5}""", "id-5")
        val order = bridge.list(peerA, "poll", false).map { it.seq }
        assertEquals(listOf(1, 2, 5, 3), order)
    }

    @Test
    fun ackMarksOwnEntryAndUnackedListShrinks() {
        val store = MemoryStore()
        val bridge = MiniBridge(store)
        val seq = bridge.post(peerB, "chess", true, """{"t":"m"}""", 10L)!!
        val own = bridge.ownEntry(peerB, "chess", true, seq)!!
        assertEquals(1, bridge.allOwnUnacked().size)
        assertEquals(own.id, bridge.allOwnUnacked()[0].id)
        assertEquals(1, bridge.unackedCount(peerB, "chess", true))
        assertFalse(bridge.ackOwnEntry(peerB, "chess", "p", seq))
        assertTrue(bridge.ackOwnEntry(peerB, "chess", "s", seq))
        assertFalse(bridge.ackOwnEntry(peerB, "chess", "s", seq))
        assertTrue(bridge.allOwnUnacked().isEmpty())
        assertEquals(0, bridge.unackedCount(peerB, "chess", true))
    }

    @Test
    fun logsAreSeparatePerContactPageAndStarterRole() {
        val store = MemoryStore()
        val bridge = MiniBridge(store)
        bridge.post(peerB, "chess", true, """{"a":1}""", 1L)
        bridge.post(peerB, "poll", true, """{"a":2}""", 2L)
        bridge.post("c".repeat(64), "chess", true, """{"a":3}""", 3L)
        bridge.post(peerB, "chess", false, """{"a":4}""", 4L)
        assertEquals(1, bridge.list(peerB, "chess", true).size)
        assertEquals(1, bridge.list(peerB, "poll", true).size)
        assertEquals(1, bridge.list("c".repeat(64), "chess", true).size)
        assertEquals(1, bridge.list(peerB, "chess", false).size)
    }

    @Test
    fun logLimitAndInputLimits() {
        val store = MemoryStore()
        val bridge = MiniBridge(store)
        for (i in 0 until MiniProtocol.MAX_LOG_ENTRIES) {
            assertNotNull(bridge.post(peerB, "big", true, """{"i":$i}""", i.toLong()))
        }
        assertNull(bridge.post(peerB, "big", true, """{"over":1}""", 999L))
        // Fill the other log (this phone as peer) through received role "s" entries.
        val peerLog = MiniBridge(MemoryStore())
        for (i in 0 until MiniProtocol.MAX_LOG_ENTRIES) {
            assertNotNull(peerLog.receiveEntry(peerA, "big", "s", i + 1, i.toLong(), """{"i":$i}""", "rid-$i"))
        }
        assertNull(peerLog.receiveEntry(peerA, "big", "s", 999_999, 1L, """{"x":1}""", "id-over"))
        assertNull(bridge.post(peerB, "chess", true, """{"pad":"${"x".repeat(400)}"}""", 1L))
        assertNull(bridge.post(peerB, "chess", true, "not json", 1L))
    }

    @Test
    fun storageIsPerPageAndContactWith16KbLimit() {
        val store = MemoryStore()
        val bridge = MiniBridge(store)
        assertNull(bridge.storageSet(peerB, "chess", "key", "value"))
        assertEquals("value", bridge.storageGet(peerB, "chess", "key"))
        assertNull(bridge.storageGet(peerB, "poll", "key"))
        assertNull(bridge.storageGet(peerA, "chess", "key"))
        assertNotNull(bridge.storageSet(peerB, "chess", "k".repeat(129), "v"))
        // Fill near 16 KB and then exceed it.
        val big = bridge.storageSet(peerB, "poll", "blob", "x".repeat(15 * 1024))
        assertNull(big)
        val over = bridge.storageSet(peerB, "poll", "more", "y".repeat(2 * 1024))
        assertNotNull(over)
        assertTrue(over!!.contains("16 KB"))
        assertNotNull(bridge.storageSet(peerB, "poll", "more", "y".repeat(1025)))
    }

    @Test
    fun bridgePersistsAcrossStoreInstances() {
        val store = MemoryStore()
        val bridge = MiniBridge(store)
        val seq = bridge.post(peerB, "chess", true, """{"t":"m"}""", 10L)!!
        bridge.receiveEntry(peerB, "chess", "p", 2, 20L, """{"t":"m"}""", "id-peer")
        bridge.storageSet(peerB, "chess", "k", "v")
        val again = MiniBridge(store)
        assertEquals(2, again.list(peerB, "chess", true).size)
        assertEquals(seq, again.list(peerB, "chess", true).first().seq)
        assertNotEquals(again.list(peerB, "chess", true)[0].id, again.list(peerB, "chess", true)[1].id)
        assertEquals("v", again.storageGet(peerB, "chess", "k"))
        assertEquals(1, again.allOwnUnacked().size)
    }

    @Test
    fun entryJsonShapeHasAllContractFields() {
        val json = EntryJson.view(3, "id-3", false, peerA, "Sam", """{"t":"m"}""", 123L)
        assertEquals(3, json.getInt("seq"))
        assertEquals("id-3", json.getString("id"))
        assertFalse(json.getBoolean("mine"))
        assertEquals(JSONObject().put("id", peerA).put("alias", "Sam").toString(), json.getJSONObject("from").toString())
        assertEquals("m", json.getJSONObject("data").getString("t"))
        assertEquals(123L, json.getLong("at"))
    }
}
