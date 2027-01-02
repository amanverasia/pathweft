package org.estudely.pathweft

import org.junit.Assert.*
import org.junit.Test
import org.json.JSONObject
import java.io.File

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
        val old = c.facts(27, legacyRoaming = { true })
        assertTrue(old.getBoolean("metered"))
        assertTrue(old.getBoolean("roaming"))
        assertFalse(old.getBoolean("suspended"))
        val modern = c.facts(28, legacyRoaming = { error("unexpected telephony call") })
        assertFalse(modern.getBoolean("metered"))
        assertFalse(modern.getBoolean("roaming"))
        assertTrue(modern.getBoolean("suspended"))
        assertTrue(c.copy(roaming = true, captive = true).facts(33, legacyRoaming = { false }).getBoolean("captive"))
        assertFalse(InternetCapabilities().facts(26, legacyRoaming = { error("offline") }).getBoolean("available"))
        // Roaming behind a VPN (no cellular transport) still refuses below API 28.
        val vpnOnly = InternetCapabilities("1", validated = true, vpn = true, metered = false)
        assertTrue(vpnOnly.facts(27, legacyRoaming = { true }).getBoolean("roaming"))
        assertFalse(vpnOnly.facts(27, legacyRoaming = { false }).getBoolean("roaming"))
        assertFalse(InternetCapabilities("1", validated = true).facts(27, legacyRoaming = { error("wi-fi") }).getBoolean("roaming"))
        // Below API 31 there is no direct object; Wi-Fi still travels top-level for loading
        // contacts' pages ahead (D-152) without switching on the direct test there.
        val oldWifi = InternetCapabilities("7", validated = true, wifi = true, metered = false)
            .facts(27, legacyRoaming = { false })
        assertTrue(oldWifi.getBoolean("wifi"))
        assertFalse(oldWifi.has("direct"))
        assertFalse(oldWifi.getBoolean("metered"))
        val oldMobile = InternetCapabilities("7", validated = true, cellular = true, metered = false)
            .facts(30, legacyRoaming = { false })
        assertFalse(oldMobile.getBoolean("wifi"))
        val modernWifi = InternetCapabilities("7", validated = true, wifi = true, metered = false)
            .facts(31, legacyRoaming = { false }, direct = JSONObject().put("wifi", true))
        assertFalse("API 31+ reports Wi-Fi inside direct", modernWifi.has("wifi"))
    }

    // T13: the JSON of section 4.1, field for field. The literal example is
    // copied into T2 (Rust) as well: a rename on either side fails a test.
    @Test fun directFactsJson() {
        val example = """{"available":true,"handle":"432","validated":true,"captive":false,"suspended":false,"blocked":false,"cellular":true,"metered":true,"roaming":false,"direct":{"wifi":false,"vpn":false,"v4":true,"v6":true,"operator":"airtel","network":7}}"""
        val caps = InternetCapabilities("432", validated = true, cellular = true, metered = true)
        val link = DirectLink(v4 = true, v6 = true, addresses = emptySet())
        val direct = DirectNetwork.facts(caps, link, "airtel", 7)
        val facts = caps.facts(33, legacyRoaming = { error("unexpected telephony call") }, direct = direct)
        fun keys(o: JSONObject): Set<String> = o.keys().asSequence().toSet()
        assertEquals(keys(JSONObject(example)), keys(facts))
        assertEquals(keys(JSONObject(example).getJSONObject("direct")), keys(direct))
        assertEquals("airtel", direct.getString("operator"))
        assertEquals(7L, direct.getLong("network"))
        assertFalse(direct.getBoolean("wifi"))
        assertTrue(direct.getBoolean("v4") && direct.getBoolean("v6"))
        // No operator on Wi-Fi.
        val wifi = InternetCapabilities("432", validated = true, wifi = true)
        val wifiDirect = DirectNetwork.facts(wifi, link, "airtel", 3)
        assertFalse("no operator on Wi-Fi", wifiDirect.has("operator"))
        assertTrue(wifiDirect.getBoolean("wifi"))
        // The gate as a plain function: below API 31, or without a complete
        // capabilities set, no direct object (and the operator is not read).
        var supplierCalls = 0
        assertNull(DirectNetwork.directObject(30, caps, link, true, { supplierCalls++; "airtel" }, 7))
        assertNull(DirectNetwork.directObject(33, InternetCapabilities(), link, true, { supplierCalls++; "airtel" }, 7))
        assertEquals(0, supplierCalls)
        assertNotNull(DirectNetwork.directObject(31, caps, link, true, { "airtel" }, 7))
        // No direct without a network, and no address anywhere in the JSON.
        val offline = InternetCapabilities().facts(33, legacyRoaming = { error("offline") })
        assertFalse(offline.has("direct"))
        val text = facts.toString()
        assertFalse(Regex("""\d{1,3}(\.\d{1,3}){3}""").containsMatchIn(text))
        assertFalse(text.contains("::"))
    }

    @Test fun manifestPermissionsUnchanged() {
        // T13: the source manifest asks for no telephony permissions (section 4.3).
        // E-147 (D-149) added only REQUEST_IGNORE_BATTERY_OPTIMIZATIONS for Android's own one-tap question.
        val manifest = File("src/main/AndroidManifest.xml").readText()
        assertFalse(manifest.contains("READ_PHONE_STATE"))
        assertFalse(manifest.contains("READ_BASIC_PHONE_STATE"))
        val permissions = Regex("""<uses-permission\s+android:name="([^"]+)"""").findAll(manifest)
            .map { it.groupValues[1] }.toSet()
        assertTrue("android.permission.REQUEST_IGNORE_BATTERY_OPTIMIZATIONS" in permissions)
        assertEquals(19, permissions.size)
    }
}
