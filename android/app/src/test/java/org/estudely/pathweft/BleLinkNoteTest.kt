package org.estudely.pathweft

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.ByteArrayOutputStream
import java.io.InputStream
import java.io.OutputStream
import java.io.PipedInputStream
import java.io.PipedOutputStream
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean

/** E-100 review: the notes that test runs keep must never cost a link or a place. */
class BleLinkNoteTest {
    private class Radio : BleRadioSocket {
        private val never = PipedOutputStream()
        override val address = "AA:BB:CC:DD:EE:FF"
        override val inputStream: InputStream = PipedInputStream(never)
        override val outputStream: OutputStream = ByteArrayOutputStream()
        override fun connect() = Unit
        override fun close() = never.close()
    }

    private fun node() = object : RawPipeStream {
        private val never = PipedOutputStream()
        override val inputStream: InputStream = PipedInputStream(never)
        override val outputStream: OutputStream = ByteArrayOutputStream()
        override fun close() = never.close()
    }

    @Test fun aNoteThatFailsCostsNoLinkAndNoPlace() {
        var broken = false
        val budgets = BleLinkBudgets()
        val table = BleLinkTable(BleLinkSlots(4), budgets, connectLocal = { node() },
            trace = BleTrace({ if (broken) error("broken note") else 0L }))
        val mode = BleLinkMode.Protected("node.sock")
        broken = true
        val opened = table.attach(Radio(), mode, BleLinkBudgets.Origin.ACCEPTED)
        assertTrue("the link opens", opened is BleLinkTable.AttachResult.Opened)
        assertEquals(1, budgets.total())
        table.closeAll()
        assertEquals("the place is given back", 0, budgets.total())
    }

    /** Review N2: closing every link brings the telemetry peak back down with it. */
    @Test fun closingALinkBringsTheTelemetryPeakDown() {
        val radios = TestingTelemetry.radios
        radios.resetAll()
        try {
            TestingTelemetry.recordBleDialled(openLinks = 6) // Six links were open.
            val sent = radios.snapshot()
            assertEquals(6, sent.blePeakLinks)
            val budgets = BleLinkBudgets()
            val table = BleLinkTable(BleLinkSlots(4), budgets, connectLocal = { node() })
            val mode = BleLinkMode.Protected("node.sock")
            assertTrue(table.attach(Radio(), mode, BleLinkBudgets.Origin.ACCEPTED) is BleLinkTable.AttachResult.Opened)
            table.closeAll() // The seat is released: open-now falls to zero.
            radios.commit(sent)
            val after = radios.snapshot()
            assertEquals("no links open, so no peak carried forward", 0, after.blePeakLinks)
            assertTrue("an empty radio section is left out", after.isEmpty())
        } finally {
            radios.resetAll()
        }
    }

    /**
     * E-112: when a peer accepts a protected BLE link and never sends its first byte (0 bytes in),
     * the shipped responder (`protected.rs`) writes 0 bytes until the peer's 34-byte first handshake
     * message arrives (the 68 outbound bytes in the 28 Dec run were from debug-only `LinkTestNode.kt`,
     * which never closes silent links). In the shipped app, `handle_adapter_conn` times out the Noise
     * handshake after `BLE_HANDSHAKE_TIMEOUT` (10 s) and closes the local adapter pipe. Prove the
     * Android bridge + link table close the radio socket cleanly with 0 in / 0 out, record
     * `node_closed`, and immediately release the BLE seat.
     */
    @Test fun zeroByteSilentAcceptedLinkClosesCleanlyAndFreesSeatWhenNodeTimesOutHandshake() {
        val radioClosed = AtomicBoolean(false)
        val neverFromPeer = PipedOutputStream()
        val radioOut = ByteArrayOutputStream()
        val radio = object : BleRadioSocket {
            override val address = "AA:BB:CC:DD:EE:01"
            override val inputStream: InputStream = PipedInputStream(neverFromPeer)
            override val outputStream: OutputStream = radioOut
            override fun connect() = Unit
            override fun close() {
                radioClosed.set(true)
                runCatching { neverFromPeer.close() }
            }
        }
        val fromNode = PipedOutputStream()
        val toNode = ByteArrayOutputStream()
        val nodePipe = object : RawPipeStream {
            override val inputStream: InputStream = PipedInputStream(fromNode)
            override val outputStream: OutputStream = toNode
            override fun close() = runCatching { fromNode.close() }.let { Unit }
        }

        val trace = BleTrace()
        val budgets = BleLinkBudgets()
        val released = CountDownLatch(1)
        val table = BleLinkTable(
            slots = BleLinkSlots(4),
            budgets = budgets,
            connectLocal = { nodePipe },
            onSeatReleased = { released.countDown() },
            trace = trace,
        )
        val opened = table.attach(radio, BleLinkMode.Protected("node.sock"), BleLinkBudgets.Origin.ACCEPTED)
        assertTrue(opened is BleLinkTable.AttachResult.Opened)
        val linkId = (opened as BleLinkTable.AttachResult.Opened).link.id
        assertEquals(1, budgets.total())

        // Neither side has written a byte: the responder waits for the peer's 34-byte Noise message,
        // then `handle_adapter_conn` drops the local pipe when `BLE_HANDSHAKE_TIMEOUT` expires (10 s).
        fromNode.close()

        assertTrue("BLE seat must be released promptly after node handshake timeout", released.await(2, TimeUnit.SECONDS))
        assertTrue("radio socket must be closed", radioClosed.get())
        assertFalse("link must no longer be open", table.isOpen(linkId))
        assertEquals("accepted seat must be returned", 0, budgets.total())

        val events = trace.json().getJSONArray("events")
        val closedEntry = (0 until events.length())
            .map { events.getJSONObject(it) }
            .first { it.getString("what") == "closed" }
        assertEquals(0L, closedEntry.getLong("in_bytes"))
        assertEquals(0L, closedEntry.getLong("out_bytes"))
        assertEquals("node_closed", closedEntry.getString("reason"))
    }
}
