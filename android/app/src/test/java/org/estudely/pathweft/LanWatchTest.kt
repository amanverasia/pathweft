package org.estudely.pathweft

import android.net.NetworkCapabilities
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class LanWatchTest {
    @Test fun joinUnlockPeriodicAndStop() {
        val tasks = mutableMapOf<Runnable, Long>()
        var held = false
        val windows = LanWindows({ 42_000L }, { task, delay -> tasks[task] = delay },
            { tasks.remove(it) }, { held = it })
        fun runAfter(delay: Long) = tasks.keys.single { tasks[it] == delay }.also { tasks.remove(it) }.run()
        windows.open()
        assertEquals(false, held)
        windows.network(true)
        assertEquals(true, held)
        runAfter(30_000)
        assertEquals(false, held)
        windows.open()
        assertEquals(true, held)
        runAfter(30_000)
        runAfter(138_000)
        assertEquals(true, held)
        windows.network(false)
        assertEquals(false, held)
        assertEquals(0, tasks.size)
    }

    @Test fun vpnCapabilitiesExcludeNetworksEvenWhenTheyReportWifi() {
        val network = LanNetworks.Seen(addresses = listOf(LanNetworks.Address(listOf(192, 168, 1, 20), 24)))
        fun chosen(vararg transports: Int, notVpn: Boolean): String? = LanNetworks.choose(listOf(
            network.withAndroidCapabilities(
                hasTransport = { it in transports },
                hasCapability = { it == NetworkCapabilities.NET_CAPABILITY_NOT_VPN && notVpn },
            ),
        ))

        val wifi = NetworkCapabilities.TRANSPORT_WIFI
        assertEquals("192.168.1.20/24", chosen(wifi, notVpn = true))
        assertEquals("192.168.1.20/24", chosen(NetworkCapabilities.TRANSPORT_ETHERNET, notVpn = true))
        assertNull(chosen(wifi, NetworkCapabilities.TRANSPORT_VPN, notVpn = true))
        assertNull(chosen(wifi, notVpn = false))
        assertNull(chosen(NetworkCapabilities.TRANSPORT_CELLULAR, notVpn = true))
    }

    @Test fun theLockIsAcquiredAndReleasedOncePerNamedPeriod() {
        val calls = mutableListOf<String>()
        var held = false
        val lock = LanMulticastLock(
            isHeld = { held },
            acquire = {
                held = true
                calls.add("acquire")
            },
            release = {
                held = false
                calls.add("release")
            },
        )

        listOf(false, true, true, false, false, true, false).forEach(lock::update)
        assertEquals(listOf("acquire", "release", "acquire", "release"), calls)
    }
}
