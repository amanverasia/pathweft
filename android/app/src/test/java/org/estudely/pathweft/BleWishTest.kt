package org.estudely.pathweft

import org.junit.Assert.*
import org.junit.Test

/** E-52: Pathweft goes on listening after Bluetooth was switched off and on, or after the network started again. */
class BleWishTest {
    private val phone = BleStart(BleLinkMode.Protected("/adapter.sock"), central = true)
    private val other = BleStart(BleLinkMode.Legacy(4000), central = false)
    private val started = ArrayList<BleStart>()
    private var listening = false
    private var problem: Exception? = null
    private val wish = BleWish({ problem?.let { throw it }; started.add(it); listening = true }, { listening = false }) { listening }

    @Test fun bluetoothOffAndOnStartsTheSameWayAgain() {
        wish.begin(phone)
        assertEquals(BleWish.OFF, wish.switchedOff()) // Android reports "turning off" and then "off".
        assertFalse(listening)
        assertEquals(BleWish.OFF, wish.switchedOff())
        assertNull(wish.resume())
        assertTrue(listening)
        assertEquals(listOf(phone, phone), started)
        assertNull("already listening", wish.resume())
        assertEquals(2, started.size)
    }

    @Test fun stoppedBluetoothStaysStopped() {
        assertNull("never started", wish.switchedOff())
        assertNull(wish.resume())
        wish.begin(phone)
        wish.end()
        assertFalse(listening)
        assertNull(wish.switchedOff())
        assertNull(wish.resume())
        assertEquals(1, started.size)
    }

    @Test fun aFirstStartThatFailsIsNotRemembered() {
        problem = BluetoothOff()
        assertThrows(BluetoothOff::class.java) { wish.begin(phone) }
        problem = null
        assertNull(wish.wanted)
        assertNull(wish.resume())
        assertTrue(started.isEmpty())
    }

    @Test fun aProblemIsShownAndTheNextSwitchTriesAgain() {
        wish.begin(phone)
        wish.switchedOff()
        problem = IllegalStateException("Allow Nearby devices for Bluetooth first")
        assertEquals("Allow Nearby devices for Bluetooth first", wish.resume())
        assertThrows(IllegalStateException::class.java) { wish.begin(phone) }
        problem = null
        assertNull(wish.resume())
        assertTrue(listening)
    }

    @Test fun aRestartedNetworkUsesItsNewSettingsAlsoLater() {
        wish.begin(phone)
        wish.end()
        problem = BluetoothOff()
        assertEquals(BleWish.OFF, wish.renew(other))
        problem = null
        assertNull(wish.resume())
        assertEquals(listOf(phone, other), started)
    }
}
