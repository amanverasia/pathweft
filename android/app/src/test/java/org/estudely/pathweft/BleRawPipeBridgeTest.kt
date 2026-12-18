package org.estudely.pathweft

import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test
import java.io.Closeable
import java.io.DataInputStream
import java.io.DataOutputStream
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import java.net.InetAddress
import java.net.ServerSocket
import java.net.Socket
import java.net.SocketTimeoutException
import java.util.Optional
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.CountDownLatch
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean

class BleRawPipeBridgeTest {
    private fun socketPipe(socket: Socket): RawPipeStream = object : RawPipeStream {
        override val inputStream: InputStream = socket.getInputStream()
        override val outputStream: OutputStream = socket.getOutputStream()
        override fun shutdownOutput() {
            runCatching { socket.shutdownOutput() }
        }
        override fun close() {
            runCatching { socket.close() }
        }
    }

    private fun readAttachJson(input: InputStream): JSONObject {
        val data = DataInputStream(input)
        val len = data.readInt()
        assertTrue(len in 1..BleRawPipeBridge.MAX_ATTACH_HEADER_BYTES)
        val body = ByteArray(len)
        data.readFully(body)
        return JSONObject(String(body, Charsets.UTF_8))
    }

    private fun readExact(input: InputStream, count: Int): ByteArray {
        val buf = ByteArray(count)
        DataInputStream(input).readFully(buf)
        return buf
    }

    private fun samplePeerHex(): String = "1".repeat(64) + "a".repeat(64)

    @Test
    fun attachHeaderFormatAndValidation() {
        val anon = BleRawPipeBridge.encodeAttachHeader("initiator", "ble-0")
        val anonLen = ((anon[0].toInt() and 0xff) shl 24) or
            ((anon[1].toInt() and 0xff) shl 16) or
            ((anon[2].toInt() and 0xff) shl 8) or
            (anon[3].toInt() and 0xff)
        assertEquals(anon.size - 4, anonLen)
        val anonJson = JSONObject(String(anon, 4, anonLen, Charsets.UTF_8))
        assertEquals(4, anonJson.length())
        assertEquals(1, anonJson.getInt("adapter"))
        assertEquals("initiator", anonJson.getString("role"))
        assertEquals("ble", anonJson.getString("kind"))
        assertEquals("ble-0", anonJson.getString("slot"))
        assertFalse(anonJson.has("expected_peer"))

        val peer = samplePeerHex()
        val pinned = BleRawPipeBridge.encodeAttachHeader("responder", "127.0.0.1:47101", peer)
        val pinnedJson = JSONObject(String(pinned, 4, pinned.size - 4, Charsets.UTF_8))
        assertEquals(5, pinnedJson.length())
        assertEquals("responder", pinnedJson.getString("role"))
        assertEquals("127.0.0.1:47101", pinnedJson.getString("slot"))
        assertEquals(peer, pinnedJson.getString("expected_peer"))

        val directWifi = BleRawPipeBridge.encodeAttachHeader("initiator", "aware:1", kind = "direct_wifi")
        val directWifiJson = JSONObject(String(directWifi, 4, directWifi.size - 4, Charsets.UTF_8))
        assertEquals("direct_wifi", directWifiJson.getString("kind"))
        assertEquals("aware:1", directWifiJson.getString("slot"))
        assertFalse(directWifiJson.has("transport"))

        val aware = BleRawPipeBridge.encodeAttachHeader("initiator", "aware:1", kind = "direct_wifi", transport = "wifi_aware")
        val awareJson = JSONObject(String(aware, 4, aware.size - 4, Charsets.UTF_8))
        assertEquals("direct_wifi", awareJson.getString("kind"))
        assertEquals("wifi_aware", awareJson.getString("transport"))

        val p2p = BleRawPipeBridge.encodeAttachHeader("responder", "p2p:1", kind = "direct_wifi", transport = "wifi_direct")
        val p2pJson = JSONObject(String(p2p, 4, p2p.size - 4, Charsets.UTF_8))
        assertEquals("direct_wifi", p2pJson.getString("kind"))
        assertEquals("wifi_direct", p2pJson.getString("transport"))

        assertThrows(IllegalArgumentException::class.java) {
            BleRawPipeBridge.encodeAttachHeader("initiator", "ble-0", kind = "ble", transport = "wifi_aware")
        }
        assertThrows(IllegalArgumentException::class.java) {
            BleRawPipeBridge.encodeAttachHeader("initiator", "aware:1", kind = "direct_wifi", transport = "lan")
        }

        assertThrows(IllegalArgumentException::class.java) {
            BleRawPipeBridge.encodeAttachHeader("initiator", "aware:1", kind = "lan")
        }
        assertThrows(IllegalArgumentException::class.java) {
            BleRawPipeBridge.encodeAttachHeader("invalid", "ble-0")
        }
        for (badSlot in listOf("", "ble 0", "ble\t0", "a".repeat(65), "é")) {
            assertThrows(IllegalArgumentException::class.java) {
                BleRawPipeBridge.encodeAttachHeader("responder", badSlot)
            }
        }
        for (badPeer in listOf(
            "abcd",
            samplePeerHex().uppercase(),
            "a".repeat(127) + "z",
            "0".repeat(64) + "a".repeat(64),
            "a".repeat(64) + "0".repeat(64),
        )) {
            assertThrows(IllegalArgumentException::class.java) {
                BleRawPipeBridge.encodeAttachHeader("responder", "ble-0", badPeer)
            }
        }
    }

