package org.estudely.pathweft

import org.junit.Assert.*
import org.junit.Test

class InternetNetworkTest {
    @Test fun mergesChangesUntilFlush() {
        val delays = mutableListOf<Long>()
        val batch = InternetBatch()
        repeat(5) { batch.changed(delays::add) }
        assertEquals(listOf(2000L), delays)
        batch.flushed()
        batch.changed(delays::add)
        assertEquals(listOf(2000L, 2000L), delays)
    }

    @Test fun factsByApi() {
        val c = InternetCapabilities("432902426637", validated = true, vpn = true, metered = false,
            suspended = true, cellular = true)
        val old = c.facts(27) { true }
        assertTrue(old.getBoolean("metered"))
        assertTrue(old.getBoolean("roaming"))
        assertFalse(old.getBoolean("suspended"))
        val modern = c.facts(28) { error("unexpected telephony call") }
        assertFalse(modern.getBoolean("metered"))
        assertFalse(modern.getBoolean("roaming"))
        assertTrue(modern.getBoolean("suspended"))
        assertTrue(c.copy(roaming = true, captive = true).facts(33) { false }.getBoolean("captive"))
        assertFalse(InternetCapabilities().facts(26) { error("offline") }.getBoolean("available"))
        // Roaming behind a VPN (no cellular transport) still refuses below API 28.
        val vpnOnly = InternetCapabilities("1", validated = true, vpn = true, metered = false)
        assertTrue(vpnOnly.facts(27) { true }.getBoolean("roaming"))
        assertFalse(vpnOnly.facts(27) { false }.getBoolean("roaming"))
        assertFalse(InternetCapabilities("1", validated = true).facts(27) { error("wi-fi") }.getBoolean("roaming"))
    }
}
