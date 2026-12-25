package org.estudely.pathweft

import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test
import java.net.InetAddress

// iroh trial (D-97) step 3: T11 and T12. Plain classes only, no Android object.
class DirectNetworkTest {
    @Test fun operatorWords() {
        // T11: known Indian carrier names map to their fixed word.
        assertEquals("airtel", DirectNetwork.operatorWord("airtel", null))
        assertEquals("airtel", DirectNetwork.operatorWord("Airtel 5G", null))
        assertEquals("jio", DirectNetwork.operatorWord("Jio True5G", null))
        assertEquals("jio", DirectNetwork.operatorWord("JIO 4G", null))
        assertEquals("vi", DirectNetwork.operatorWord("Vi India", null))
        assertEquals("vi", DirectNetwork.operatorWord("Vi", null))
        assertEquals("vi", DirectNetwork.operatorWord("Vodafone IN", null))
        assertEquals("vi", DirectNetwork.operatorWord("IDEA", null))
        assertEquals("bsnl", DirectNetwork.operatorWord("BSNL Mobile", null))
        assertEquals("bsnl", DirectNetwork.operatorWord("CellOne", null))
        // Anything else, or empty: other. "Vi" inside a longer word is not Vi.
        assertEquals("other", DirectNetwork.operatorWord("", null))
        assertEquals("other", DirectNetwork.operatorWord(null, null))
        assertEquals("other", DirectNetwork.operatorWord("Vietnam Mobile", null))
        assertEquals("other", DirectNetwork.operatorWord("Video", null))
        assertEquals("other", DirectNetwork.operatorWord("T-Mobile", null))
        // A present numeric code outside India (404/405) wins over the name.
        assertEquals("other", DirectNetwork.operatorWord("Airtel", "62130"))
        assertEquals("airtel", DirectNetwork.operatorWord("Airtel", "40410"))
        assertEquals("airtel", DirectNetwork.operatorWord("Airtel", "405"))
        assertEquals("airtel", DirectNetwork.operatorWord("Airtel", ""))
    }

    @Test fun numberRisesOnlyOnRealChanges() {
        // T12: identical capabilities do not rise; each changed flag does.
        val changes = DirectChanges()
        var last: InternetCapabilities? = null
        fun onCaps(next: InternetCapabilities) {
            if (DirectNetwork.capsChanged(last, next)) changes.raise()
            last = next
        }
        val base = InternetCapabilities("432", validated = true, cellular = true, metered = true)
        onCaps(base)
        val first = changes.current()
        onCaps(base.copy())
        onCaps(base.copy())
        assertEquals("identical capabilities must not rise", first, changes.current())
        for (changed in listOf(
            base.copy(validated = false), base.copy(captive = true), base.copy(suspended = true),
            base.copy(blocked = true), base.copy(cellular = false), base.copy(metered = false),
            base.copy(vpn = true), base.copy(roaming = true), base.copy(wifi = true),
            base.copy(handle = "999"),
        )) {
            val before = changes.current()
            onCaps(changed)
            assertEquals("change must rise: $changed", before + 1, changes.current())
            onCaps(base)
            assertEquals("back must rise again", before + 2, changes.current())
        }
        // Away and back within the batching window still ends a run in the
        // node, because the number is not the same (section 4.2).
        val away = changes.current()
        onCaps(base.copy(validated = false))
        onCaps(base)
        assertEquals(away + 2, changes.current())
    }

    private fun link(vararg addresses: String) =
        DirectLink(true, true, addresses.map { InetAddress.getByName(it) }.toSet())

    private fun risen(changes: DirectChanges, step: () -> Unit): Long {
        val before = changes.current()
        step()
        return changes.current() - before
    }

    @Test fun eachRuleRaisesTheNumber() {
        val changes = DirectChanges()
        val raises = DirectRaises(changes)
        val first = Any()
        val caps = InternetCapabilities("1", validated = true, wifi = true)
        // Rule 1: the first network, another one and a lost one; not the same again.
        assertEquals(1L, risen(changes) { raises.available(null, first) })
        assertFalse(raises.complete)
        assertEquals(0L, risen(changes) { raises.available(first, first) })
        assertEquals(1L, risen(changes) { raises.available(first, Any()) })
        // Blocked before the first capabilities: nothing has changed yet.
        assertEquals(0L, risen(changes) { raises.blocked(caps.copy(blocked = true)) })
        assertFalse(raises.complete)
        // Rule 2: the first complete capabilities and every real change.
        assertEquals(1L, risen(changes) { raises.capabilities(caps) })
        assertTrue(raises.complete)
        assertEquals(0L, risen(changes) { raises.capabilities(caps.copy()) })
        assertEquals(1L, risen(changes) { raises.capabilities(caps.copy(validated = false)) })
        assertEquals(1L, risen(changes) { raises.blocked(caps.copy(validated = false, blocked = true)) })
        assertEquals(0L, risen(changes) { raises.blocked(caps.copy(validated = false, blocked = true)) })
        // Rule 3: the first link and an added address do not count, a lost one does.
        assertEquals(0L, risen(changes) { raises.linked(link("192.168.1.2")) })
        assertEquals(0L, risen(changes) { raises.linked(link("192.168.1.2", "2001:db8::1")) })
        assertEquals(1L, risen(changes) { raises.linked(link("192.168.1.2")) })
        // Rule 4: a lost network, which also forgets what it was.
        assertEquals(1L, risen(changes) { raises.lost() })
        assertFalse(raises.complete)
        assertNull(raises.link)
        assertEquals(0L, risen(changes) { raises.linked(link("10.0.0.1")) })
    }

