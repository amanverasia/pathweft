package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject
import org.junit.After
import org.junit.Assert.*
import org.junit.Test

/** E-119, D-129, E-132: Protected Links are the only mode; forward secrecy and finding paths are always on. */
class NodeSwitchesTest {
    /** The settings string a fresh install starts with (`NodeController.settings()`). */
    private val fresh = JSONObject("""{"name":"Android","listen":"0.0.0.0:0","relay":true,"contacts":[],"routes":[]}""")
    private val off = JSONObject(fresh.toString()).put("discovery", false).put("protected_links", false)
        .put("forward_secrecy", false).put("nearby", false).put("contacts", JSONArray().put("k"))

    @After fun asInTheApp() = NodeSwitches.setChoicesForTest(false)

    private fun allOn(settings: JSONObject) {
        assertTrue(NodeSwitches.forwardSecrecy(settings))
        assertTrue(NodeSwitches.discovery(settings))
        // Every way that follows them.
        assertTrue(NodeSwitches.lanEnabled(true, settings))
        assertTrue(NodeSwitches.wifiAwareEnabled(true, settings))
        assertTrue(NodeSwitches.wifiDirectEnabled(true, settings))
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
        for (key in NodeSwitches.ALWAYS_ON + NodeSwitches.PROTECTED_LINKS) assertFalse(key, counted.has(key))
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
    }

    @Test fun onlyNearbyIsASwitch() {
        assertEquals(setOf(NodeSwitches.NEARBY), NodeSwitches.KEYS)
        for (key in NodeSwitches.ALWAYS_ON + NodeSwitches.PROTECTED_LINKS + listOf("relay", "contacts", "name", "")) {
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

    /** The hook for debug builds: scripts and tests that need fixed routes or other forward secrecy. */
    @Test fun aDebugTestCanTurnTheRemainingSwitchesOff() {
        NodeSwitches.setChoicesForTest(true)
        assertFalse(NodeSwitches.forwardSecrecy(off) || NodeSwitches.discovery(off))
        assertTrue("a missing key is on here too", NodeSwitches.discovery(fresh))
        assertFalse("protected links cannot be turned off even here", NodeSwitches.effective(off).has("protected_links"))
        assertEquals(NodeSwitches.ALWAYS_ON + NodeSwitches.NEARBY, NodeSwitches.KEYS)
        val plain = JSONObject(fresh.toString()).put("discovery", false)
        assertFalse(NodeSwitches.lanEnabled(true, plain) || NodeSwitches.wifiAwareEnabled(true, plain) || NodeSwitches.wifiDirectEnabled(true, plain))
        NodeSwitches.setChoicesForTest(false)
        allOn(off)
    }
}
