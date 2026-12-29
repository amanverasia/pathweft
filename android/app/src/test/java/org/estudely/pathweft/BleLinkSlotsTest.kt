package org.estudely.pathweft

import org.junit.Assert.*
import org.junit.Test
import java.io.Closeable
import java.net.BindException
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.ServerSocket
import java.net.Socket
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

class BleLinkSlotsTest {
    // Waits are 10 s, not 2 s: on a busy computer a bridge thread may not run at once
    // (E-114). The events waited for are the same.
    @Test fun replacementUsesTheExistingRouteWhileTheOtherLinkStaysUsable() {
        val slots = BleLinkSlots(2)
        val first = slots.claim()!!
        val second = slots.claim()!!
        assertNotEquals(first.port, second.port)
        assertNull("two links exhaust capacity", slots.claim())
        ServerSocket(0, 4, InetAddress.getByName("127.0.0.1")).use { node ->
            node.soTimeout = 10_000
            val resources = mutableListOf<Closeable>()
            fun open(lease: BleLinkSlots.Lease, closed: CountDownLatch): Triple<BleFrameBridge, Socket, Socket> {
                // A lease port is free only while no bridge holds it, and another program on
                // this computer may take it for a moment (E-114). Retry the bind for a while
                // instead of failing on a stranger; the bridge must still end up on the lease
                // port, as asserted below.
                val until = System.nanoTime() + TimeUnit.SECONDS.toNanos(10)
                while (true) {
                    try {
                        return ServerSocket(0, 4, InetAddress.getByName("127.0.0.1")).use { server ->
                            val peer = Socket("127.0.0.1", server.localPort).apply { soTimeout = 10_000 }
                            resources.add(peer)
                            val radio = server.accept(); resources.add(radio)
                            val bridge = BleFrameBridge(radio.getInputStream(), radio.getOutputStream(), radio,
                                InetSocketAddress("127.0.0.1", node.localPort), {},
                                { slots.release(lease); closed.countDown() }, bindPort = lease.port)
                            resources.add(bridge)
                            assertEquals(lease.port, bridge.localPort)
                            bridge.start()
                            Triple(bridge, peer, radio)
                        }
                    } catch (failure: BindException) {
                        if (System.nanoTime() >= until) throw failure
                        Thread.sleep(50)
                    }
                }
            }
            fun send(port: Int, body: ByteArray, peer: Socket) {
                Socket("127.0.0.1", port).use { BleFrames.write(it.getOutputStream(), body) }
                assertArrayEquals(body, BleFrames.read(peer.getInputStream()))
            }
            try {
                val firstClosed = CountDownLatch(1)
                val (original, oldPeer, originalRadio) = open(first, firstClosed)
                val secondClosed = CountDownLatch(1)
                val (other, otherPeer, otherRadio) = open(second, secondClosed)
                val routePort = original.localPort
                val body = ByteArray(BleFrames.MAX_BYTES) { (it % 251).toByte() }
                send(routePort, body, oldPeer)

                oldPeer.close() // Radio loss frees only this slot and closes its next hop.
                assertTrue(firstClosed.await(10, TimeUnit.SECONDS))
                // On the bridge's own radio socket, not the freed route port: another
                // program may take that port at once, so connecting to it would prove
                // nothing about this bridge (E-114).
                assertTrue("radio loss closes only this bridge's radio", originalRadio.isClosed)
                send(second.port, body, otherPeer)
                assertEquals(second.port, other.localPort)
                assertEquals(1L, secondClosed.count)

                val replacement = slots.claim()!!
                assertEquals(routePort, replacement.port)
                slots.release(first) // Simulate a delayed callback from the old connection.
                assertNull("old release cannot free the new lease", slots.claim())
                val replacementClosed = CountDownLatch(1)
                val (reconnected, newPeer, replacementRadio) = open(replacement, replacementClosed)
                send(routePort, body, newPeer) // The caller keeps the original route address.
                BleFrames.write(newPeer.getOutputStream(), body)
                node.accept().use { delivered ->
                    delivered.soTimeout = 10_000
                    assertArrayEquals(body, BleFrames.read(delivered.getInputStream()))
                }
                send(second.port, "other link still active".toByteArray(), otherPeer)
                reconnected.close()
                assertTrue(replacementClosed.await(10, TimeUnit.SECONDS))
                assertTrue("closing the replacement closes its radio", replacementRadio.isClosed)
                send(second.port, body, otherPeer)
                assertEquals(1L, secondClosed.count)
                assertFalse("the other link's radio stays open", otherRadio.isClosed)
            } finally { resources.asReversed().forEach { runCatching { it.close() } } }
        }
    }

    @Test fun everyLinkGetsItsOwnName() {
        val slots = BleLinkSlots(BleLinkSlots.MAX_CAPACITY)
        val leases = List(BleLinkSlots.MAX_CAPACITY) { slots.claim()!! }
        assertEquals(BleLinkSlots.MAX_CAPACITY, leases.map { it.port }.toSet().size)
        assertNull("the slots are used up", slots.claim())
        assertTrue(slots.release(leases[2]))
        assertEquals("a freed slot keeps its address", leases[2].port, slots.claim()!!.port)
    }

    @Test fun capacityMustFitTheNode() {
        assertEquals(16, BleLinkSlots.MAX_CAPACITY)
        assertNotNull(BleLinkSlots(1).claim())
        assertThrows(IllegalArgumentException::class.java) { BleLinkSlots(0) }
        assertThrows(IllegalArgumentException::class.java) { BleLinkSlots(17) }
    }
}