    @Test
    fun streamsUnframedBytesBothDirectionsAndRadioEofClosesLocalPipe() {
        ServerSocket(0, 4, InetAddress.getByName("127.0.0.1")).use { radioServer ->
            ServerSocket(0, 4, InetAddress.getByName("127.0.0.1")).use { nodeServer ->
                Socket("127.0.0.1", radioServer.localPort).use { peer ->
                    val radio = radioServer.accept()
                    nodeServer.soTimeout = 4000
                    peer.soTimeout = 4000
                    val events = CopyOnWriteArrayList<String>()
                    val closed = CountDownLatch(1)
                    val bridge = BleRawPipeBridge(
                        radio.getInputStream(),
                        radio.getOutputStream(),
                        radio,
                        { socketPipe(Socket("127.0.0.1", nodeServer.localPort).apply { soTimeout = 0 }) },
                        slot = "127.0.0.1:47101",
                        role = "responder",
                        expectedPeer = samplePeerHex(),
                        event = { events.add(it) },
                        closed = { closed.countDown() },
                    )
                    bridge.start()
                    try {
                        nodeServer.accept().use { localConn ->
                            localConn.soTimeout = 4000
                            val hdr = readAttachJson(localConn.getInputStream())
                            assertEquals(1, hdr.getInt("adapter"))
                            assertEquals("responder", hdr.getString("role"))
                            assertEquals("ble", hdr.getString("kind"))
                            assertEquals("127.0.0.1:47101", hdr.getString("slot"))
                            assertEquals(samplePeerHex(), hdr.getString("expected_peer"))

                            // Send unframed binary bytes (> 32 KiB, leading 0x01) both ways.
                            val bigOut = ByteArray(BleFrames.MAX_BYTES + 8192) { ((it + 1) % 251).toByte() }
                            bigOut[0] = 0x01
                            peer.getOutputStream().write(bigOut)
                            peer.getOutputStream().flush()
                            assertArrayEquals(bigOut, readExact(localConn.getInputStream(), bigOut.size))

                            val bigIn = ByteArray(BleFrames.MAX_BYTES + 4096) { ((it * 7) % 251).toByte() }
                            bigIn[0] = 0x01
                            localConn.getOutputStream().write(bigIn)
                            localConn.getOutputStream().flush()
                            assertArrayEquals(bigIn, readExact(peer.getInputStream(), bigIn.size))

                            peer.close()
                            assertTrue(closed.await(2, TimeUnit.SECONDS))
                            assertEquals(-1, localConn.getInputStream().read())
                            assertTrue("link_up" in events)
                        }
                    } finally {
                        bridge.close()
                    }
                }
            }
        }
    }

    @Test
    fun localNodeCloseTearsDownRadioPromptly() {
        ServerSocket(0, 4, InetAddress.getByName("127.0.0.1")).use { radioServer ->
            ServerSocket(0, 4, InetAddress.getByName("127.0.0.1")).use { nodeServer ->
                Socket("127.0.0.1", radioServer.localPort).use { peer ->
                    val radio = radioServer.accept()
                    peer.soTimeout = 2000
                    nodeServer.soTimeout = 2000
                    val closed = CountDownLatch(1)
                    val bridge = BleRawPipeBridge(
                        radio.getInputStream(),
                        radio.getOutputStream(),
                        radio,
                        { socketPipe(Socket("127.0.0.1", nodeServer.localPort)) },
                        slot = "ble-0",
                        event = {},
                        closed = { closed.countDown() },
                    )
                    bridge.start()
                    try {
                        nodeServer.accept().use { localConn ->
                            readAttachJson(localConn.getInputStream())
                        } // Dropped immediately by local node.
                        assertTrue(closed.await(2, TimeUnit.SECONDS))
                        val readEnd = try { peer.getInputStream().read() } catch (_: IOException) { -1 }
                        assertEquals(-1, readEnd)
                    } finally {
                        bridge.close()
                    }
                }
            }
        }
    }

