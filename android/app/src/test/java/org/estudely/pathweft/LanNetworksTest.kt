package org.estudely.pathweft

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** E-18: which network the node announces itself on, and when it is told. */
class LanNetworksTest {
    private fun address(text: String): LanNetworks.Address {
        val (ip, prefix) = text.split("/")
        return LanNetworks.Address(ip.split(".").map { it.toInt() }, prefix.toInt())
    }

    private fun wifi(vararg addresses: String) = LanNetworks.Seen(wifi = true, addresses = addresses.map(::address))
    private fun ethernet(vararg addresses: String) = LanNetworks.Seen(ethernet = true, addresses = addresses.map(::address))

    @Test fun theWifiAddressIsNamedWithItsPrefix() {
        assertEquals("192.168.1.20/24", LanNetworks.choose(listOf(wifi("192.168.1.20/24"))))
        assertEquals("10.0.0.7/8", LanNetworks.choose(listOf(wifi("10.0.0.7/8"))))
        assertEquals("172.20.1.2/16", LanNetworks.choose(listOf(wifi("172.20.1.2/16"))))
        assertEquals("169.254.3.4/16", LanNetworks.choose(listOf(wifi("169.254.3.4/16"))))
        assertNull("no network", LanNetworks.choose(emptyList()))
    }

    @Test fun neverAVpnNorANetworkThatIsNeitherWifiNorEthernet() {
        val vpn = wifi("10.8.0.2/24").copy(vpn = true)
        assertNull(LanNetworks.choose(listOf(vpn)))
        val other = LanNetworks.Seen(addresses = listOf(address("192.168.1.20/24")))
        assertNull("mobile data or anything else", LanNetworks.choose(listOf(other)))
        assertEquals("192.168.1.20/24", LanNetworks.choose(listOf(vpn, other, wifi("192.168.1.20/24"))))
    }

    @Test fun onlyTheAddressesTheNodeAccepts() {
        for (bad in listOf("8.8.8.8/24", "100.100.1.2/10", "127.0.0.1/8", "192.168.1.20/7", "192.168.1.20/31",
                "192.168.1.0/24", "192.168.1.255/24", "172.32.0.1/16", "224.0.0.1/8")) {
            assertNull(bad, LanNetworks.choose(listOf(wifi(bad))))
        }
        assertFalse(LanNetworks.usable(LanNetworks.Address(listOf(192, 168, 1), 24)))
        assertFalse(LanNetworks.usable(LanNetworks.Address(listOf(192, 168, 1, 300), 24)))
        // A public address beside the private one does not count.
        assertEquals("192.168.1.20/24", LanNetworks.choose(listOf(wifi("8.8.8.8/24", "192.168.1.20/24"))))
    }

    @Test fun wifiComesBeforeEthernetAndTheChoiceIsAlwaysTheSame() {
        assertEquals("192.168.1.20/24", LanNetworks.choose(listOf(ethernet("10.0.0.5/8"), wifi("192.168.1.20/24"))))
        assertEquals("10.0.0.5/8", LanNetworks.choose(listOf(ethernet("10.0.0.5/8"))))
        val two = listOf(wifi("192.168.1.30/24"), wifi("192.168.1.20/24"))
        assertEquals("192.168.1.20/24", LanNetworks.choose(two))
        assertEquals("192.168.1.20/24", LanNetworks.choose(two.reversed()))
    }

    @Test fun theRequestNamesTheNetworkOrStops() {
        val on = LanNetworks.request("192.168.1.20/24")
        assertEquals("lan", on.getString("command"))
        assertEquals("192.168.1.20/24", on.getString("interface"))
        val off = LanNetworks.request(null)
        assertEquals("lan", off.getString("command"))
        assertFalse(off.has("interface"))
    }

    private fun requests(sent: MutableList<String?>) =
        LanRequests { request: JSONObject -> sent.add(request.optString("interface").ifEmpty { null }) }

    @Test fun nothingIsSentWhileOff() {
        val sent = mutableListOf<String?>()
        val lan = requests(sent)
        lan.network("192.168.1.20/24")
        lan.network(null)
        lan.setEnabled(false)
        assertTrue(sent.isEmpty())
    }

    @Test fun eachChangeIsSentOnceAndAgainAfterEveryStart() {
        val sent = mutableListOf<String?>()
        val lan = requests(sent)
        lan.network("192.168.1.20/24")
        lan.setEnabled(true)
        lan.setEnabled(true)
        lan.network("192.168.1.20/24")
        lan.network("192.168.1.21/24")
        lan.network(null)
        lan.network(null)
        assertEquals(listOf("192.168.1.20/24", "192.168.1.21/24", null), sent)
        // The node stops and starts again (other settings): it begins without a network, so it is told again.
        sent.clear()
        lan.network("192.168.1.22/24")
        lan.setEnabled(false)
        lan.setEnabled(true)
        assertEquals(listOf("192.168.1.22/24", "192.168.1.22/24"), sent)
    }

    @Test fun aStartWithoutAWifiSendsNothing() {
        val sent = mutableListOf<String?>()
        val lan = requests(sent)
        lan.setEnabled(true)
        assertTrue(sent.isEmpty())
        lan.network("10.0.0.5/8")
        assertEquals(listOf<String?>("10.0.0.5/8"), sent)
    }
}
