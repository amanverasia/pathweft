package org.estudely.pathweft

import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test

/** E-41, E-42 and D-49: a switch the saved settings never named is on; an explicit false is kept. */
class NodeSwitchesTest {
    /** The settings string a fresh install starts with (`NodeController.settings()`). */
    private val fresh = JSONObject("""{"name":"Android","listen":"0.0.0.0:0","relay":true,"contacts":[],"routes":[]}""")

    @Test fun aFreshSettingsObjectHasAllThreeSwitchesOn() {
        assertTrue(NodeSwitches.protectedLinks(fresh))
        assertTrue(NodeSwitches.forwardSecrecy(fresh))
        assertTrue(NodeSwitches.discovery(fresh))
    }

    @Test fun anExplicitFalseIsKeptSwitchBySwitch() {
        val off = JSONObject(fresh.toString()).put("protected_links", false)
        assertFalse(NodeSwitches.protectedLinks(off))
        assertTrue(NodeSwitches.forwardSecrecy(off))
        assertTrue(NodeSwitches.discovery(off))

        val noSessions = JSONObject(fresh.toString()).put("forward_secrecy", false)
        assertFalse(NodeSwitches.forwardSecrecy(noSessions))
        assertTrue(NodeSwitches.protectedLinks(noSessions))

        val noDiscovery = JSONObject(fresh.toString()).put("discovery", false)
        assertFalse(NodeSwitches.discovery(noDiscovery))
        assertTrue(NodeSwitches.protectedLinks(noDiscovery))
    }

    @Test fun anExplicitTrueIsOn() {
        val on = JSONObject().put("protected_links", true).put("forward_secrecy", true).put("discovery", true)
        assertTrue(NodeSwitches.protectedLinks(on) && NodeSwitches.forwardSecrecy(on) && NodeSwitches.discovery(on))
    }

    @Test fun theSwitchesSurviveBeingWrittenAndReadBack() {
        val saved = JSONObject(fresh.toString()).put("protected_links", false).put("forward_secrecy", false)
        val reloaded = JSONObject(saved.toString())
        assertFalse(NodeSwitches.protectedLinks(reloaded))
        assertFalse(NodeSwitches.forwardSecrecy(reloaded))
        assertTrue(NodeSwitches.discovery(reloaded))
    }

    @Test fun plainLinkAnnouncementsRunOnlyWithDiscoveryOnAndProtectedLinksOff() {
        assertFalse("defaults: Protected Links on", NodeSwitches.liveLinksEnabled(true, fresh))
        val legacy = JSONObject(fresh.toString()).put("protected_links", false)
        assertTrue(NodeSwitches.liveLinksEnabled(true, legacy))
        assertFalse("node stopped", NodeSwitches.liveLinksEnabled(false, legacy))
        assertFalse("discovery off", NodeSwitches.liveLinksEnabled(true, legacy.put("discovery", false)))
    }

    @Test fun theWifiIsWatchedOnlyWithDiscoveryAndProtectedLinksOn() {
        assertTrue("defaults: both on", NodeSwitches.lanEnabled(true, fresh))
        assertFalse("node stopped", NodeSwitches.lanEnabled(false, fresh))
        assertFalse("discovery off", NodeSwitches.lanEnabled(true, JSONObject(fresh.toString()).put("discovery", false)))
        assertFalse("never a plain link", NodeSwitches.lanEnabled(true, JSONObject(fresh.toString()).put("protected_links", false)))
    }

    @Test fun wifiAwareRunsOnlyWithDiscoveryAndProtectedLinksOn() {
        assertTrue("defaults: both on", NodeSwitches.wifiAwareEnabled(true, fresh))
        assertFalse("node stopped", NodeSwitches.wifiAwareEnabled(false, fresh))
        assertFalse("discovery off", NodeSwitches.wifiAwareEnabled(true, JSONObject(fresh.toString()).put("discovery", false)))
        assertFalse("never a plain link", NodeSwitches.wifiAwareEnabled(true, JSONObject(fresh.toString()).put("protected_links", false)))
    }

