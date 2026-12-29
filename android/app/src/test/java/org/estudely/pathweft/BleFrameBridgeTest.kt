package org.estudely.pathweft

import org.junit.Assert.*
import org.junit.Test
import java.io.IOException
import java.net.InetSocketAddress
import java.net.ServerSocket
import java.net.Socket
import java.net.SocketTimeoutException
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

class BleFrameBridgeTest {
    @Test fun closingOneChannelLeavesTheOtherFramePathWorking() {
        // Waits are 10 s, not 2 s: on a busy computer a bridge thread may not run at once
        // (E-114). The events waited for are the same.
        ServerSocket(0).use { node ->
            node.soTimeout = 10_000
            val resources = mutableListOf<java.io.Closeable>()
            val peers = mutableListOf<Socket>()
            val radios = mutableListOf<Socket>()
            val bridges = mutableListOf<BleFrameBridge>()
            val closed = List(2) { CountDownLatch(1) }
            try {
                repeat(2) { index ->
                    ServerSocket(0).use { server ->
                        val peer = Socket("127.0.0.1", server.localPort).apply { soTimeout = 10_000 }
                        resources.add(peer); peers.add(peer)
                        val radio = server.accept(); resources.add(radio); radios.add(radio)
                        val bridge = BleFrameBridge(radio.getInputStream(), radio.getOutputStream(), radio,
                            InetSocketAddress("127.0.0.1", node.localPort), {}, { closed[index].countDown() })
                        resources.add(bridge); bridges.add(bridge); bridge.start()
                    }
                }
                assertNotEquals(bridges[0].localPort, bridges[1].localPort)
                // Closing must cut off a caller already connected to the bridge. Checked on
                // that held caller and on the bridge's radio socket, never by connecting to
                // the bridge's old port again: the port is free the moment the bridge closes
                // and another program may take it, so a successful connect there would prove
                // nothing about this bridge (E-114).
                val held = Socket("127.0.0.1", bridges[0].localPort).apply { soTimeout = 10_000 }
                try {
                    bridges[0].close()
                    assertTrue(closed[0].await(10, TimeUnit.SECONDS))
                    assertTrue("closing a bridge closes its radio", radios[0].isClosed)
                    val cutOff = try {
                        held.getInputStream().read() == -1
                    } catch (failure: SocketTimeoutException) {
                        false
                    } catch (failure: IOException) {
                        true // Reset when the listener closes over a caller not yet accepted.
                    }
                    assertTrue("closing a bridge cuts off its loopback caller", cutOff)
                } finally { held.close() }
                val body = ByteArray(BleFrames.MAX_BYTES) { (it % 251).toByte() }
                Socket("127.0.0.1", bridges[1].localPort).use { BleFrames.write(it.getOutputStream(), body) }
                assertArrayEquals(body, BleFrames.read(peers[1].getInputStream()))
                BleFrames.write(peers[1].getOutputStream(), "second channel survives".toByteArray())
                node.accept().use { delivered ->
                    delivered.soTimeout = 10_000
                    assertEquals("second channel survives", String(BleFrames.read(delivered.getInputStream())!!))
                }
                assertEquals(1L, closed[1].count)
                bridges[1].close()
                assertTrue(closed[1].await(10, TimeUnit.SECONDS))
                assertTrue("closing the second bridge closes its radio", radios[1].isClosed)
            } finally { resources.asReversed().forEach { runCatching { it.close() } } }
        }
    }

