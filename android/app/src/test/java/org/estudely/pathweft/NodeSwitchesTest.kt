package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject
import org.junit.After
import org.junit.Assert.*
import org.junit.Test

/** E-119, D-129: Protected Links, forward secrecy and finding paths are always on, whatever an older version saved. */
class NodeSwitchesTest {
    /** The settings string a fresh install starts with (`NodeController.settings()`). */
    private val fresh = JSONObject("""{"name":"Android","listen":"0.0.0.0:0","relay":true,"contacts":[],"routes":[]}""")
    private val off = JSONObject(fresh.toString()).put("discovery", false).put("protected_links", false)
        .put("forward_secrecy", false).put("nearby", false).put("contacts", JSONArray().put("k"))

    @After fun asInTheApp() = NodeSwitches.setChoicesForTest(false)

    private fun allOn(settings: JSONObject) {
        assertTrue(NodeSwitches.protectedLinks(settings))
        assertTrue(NodeSwitches.forwardSecrecy(settings))
        assertTrue(NodeSwitches.discovery(settings))
        // Every way that follows them.
        assertTrue(NodeSwitches.lanEnabled(true, settings))
        assertTrue(NodeSwitches.wifiAwareEnabled(true, settings))
        assertTrue(NodeSwitches.wifiDirectEnabled(true, settings))
        assertFalse("never a plain link", NodeSwitches.liveLinksEnabled(true, settings))
    }

    @Test fun aSavedFalseHasNoEffect() {
        allOn(fresh)
        allOn(off)
        for (key in NodeSwitches.ALWAYS_ON) allOn(JSONObject(fresh.toString()).put(key, false))
        // Anything else a hand can write there has none either.
        for (value in listOf(JSONObject.NULL, "false", 0, JSONObject())) allOn(JSONObject(fresh.toString()).put("protected_links", value))
    }

    @Test fun theNodeNeverGetsOrKeepsThem() {
        val counted = NodeSwitches.effective(off)
        for (key in NodeSwitches.ALWAYS_ON) assertFalse(key, counted.has(key))
        // All the rest is as it was saved, the choice about Nearby too, and the input is not changed.
        assertEquals(setOf("name", "listen", "relay", "contacts", "routes", "nearby"), counted.keys().asSequence().toSet())
        assertEquals("""["k"]""", counted.getJSONArray("contacts").toString())
        assertFalse(counted.getBoolean("nearby"))
        assertTrue(off.has("discovery"))
        // The same for the text as it is saved.
        assertEquals(counted.toString(), NodeSwitches.effective(off.toString()))
        assertEquals(fresh.toString(), NodeSwitches.effective(fresh.toString()))
    }

    @Test fun savedTextThatOnlyNamesAKeyOrCannotBeReadIsNotChanged() {
        val named = JSONObject(fresh.toString()).put("name", "discovery").toString()
        assertEquals("discovery", JSONObject(NodeSwitches.effective(named)).getString("name"))
        assertEquals("""{"discovery":""", NodeSwitches.effective("""{"discovery":"""))
    }

    @Test fun nothingRunsWithTheNodeStopped() {
        assertFalse(NodeSwitches.lanEnabled(false, fresh))
        assertFalse(NodeSwitches.wifiAwareEnabled(false, fresh))
        assertFalse(NodeSwitches.wifiDirectEnabled(false, fresh))
        assertFalse(NodeSwitches.liveLinksEnabled(false, fresh))
    }

    @Test fun onlyNearbyIsASwitch() {
        assertEquals(setOf(NodeSwitches.NEARBY), NodeSwitches.KEYS)
        for (key in NodeSwitches.ALWAYS_ON + listOf("relay", "contacts", "name", "")) {
            try {
                NodeSwitches.withSwitch(fresh, key, false)
                fail("accepted $key")
            } catch (expected: IllegalArgumentException) {
                // refused
            }
        }
    }

    @Test fun aSwitchChangeIsMergedOntoTheLatestSavedSettings() {
        val latest = JSONObject(fresh.toString()).put("contacts", JSONArray().put("k")).put("relay", false)
        val merged = NodeSwitches.withSwitch(latest, NodeSwitches.NEARBY, false)
        assertEquals("""["k"]""", merged.getJSONArray("contacts").toString())
        assertFalse(merged.getBoolean("relay"))
        assertFalse(merged.getBoolean("nearby"))
        assertFalse("input is not modified", latest.has("nearby"))
    }

    /** The hook for debug builds: scripts and tests that need plain links or fixed routes. */
    @Test fun aDebugTestCanTurnThemOff() {
        NodeSwitches.setChoicesForTest(true)
        assertFalse(NodeSwitches.protectedLinks(off) || NodeSwitches.forwardSecrecy(off) || NodeSwitches.discovery(off))
        assertTrue("a missing key is on here too", NodeSwitches.protectedLinks(fresh) && NodeSwitches.discovery(fresh))
        assertEquals(off.toString(), NodeSwitches.effective(off.toString()))
        assertEquals(NodeSwitches.ALWAYS_ON + NodeSwitches.NEARBY, NodeSwitches.KEYS)
        val plain = JSONObject(fresh.toString()).put("protected_links", false)
        assertTrue("plain links announce themselves", NodeSwitches.liveLinksEnabled(true, plain))
        assertFalse(NodeSwitches.lanEnabled(true, plain) || NodeSwitches.wifiAwareEnabled(true, plain) || NodeSwitches.wifiDirectEnabled(true, plain))
        assertFalse(NodeSwitches.liveLinksEnabled(true, plain.put("discovery", false)))
        NodeSwitches.setChoicesForTest(false)
        allOn(off)
    }
}