    @Test fun wifiDirectRunsOnlyWithDiscoveryAndProtectedLinksOn() {
        assertTrue("defaults: both on", NodeSwitches.wifiDirectEnabled(true, fresh))
        assertFalse("node stopped", NodeSwitches.wifiDirectEnabled(false, fresh))
        assertFalse("discovery off", NodeSwitches.wifiDirectEnabled(true, JSONObject(fresh.toString()).put("discovery", false)))
        assertFalse("never a plain link", NodeSwitches.wifiDirectEnabled(true, JSONObject(fresh.toString()).put("protected_links", false)))
    }

    @Test fun aSwitchChangeIsMergedOntoTheLatestSavedSettings() {
        // Two quick toggles: the second one is merged onto what the first saved, not onto the stale copy
        // the screen captured, so the first explicit false survives.
        val staleCopy = JSONObject(fresh.toString())
        val afterFirst = NodeSwitches.withSwitch(JSONObject(fresh.toString()), NodeSwitches.PROTECTED_LINKS, false)
        val afterSecond = NodeSwitches.withSwitch(afterFirst, NodeSwitches.FORWARD_SECRECY, false)
        assertFalse(NodeSwitches.protectedLinks(afterSecond))
        assertFalse(NodeSwitches.forwardSecrecy(afterSecond))
        assertTrue(NodeSwitches.discovery(afterSecond))
        // The old way (merge onto the stale copy) would have lost the first false:
        val lost = NodeSwitches.withSwitch(staleCopy, NodeSwitches.FORWARD_SECRECY, false)
        assertTrue(NodeSwitches.protectedLinks(lost))
    }

    @Test fun mergingASwitchKeepsEverythingElseAndDoesNotChangeTheInput() {
        val latest = JSONObject(fresh.toString()).put("contacts", org.json.JSONArray().put("k")).put("relay", false)
        val merged = NodeSwitches.withSwitch(latest, NodeSwitches.DISCOVERY, false)
        assertEquals(latest.getJSONArray("contacts").toString(), merged.getJSONArray("contacts").toString())
        assertFalse(merged.getBoolean("relay"))
        assertFalse(merged.getBoolean("discovery"))
        assertFalse("input is not modified", latest.has("discovery"))
    }

    @Test fun onlyTheThreeSwitchesCanBeMerged() {
        for (key in listOf("relay", "contacts", "name", "")) {
            try {
                NodeSwitches.withSwitch(fresh, key, false)
                fail("accepted $key")
            } catch (expected: IllegalArgumentException) {
                // refused
            }
        }
    }

    @Test fun theOffConfirmationExplainsTheConsequenceAndTheWayBack() {
        val body = NodeSwitches.FORWARD_SECRECY_OFF_BODY
        assertTrue(body.contains("ignore"))
        assertTrue(body.contains("back on restores secure reception"))
        assertTrue(body.contains("nothing falls back to unprotected"))
    }

    @Test fun theForwardSecrecyTextDoesNotPromiseMoreThanItDelivers() {
        val help = NodeSwitches.FORWARD_SECRECY_HELP
        assertFalse(help.contains("can no longer read old messages"))
        assertTrue(help.contains("secure session"))
        assertTrue(help.contains("Experimental"))
    }

    @Test fun theForwardSecrecyNoteSaysExperimental() {
        assertTrue(NodeSwitches.FORWARD_SECRECY_LABEL.contains("experimental", ignoreCase = true))
        assertTrue(NodeSwitches.FORWARD_SECRECY_HELP.contains("Experimental"))
        assertTrue(NodeSwitches.DISCOVERY_HELP.endsWith("On by default."))
        assertTrue(NodeSwitches.PROTECTED_LINKS_HELP.endsWith("On by default."))
    }
}
