package org.estudely.pathweft

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.ByteArrayOutputStream
import java.io.InputStream
import java.io.OutputStream
import java.io.PipedInputStream
import java.io.PipedOutputStream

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
}