    @Test fun bothDirectionsAndRadioLossCloseTheNextHop() {
        ServerSocket(0).use { radioServer ->
            Socket("127.0.0.1", radioServer.localPort).use { peer ->
                radioServer.accept().use { radio ->
                    ServerSocket(0).use { node ->
                        node.soTimeout = 2000
                        peer.soTimeout = 2000
                        val closed = CountDownLatch(1)
                        val bridge = BleFrameBridge(radio.getInputStream(), radio.getOutputStream(), radio,
                            InetSocketAddress("127.0.0.1", node.localPort), {}, { closed.countDown() })
                        try {
                            bridge.start()
                            val body = ByteArray(BleFrames.MAX_BYTES) { (it % 256).toByte() }
                            Socket("127.0.0.1", bridge.localPort).use { BleFrames.write(it.getOutputStream(), body) }
                            assertArrayEquals(body, BleFrames.read(peer.getInputStream()))
                            BleFrames.write(peer.getOutputStream(), "from radio".toByteArray())
                            node.accept().use { delivered ->
                                delivered.soTimeout = 2000
                                assertEquals("from radio", String(BleFrames.read(delivered.getInputStream())!!))
                            }
                            peer.close()
                            assertTrue("radio EOF closes bridge", closed.await(2, TimeUnit.SECONDS))
                            // On the bridge's own radio socket, not the bridge's freed port:
                            // another program may take that port at once (E-114).
                            assertTrue("radio loss closes the bridge radio", radio.isClosed)
                        } finally { bridge.close() }
                    }
                }
            }
        }
    }
    @Test fun explicitStopClosesIdleConnectionsAndRadio() {
        ServerSocket(0).use { server ->
            Socket("127.0.0.1", server.localPort).use { peer ->
                server.accept().use { radio ->
                    val stopped = CountDownLatch(1)
                    val bridge = BleFrameBridge(radio.getInputStream(), radio.getOutputStream(), radio,
                        InetSocketAddress("127.0.0.1", 1), {}, { stopped.countDown() })
                    bridge.start()
                    Socket("127.0.0.1", bridge.localPort).use { stalled ->
                        stalled.soTimeout = 2000
                        bridge.close()
                        assertTrue(stopped.await(2, TimeUnit.SECONDS))
                        assertTrue(radio.isClosed)
                        assertEquals(-1, stalled.getInputStream().read())
                        bridge.close() // Idempotent cleanup.
                    }
                }
            }
        }
    }

    /**
     * S-8 regression (Android review 23 Nov 2026, finding A-2). Any app on the phone with the INTERNET permission can
     * connect to the legacy bridge's loopback port. Before the fix, two connections that announce a full-size frame and
     * then send one byte a second never hit the 2 s per-read timeout, so they held both reader threads for good; four
     * more filled the reader queue, and the node's own next frame was refused (failed 2 of 2). With the whole-frame
     * deadline, stalled connections are closed after 2 s and the node's frame gets through. An app that keeps
     * reconnecting can still compete for the readers; Phase 5 (D-4) removes this port.
     */
    @Test fun aStallingLocalAppCannotBlockTheNodesBluetoothSends() {
        ServerSocket(0).use { radioServer ->
            Socket("127.0.0.1", radioServer.localPort).use { peer ->
                radioServer.accept().use { radio ->
                    ServerSocket(0).use { node ->
                        peer.soTimeout = 6000
                        val bridge = BleFrameBridge(radio.getInputStream(), radio.getOutputStream(), radio,
                            InetSocketAddress("127.0.0.1", node.localPort), {}, {})
                        val stalls = mutableListOf<Socket>()
                        val stop = java.util.concurrent.atomic.AtomicBoolean(false)
                        try {
                            bridge.start()
                            repeat(6) {
                                stalls.add(Socket("127.0.0.1", bridge.localPort).apply {
                                    // A full-size length header, then the body one byte at a time.
                                    getOutputStream().apply { write(byteArrayOf(0, 0, 0x80.toByte(), 0)); flush() }
                                })
                            }
                            val trickle = kotlin.concurrent.thread(isDaemon = true) {
                                while (!stop.get()) {
                                    stalls.forEach { runCatching { it.getOutputStream().apply { write(0); flush() } } }
                                    Thread.sleep(1000)
                                }
                            }
                            Thread.sleep(2500) // Past the 2 s per-read timeout: the stall is sustained.
                            // The node forwards a frame to the radio through the same loopback port.
                            runCatching {
                                Socket("127.0.0.1", bridge.localPort).use {
                                    BleFrames.write(it.getOutputStream(), "from the node".toByteArray())
                                }
                            }
                            val delivered = runCatching { BleFrames.read(peer.getInputStream()) }.getOrNull()
                            stop.set(true); trickle.join(2000)
                            assertEquals("from the node", delivered?.let { String(it) })
                        } finally {
                            stop.set(true)
                            stalls.forEach { runCatching { it.close() } }
                            bridge.close()
                        }
                    }
                }
            }
        }
    }
}