    /** Runs one link that the node ends. Returns what the bridge asked the node then, if it did, and what `closed` got. */
    private fun endedLink(role: String, answer: (Socket) -> Unit): Pair<JSONObject?, String?> {
        ServerSocket(0, 4, InetAddress.getByName("127.0.0.1")).use { radioServer ->
            ServerSocket(0, 4, InetAddress.getByName("127.0.0.1")).use { nodeServer ->
                Socket("127.0.0.1", radioServer.localPort).use {
                    val radio = radioServer.accept()
                    nodeServer.soTimeout = 2000
                    val closed = LinkedBlockingQueue<Optional<String>>()
                    val bridge = BleRawPipeBridge(
                        radio.getInputStream(), radio.getOutputStream(), radio,
                        { socketPipe(Socket("127.0.0.1", nodeServer.localPort)) },
                        slot = "127.0.0.1:47102",
                        role = role,
                        event = {},
                        closed = { alsoOn -> closed.add(Optional.ofNullable(alsoOn)) },
                        localTimeoutMs = 500,
                    )
                    bridge.start()
                    nodeServer.accept().use { readAttachJson(it.getInputStream()) }
                    var asked: JSONObject? = null
                    if (role == "initiator") nodeServer.accept().use { question ->
                        asked = readAttachJson(question.getInputStream())
                        answer(question)
                        val result = closed.poll(2, TimeUnit.SECONDS)
                        assertNotNull("the bridge waits for an answer that does not come", result)
                        return asked to result!!.orElse(null)
                    }
                    val result = closed.poll(2, TimeUnit.SECONDS)
                    assertNotNull(result)
                    nodeServer.soTimeout = 200
                    assertThrows(SocketTimeoutException::class.java) { nodeServer.accept() }
                    return asked to result!!.orElse(null)
                }
            }
        }
    }

    private fun reply(socket: Socket, json: String) {
        val body = json.toByteArray(Charsets.UTF_8)
        DataOutputStream(socket.getOutputStream()).apply { writeInt(body.size); write(body); flush() }
    }

    /** E-40: only the node knows that a second link went to a neighbour that is still connected. */
    @Test
    fun aPhoneThatDialledAsksTheNodeAboutTheNeighbour() {
        val (asked, alsoOn) = endedLink("initiator") { reply(it, """{"also_on":"127.0.0.1:47101"}""") }
        assertEquals(2, asked!!.length())
        assertEquals(1, asked.getInt("adapter"))
        assertEquals("127.0.0.1:47102", asked.getString("ended"))
        assertEquals("127.0.0.1:47101", alsoOn)

        assertNull(endedLink("initiator") { reply(it, """{"also_on":null}""") }.second)
        // The phone that was dialled has nothing to remember, so it does not ask.
        assertEquals(null to null, endedLink("responder") { throw AssertionError("asked") })
    }

    /** An older node closes the connection, and a node that hangs never answers. The link must end anyway. */
    @Test
    fun aLinkEndsAlsoWhenTheNodeGivesNoAnswer() {
        assertNull(endedLink("initiator") { it.close() }.second)
        assertNull(endedLink("initiator") { }.second)
        assertNull(endedLink("initiator") { reply(it, "nonsense") }.second)
        assertNull(endedLink("initiator") { DataOutputStream(it.getOutputStream()).writeInt(Int.MAX_VALUE) }.second)
    }

    @Test
    fun connectFailureClosesRadioAndCallsClosed() {
        ServerSocket(0, 4, InetAddress.getByName("127.0.0.1")).use { radioServer ->
            Socket("127.0.0.1", radioServer.localPort).use { peer ->
                val radio = radioServer.accept()
                peer.soTimeout = 2000
                val events = CopyOnWriteArrayList<String>()
                val closed = CountDownLatch(1)
                val bridge = BleRawPipeBridge(
                    radio.getInputStream(),
                    radio.getOutputStream(),
                    radio,
                    { throw IOException("no adapter socket") },
                    slot = "ble-0",
                    event = { events.add(it) },
                    closed = { closed.countDown() },
                )
                bridge.start()
                assertTrue(closed.await(2, TimeUnit.SECONDS))
                assertTrue("attach_failed" in events)
                assertTrue(radio.isClosed)
                val readEnd = try { peer.getInputStream().read() } catch (_: IOException) { -1 }
                assertEquals(-1, readEnd)
            }
        }
    }