    @Test fun whileTheTrialIsOffNothingNewIsReadOrReported() {
        val mobile = InternetCapabilities("1", validated = true, cellular = true)
        var read = 0
        val off = DirectNetwork.directObject(34, mobile, null, false, { read++; "airtel" }, 1)!!
        assertEquals(0, read)
        assertFalse(off.has("operator"))
        val on = DirectNetwork.directObject(34, mobile, null, true, { read++; "airtel" }, 1)!!
        assertEquals(1, read)
        assertEquals("airtel", on.getString("operator"))
        DirectNetwork.directObject(34, mobile.copy(cellular = false), null, true, { read++; "airtel" }, 1)
        assertEquals("Wi-Fi reads no operator", 1, read)
        assertFalse(DirectNetwork.reportsLinkChange(34, false))
        assertFalse(DirectNetwork.reportsLinkChange(30, true))
        assertTrue(DirectNetwork.reportsLinkChange(31, true))
    }

    @Test fun onlyTheBridgesAnswersSayWhetherTheTrialIsOn() {
        fun answer(ok: Boolean, result: String) = JSONObject("""{"ok":$ok,"result":$result}""")
        assertEquals(true, DirectNetwork.trialSaid("internet_network", answer(true, """{"direct_on":true}""")))
        assertEquals(false, DirectNetwork.trialSaid("internet_network", answer(true, """{"direct_on":false}""")))
        assertNull(DirectNetwork.trialSaid("internet_network", answer(true, """{"eligible":true}""")))
        assertNull(DirectNetwork.trialSaid("internet_network", answer(false, """{"direct_on":true}""")))
        assertEquals(true, DirectNetwork.trialSaid("direct_set", answer(true, """{"on":true}""")))
        assertEquals(false, DirectNetwork.trialSaid("direct_status", answer(true, """{"on":false}""")))
        assertNull(DirectNetwork.trialSaid("direct_test_now", answer(true, """{"on":true}""")))
        // "Help test delivery" off counts as off; on says nothing about the trial.
        assertEquals(false, DirectNetwork.trialSaid("check_set", answer(true, """{"on":false}""")))
        assertNull(DirectNetwork.trialSaid("check_set", answer(true, """{"on":true}""")))
        assertNull(DirectNetwork.trialSaid("check_set", answer(false, """{"on":false}""")))
        assertNull(DirectNetwork.trialSaid("internet_status", answer(true, """{"on":true}""")))
    }

    @Test fun networkIdentityChanges() {
        // Rule 1 as a plain comparison: the first network counts, the same
        // network again does not, another one does.
        val first = Any()
        val second = Any()
        assertTrue(DirectNetwork.changedNetwork(null, first))
        assertFalse(DirectNetwork.changedNetwork(first, first))
        assertTrue(DirectNetwork.changedNetwork(first, second))
        assertTrue(DirectNetwork.changedNetwork(second, null))
    }

    @Test fun linkLossAndUsableAddresses() {
        // T12: a lost address counts; an added one alone does not.
        val a = InetAddress.getByName("192.168.1.2")
        val b = InetAddress.getByName("2001:db8::1")
        val c = InetAddress.getByName("2001:db8::2")
        val old = DirectLink(true, true, setOf(a, b))
        assertFalse(old.lost(DirectLink(true, true, setOf(a, b, c))))
        assertTrue("a lost address counts", old.lost(DirectLink(true, true, setOf(a))))
        assertTrue("the other family lost counts", old.lost(DirectLink(true, false, setOf(a))))
        assertFalse(old.lost(DirectLink(true, true, setOf(a, b))))
        // Away and back: the loss event fired on the way away.
        assertTrue(old.lost(DirectLink(false, false, emptySet())))
        // Loopback, link-local, any-local, multicast and unique-local are
        // not usable; ordinary addresses are, LAN-private included.
        for (bad in listOf("127.0.0.1", "::1", "169.254.1.1", "fe80::1", "0.0.0.0", "::",
                           "224.0.0.1", "fc00::1", "fd12:3456::1", "fec0::1")) {
            assertFalse("not usable: $bad", DirectNetwork.usable(InetAddress.getByName(bad)))
        }
        for (good in listOf("8.8.8.8", "192.168.1.2", "2001:db8::1")) {
            assertTrue("usable: $good", DirectNetwork.usable(InetAddress.getByName(good)))
        }
    }
}
