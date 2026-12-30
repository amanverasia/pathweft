package org.estudely.pathweft

import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test

/** JVM checks for the E-40 `ble_start` payload rule and the Bluetooth status JSON shape. */
class BleStartAndStatusTest {
    @Test fun startPayloadCanOnlyTurnTheCentralOff() {
        assertTrue(BleStartRequest.centralAllowed(true, JSONObject()))
        assertTrue(BleStartRequest.centralAllowed(true, JSONObject().put("central", true)))
        assertFalse(BleStartRequest.centralAllowed(true, JSONObject().put("central", false)))
        assertFalse("preference off wins", BleStartRequest.centralAllowed(false, JSONObject()))
        assertFalse("payload cannot enable when preference is off",
            BleStartRequest.centralAllowed(false, JSONObject().put("central", true)))
    }

    @Test fun statusReportsCentralDefaultsWhenNoCentralIsRunning() {
        val status = bleStatusJson(
            listening = false, advertising = false, psm = 0, protectedMode = false,
            error = null, links = emptyList(), central = null, dialled = 1,
        )
        assertFalse(status.getBoolean("listening"))
        assertFalse(status.getBoolean("advertising"))
        assertFalse(status.getBoolean("retrying"))
        assertEquals(0, status.getJSONArray("links").length())
        val central = status.getJSONObject("central")
        assertFalse(central.getBoolean("running"))
        assertFalse(central.getBoolean("scanning"))
        assertTrue(central.isNull("mode"))
        assertEquals(1, central.getInt("dialled"))
        assertFalse(central.getBoolean("dialling"))
        assertEquals(0, central.getInt("paused_advertisers"))
        assertEquals(0L, central.getLong("backoff_remaining_ms"))
        assertTrue(central.isNull("error"))
    }

    @Test fun statusReportsRunningCentralFields() {
        val central = BleCentralStatus(
            running = true,
            scanning = true,
            mode = BleScanMode.LOW_POWER,
            dialled = 2,
            dialling = true,
            pausedAdvertisers = 3,
            backoffRemainingMs = 4500L,
            error = "Bluetooth scan failed (1)",
        )
        val status = bleStatusJson(
            listening = true, advertising = true, psm = 130, protectedMode = true,
            error = null, links = emptyList(), central = central, dialled = 0,
        )
        assertEquals(130, status.getInt("psm"))
        assertTrue(status.getBoolean("protected"))
        val out = status.getJSONObject("central")
        assertTrue(out.getBoolean("running"))
        assertTrue(out.getBoolean("scanning"))
        assertEquals("LOW_POWER", out.getString("mode"))
        assertEquals(2, out.getInt("dialled"))
        assertTrue(out.getBoolean("dialling"))
        assertEquals(3, out.getInt("paused_advertisers"))
        assertEquals(4500L, out.getLong("backoff_remaining_ms"))
        assertEquals("Bluetooth scan failed (1)", out.getString("error"))
    }

    @Test fun statusReportsARetryWaitWithoutAnErrorNumber() {
        val status = bleStatusJson(
            listening = true, advertising = false, psm = 130, protectedMode = true,
            error = null, links = emptyList(), central = null, dialled = 0, retrying = true,
        )
        assertTrue(status.getBoolean("listening"))
        assertFalse(status.getBoolean("advertising"))
        assertTrue(status.getBoolean("retrying"))
        assertTrue(status.isNull("error"))
    }
}
