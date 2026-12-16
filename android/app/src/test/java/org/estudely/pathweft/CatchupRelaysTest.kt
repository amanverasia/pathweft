package org.estudely.pathweft

import org.junit.Assert.*
import org.junit.Test

class CatchupRelaysTest {
    private fun relays(text: String) = (CatchupRelays.parse(text) as CatchupRelays.Parsed.Relays).relays
    private fun invalid(text: String) = (CatchupRelays.parse(text) as CatchupRelays.Parsed.Invalid).message

    @Test fun emptyTextMeansNoCatchUp() {
        assertEquals(emptyList<String>(), relays(""))
        assertEquals(emptyList<String>(), relays("  \n\r\n \n"))
    }

    @Test fun oneAddressPerLineIsKeptInOrderAndTrimmed() {
        assertEquals(listOf("192.168.0.5:47001", "10.0.0.9:80", "[fe80::1]:4000"),
            relays(" 192.168.0.5:47001 \r\n\n10.0.0.9:80\n[fe80::1]:4000\n"))
    }

    @Test fun namesBadPortsAndMalformedLinesAreRejectedWithTheLineNumber() {
        assertTrue(invalid("relay.example.org:47001").startsWith("Line 1 "))
        assertTrue(invalid("10.0.0.1:1\n10.0.0.2").startsWith("Line 2 "))
        for (bad in listOf("10.0.0.1:0", "10.0.0.1:65536", "10.0.0.1:-1", "10.0.0.256:80", "10.0.0.1", "10.0.0:80",
            "010.0.0.1:80", "http://10.0.0.1:80", "10.0.0.1:80 extra", "[10.0.0.1]:80", "[::1]", "::1:80", "10.0.0.1:80,10.0.0.2:80")) {
            assertTrue("$bad was accepted", CatchupRelays.parse(bad) is CatchupRelays.Parsed.Invalid)
        }
    }

    @Test fun duplicatesAndMoreThanEightRelaysAreRejected() {
        assertTrue(invalid("10.0.0.1:80\n10.0.0.2:80\n10.0.0.1:80").startsWith("Line 3 "))
        assertTrue(invalid("10.0.0.1:080\n10.0.0.1:80").startsWith("Line 2 "))
        val eight = (1..8).joinToString("\n") { "10.0.0.$it:80" }
        assertEquals(8, relays(eight).size)
        assertTrue(invalid(eight + "\n10.0.0.9:80").contains("at most 8"))
    }

    @Test fun formatIsTheInverseOfParse() {
        val list = listOf("10.0.0.1:80", "[::1]:9")
        assertEquals(list, relays(CatchupRelays.format(list)))
        assertEquals("", CatchupRelays.format(emptyList()))
    }
}