    @Test
    fun stalledRadioWriteTriggersWatchdogAndClosesBothSides() {
        ServerSocket(0, 4, InetAddress.getByName("127.0.0.1")).use { nodeServer ->
            nodeServer.soTimeout = 2000
            val radioClosed = AtomicBoolean(false)
            val writeBlocked = CountDownLatch(1)
            val unblockWrite = CountDownLatch(1)
            val stalledRadioOut = object : OutputStream() {
                override fun write(b: Int) {
                    write(byteArrayOf(b.toByte()), 0, 1)
                }
                override fun write(b: ByteArray, off: Int, len: Int) {
                    writeBlocked.countDown()
                    unblockWrite.await(5, TimeUnit.SECONDS)
                    throw IOException("radio stalled/closed")
                }
            }
            val blockingRadioIn = object : InputStream() {
                override fun read(): Int {
                    unblockWrite.await(5, TimeUnit.SECONDS)
                    return -1
                }
                override fun read(b: ByteArray, off: Int, len: Int): Int {
                    unblockWrite.await(5, TimeUnit.SECONDS)
                    return -1
                }
            }
            val radioResource = Closeable {
                radioClosed.set(true)
                unblockWrite.countDown()
            }
            val closed = CountDownLatch(1)
            val bridge = BleRawPipeBridge(
                blockingRadioIn,
                stalledRadioOut,
                radioResource,
                { socketPipe(Socket("127.0.0.1", nodeServer.localPort)) },
                slot = "ble-stall",
                event = {},
                closed = { closed.countDown() },
                localTimeoutMs = 1000L,
                radioWriteTimeoutMs = 250L,
            )
            bridge.start()
            nodeServer.accept().use { localConn ->
                localConn.soTimeout = 2000
                readAttachJson(localConn.getInputStream())
                localConn.getOutputStream().write("trigger-stall".toByteArray())
                localConn.getOutputStream().flush()
                assertTrue(writeBlocked.await(2, TimeUnit.SECONDS))
                assertTrue("watchdog closed stalled bridge", closed.await(2, TimeUnit.SECONDS))
                assertTrue(radioClosed.get())
                val readEnd = try { localConn.getInputStream().read() } catch (_: IOException) { -1 }
                assertEquals(-1, readEnd)
            }
        }
    }

    @Test
    fun closingOneRawPipeSlotLeavesSecondSlotWorking() {
        val slots = BleLinkSlots(2)
        val first = slots.claim()!!
        val second = slots.claim()!!
        ServerSocket(0, 4, InetAddress.getByName("127.0.0.1")).use { nodeServer ->
            nodeServer.soTimeout = 3000
            val resources = mutableListOf<Closeable>()
            val bridges = mutableListOf<BleRawPipeBridge>()
            val peers = mutableListOf<Socket>()
            val localConns = mutableListOf<Socket>()
            val closed = List(2) { CountDownLatch(1) }
            try {
                for ((index, lease) in listOf(first, second).withIndex()) {
                    ServerSocket(0, 4, InetAddress.getByName("127.0.0.1")).use { radioServer ->
                        val peer = Socket("127.0.0.1", radioServer.localPort).apply { soTimeout = 3000 }
                        resources.add(peer); peers.add(peer)
                        val radio = radioServer.accept(); resources.add(radio)
                        val bridge = BleRawPipeBridge(
                            radio.getInputStream(),
                            radio.getOutputStream(),
                            radio,
                            { socketPipe(Socket("127.0.0.1", nodeServer.localPort)) },
                            slot = "127.0.0.1:${lease.port}",
                            event = {},
                            closed = {
                                slots.release(lease)
                                closed[index].countDown()
                            },
                        )
                        resources.add(bridge); bridges.add(bridge)
                        bridge.start()
                        val accepted = nodeServer.accept().apply { soTimeout = 3000 }
                        resources.add(accepted); localConns.add(accepted)
                        val hdr = readAttachJson(accepted.getInputStream())
                        assertEquals("127.0.0.1:${lease.port}", hdr.getString("slot"))
                    }
                }

                bridges[0].close()
                assertTrue(closed[0].await(2, TimeUnit.SECONDS))
                val replacement = slots.claim()!!
                assertEquals(first.port, replacement.port)
                slots.release(replacement)

                val outBytes = byteArrayOf(0x01, 0x11, 0x22, 0x33)
                peers[1].getOutputStream().write(outBytes)
                peers[1].getOutputStream().flush()
                assertArrayEquals(outBytes, readExact(localConns[1].getInputStream(), outBytes.size))

                val inBytes = "second-slot-live".toByteArray()
                localConns[1].getOutputStream().write(inBytes)
                localConns[1].getOutputStream().flush()
                assertArrayEquals(inBytes, readExact(peers[1].getInputStream(), inBytes.size))

                assertEquals(1L, closed[1].count)
                bridges[1].close()
                assertTrue(closed[1].await(2, TimeUnit.SECONDS))
            } finally {
                resources.asReversed().forEach { runCatching { it.close() } }
            }
        }
    }
}
