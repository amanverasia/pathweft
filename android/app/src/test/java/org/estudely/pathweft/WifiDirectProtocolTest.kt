package org.estudely.pathweft

import org.estudely.pathweft.WifiDirectProtocol.Ad
import org.estudely.pathweft.WifiDirectProtocol.Role
import org.estudely.pathweft.WifiDirectProtocol.Session
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.net.Inet4Address
import java.net.Inet6Address
import java.net.InetAddress
import java.net.ServerSocket
import java.net.Socket
import java.security.SecureRandom

class WifiDirectProtocolTest {
    private val sampleSession = Session(
        nonce = "0123456789abcdef",
        networkName = "DIRECT-ab-CdEf012345",
        passphrase = "SecretPass123456",
        port = 51234,
    )

    @Test fun newSessionFormatsAndNeverLeaksPassphraseInToString() {
        val rng = SecureRandom()
        val a = WifiDirectProtocol.newSession(rng)
        val b = WifiDirectProtocol.newSession(rng)
        assertNotEquals(a, b)
        assertTrue(WifiDirectProtocol.isNonce(a.nonce))
        assertTrue(WifiDirectProtocol.isNetworkName(a.networkName))
        assertTrue(WifiDirectProtocol.isPassphrase(a.passphrase))
        assertTrue(a.port in WifiDirectProtocol.MIN_PORT..WifiDirectProtocol.MAX_PORT)
        assertFalse(a.toString().contains(a.passphrase))
        assertFalse(a.toString().contains(a.networkName))
        assertTrue(a.toString().contains(a.nonce))
    }

    @Test fun encodeDecodeAdRoundTripsAndRejectsMalformedRecords() {
        val hosts = listOf(WifiDirectProtocol.prefix("fedcba9876543210"), WifiDirectProtocol.prefix("1111222233334444"))
        val ad = Ad(sampleSession, Role.LOOKING, aware = true, lan = false, hosting = hosts)
        val encoded = WifiDirectProtocol.encode(ad)
        assertEquals("1", encoded["v"])
        assertEquals("1", encoded["a"])
        assertEquals("0", encoded["l"])
        assertEquals("i", encoded["r"])
        assertEquals(ad, WifiDirectProtocol.decode(encoded))
        assertTrue(ad.hosts("fedcba9876543210"))
        assertFalse(ad.hosts("aaaabbbbccccdddd"))
        assertFalse(ad.hosts("not-a-nonce"))

        val ownerAd = Ad(sampleSession, Role.OWNER_OPEN, aware = false, lan = true)
        val encodedOwner = WifiDirectProtocol.encode(ownerAd)
        assertFalse(encodedOwner.containsKey("h"))
        assertEquals(ownerAd, WifiDirectProtocol.decode(encodedOwner))

        assertNull(WifiDirectProtocol.decode(null))
        assertNull(WifiDirectProtocol.decode(encoded.toMutableMap().apply { put("v", "2") }))
        assertNull(WifiDirectProtocol.decode(encoded.toMutableMap().apply { remove("n") }))
        assertNull(WifiDirectProtocol.decode(encoded.toMutableMap().apply { put("n", "0123456789ABCDEF") }))
        assertNull(WifiDirectProtocol.decode(encoded.toMutableMap().apply { put("r", "x") }))
        assertNull(WifiDirectProtocol.decode(encoded.toMutableMap().apply { put("a", "2") }))
        assertNull(WifiDirectProtocol.decode(encoded.toMutableMap().apply { put("l", "yes") }))
        assertNull(WifiDirectProtocol.decode(encoded.toMutableMap().apply { put("s", "OTHER-ab-CdEf012345") }))
        assertNull(WifiDirectProtocol.decode(encoded.toMutableMap().apply { put("s", "DIRECT-ab-short") }))
        assertNull(WifiDirectProtocol.decode(encoded.toMutableMap().apply { put("k", "tooShort") }))
        assertNull(WifiDirectProtocol.decode(encoded.toMutableMap().apply { put("k", "Bad!Char12345678") }))
        assertNull(WifiDirectProtocol.decode(encoded.toMutableMap().apply { put("p", "49151") }))
        assertNull(WifiDirectProtocol.decode(encoded.toMutableMap().apply { put("p", "65536") }))
        assertNull(WifiDirectProtocol.decode(encoded.toMutableMap().apply { put("h", "deadbeef,cafebabe,12345678,99990000") }))
        assertNull(WifiDirectProtocol.decode(encoded.toMutableMap().apply { put("h", "bad") }))
        assertNull(WifiDirectProtocol.decode(encoded.toMutableMap().apply {
            for (idx in 0..16) put("extra$idx", "x")
        }))
        assertNull(WifiDirectProtocol.decode(encoded.toMutableMap().apply {
            put("big", "a".repeat(65))
        }))
    }

    @Test fun isOurRecordMatchesExactInstanceAndServiceIgnoringCaseAndDotLocal() {
        assertTrue(WifiDirectProtocol.isOurRecord("pathweft._pathweft._tcp.local."))
        assertTrue(WifiDirectProtocol.isOurRecord("PATHWEFT._PATHWEFT._TCP.local"))
        assertTrue(WifiDirectProtocol.isOurRecord("pathweft._pathweft._tcp"))
        assertFalse(WifiDirectProtocol.isOurRecord("other._pathweft._tcp.local."))
        assertFalse(WifiDirectProtocol.isOurRecord("pathweft._other._tcp.local."))
        assertFalse(WifiDirectProtocol.isOurRecord(null))
    }

    @Test fun preambleEncodeDecodeAndLoopbackReadWork() {
        val client = "0123456789abcdef"
        val owner = "fedcba9876543210"
        val wire = WifiDirectProtocol.encodePreamble(client, owner)
        assertEquals(WifiDirectProtocol.PREAMBLE_LEN, wire.size)
        val decoded = WifiDirectProtocol.decodePreamble(wire)
        assertNotNull(decoded)
        assertEquals(client, decoded!!.clientNonce)
        assertEquals(owner, decoded.ownerNonce)

        // Wrong magic, version, length, identical nonces all rejected.
        assertNull(WifiDirectProtocol.decodePreamble(wire.copyOf().apply { this[0] = 'X'.code.toByte() }))
        assertNull(WifiDirectProtocol.decodePreamble(wire.copyOf().apply { this[4] = 2 }))
        assertNull(WifiDirectProtocol.decodePreamble(wire.copyOf(wire.size - 1)))
        val sameNonceWire = wire.copyOf().apply { System.arraycopy(wire, 5, this, 5 + 8, 8) }
        assertNull(WifiDirectProtocol.decodePreamble(sameNonceWire))

        // Read over real loopback sockets, plus truncated socket rejection.
        ServerSocket(0, 4, InetAddress.getByName("127.0.0.1")).use { srv ->
            val accepted = mutableListOf<WifiDirectProtocol.Preamble?>()
            val reader = Thread {
                repeat(2) {
                    srv.accept().use { sock ->
                        accepted.add(WifiDirectTransport.readPreamble(sock))
                    }
                }
            }
            reader.start()
            Socket("127.0.0.1", srv.localPort).use { c1 ->
                c1.getOutputStream().write(wire)
                c1.getOutputStream().flush()
            }
            Socket("127.0.0.1", srv.localPort).use { c2 ->
                c2.getOutputStream().write(wire, 0, 10)
                c2.getOutputStream().flush()
            }
            reader.join(5_000)
            assertEquals(2, accepted.size)
            assertEquals(decoded, accepted[0])
            assertNull(accepted[1])
        }
    }

    @Test fun subnetAndInterfaceHelpersEnforceGroupIsolation() {
        val owner = InetAddress.getByName("192.168.49.1") as Inet4Address
        val peer = InetAddress.getByName("192.168.49.42")
        val net = InetAddress.getByName("192.168.49.0")
        val bcast = InetAddress.getByName("192.168.49.255")
        val otherLan = InetAddress.getByName("192.168.1.42")
        val loopback = InetAddress.getByName("127.0.0.1")
        val v6 = InetAddress.getByName("::1") as Inet6Address

        assertTrue(WifiDirectTransport.isGroupPeer(peer, owner, 24))
        assertFalse(WifiDirectTransport.isGroupPeer(owner, owner, 24))
        assertFalse(WifiDirectTransport.isGroupPeer(net, owner, 24))
        assertFalse(WifiDirectTransport.isGroupPeer(bcast, owner, 24))
        assertFalse(WifiDirectTransport.isGroupPeer(otherLan, owner, 24))
        assertFalse(WifiDirectTransport.isGroupPeer(loopback, owner, 24))
        assertFalse(WifiDirectTransport.isGroupPeer(v6, owner, 24))
        assertFalse(WifiDirectTransport.isGroupPeer(null, owner, 24))

        assertTrue(WifiDirectTransport.onGroupInterface("p2p-wlan0-0", "p2p-wlan0-0"))
        assertFalse(WifiDirectTransport.onGroupInterface("wlan0", "p2p-wlan0-0"))
        assertFalse(WifiDirectTransport.onGroupInterface("p2p-wlan0-0", ""))
        assertFalse(WifiDirectTransport.onGroupInterface("p2p-wlan0-0", null))
        assertFalse(WifiDirectTransport.onGroupInterface(null, "p2p-wlan0-0"))
    }

    @Test fun slowDripPreambleFailsWithinSingleMonotonicDeadline() {
        ServerSocket(0, 2, InetAddress.getByName("127.0.0.1")).use { srv ->
            val result = arrayOfNulls<WifiDirectProtocol.Preamble>(1)
            val elapsed = LongArray(1)
            val reader = Thread {
                srv.accept().use { sock ->
                    val start = System.nanoTime()
                    result[0] = WifiDirectTransport.readPreamble(sock, timeoutMs = 250)
                    elapsed[0] = (System.nanoTime() - start) / 1_000_000L
                }
            }
            reader.start()
            Socket("127.0.0.1", srv.localPort).use { client ->
                val out = client.getOutputStream()
                val wire = WifiDirectProtocol.encodePreamble("0123456789abcdef", "fedcba9876543210")
                for (b in wire) {
                    runCatching {
                        out.write(b.toInt())
                        out.flush()
                        Thread.sleep(60)
                    }
                }
            }
            reader.join(3_000)
            assertNull(result[0])
            assertTrue("expected readPreamble to stop near 250 ms, took ${elapsed[0]} ms", elapsed[0] in 200L..1_500L)
        }
    }

    @Test fun groupClassificationSeparatesOwnedClientStaleAndForeignGroups() {
        assertEquals(
            WifiDirectTransport.GroupMatch.MATCHES_WANTED,
            WifiDirectTransport.classifyGroup(
                groupName = "DIRECT-ab-0123456789",
                isOwner = true,
                wantedName = "DIRECT-ab-0123456789",
                wantedOwner = true,
                confirmed = emptyList(),
                pendingOwnerCreates = emptyList(),
                storedOwnedName = "DIRECT-ab-0123456789",
            ),
        )
        assertEquals(
            WifiDirectTransport.GroupMatch.ROLE_MISMATCH_WANTED,
            WifiDirectTransport.classifyGroup(
                groupName = "DIRECT-ab-0123456789",
                isOwner = false,
                wantedName = "DIRECT-ab-0123456789",
                wantedOwner = true,
                confirmed = emptyList(),
                pendingOwnerCreates = emptyList(),
                storedOwnedName = "DIRECT-ab-0123456789",
            ),
        )
        // Confirmed client group matches STALE_OURS only for isOwner = false, never isOwner = true.
        assertEquals(
            WifiDirectTransport.GroupMatch.STALE_OURS,
            WifiDirectTransport.classifyGroup(
                groupName = "DIRECT-ab-0123456789",
                isOwner = false,
                wantedName = null,
                wantedOwner = null,
                confirmed = listOf("DIRECT-ab-0123456789" to false),
                pendingOwnerCreates = emptyList(),
                storedOwnedName = null,
            ),
        )
        assertEquals(
            WifiDirectTransport.GroupMatch.FOREIGN,
            WifiDirectTransport.classifyGroup(
                groupName = "DIRECT-ab-0123456789",
                isOwner = true,
                wantedName = null,
                wantedOwner = null,
                confirmed = listOf("DIRECT-ab-0123456789" to false),
                pendingOwnerCreates = emptyList(),
                storedOwnedName = null,
            ),
        )
        // Pending owner create matches STALE_OURS only for isOwner = true, never isOwner = false.
        assertEquals(
            WifiDirectTransport.GroupMatch.STALE_OURS,
            WifiDirectTransport.classifyGroup(
                groupName = "DIRECT-ab-0123456789",
                isOwner = true,
                wantedName = null,
                wantedOwner = null,
                confirmed = emptyList(),
                pendingOwnerCreates = listOf("DIRECT-ab-0123456789"),
                storedOwnedName = null,
            ),
        )
        assertEquals(
            WifiDirectTransport.GroupMatch.FOREIGN,
            WifiDirectTransport.classifyGroup(
                groupName = "DIRECT-ab-0123456789",
                isOwner = false,
                wantedName = null,
                wantedOwner = null,
                confirmed = emptyList(),
                pendingOwnerCreates = listOf("DIRECT-ab-0123456789"),
                storedOwnedName = "DIRECT-ab-0123456789",
            ),
        )
        // Unconfirmed client join name is never recorded as stale evidence; a leftover group with it is FOREIGN.
        assertEquals(
            WifiDirectTransport.GroupMatch.FOREIGN,
            WifiDirectTransport.classifyGroup(
                groupName = "DIRECT-peer-unconfirmed",
                isOwner = false,
                wantedName = null,
                wantedOwner = null,
                confirmed = emptyList(),
                pendingOwnerCreates = emptyList(),
                storedOwnedName = null,
            ),
        )
        // Persisted owner name only claims an owner group, never a client group.
        assertEquals(
            WifiDirectTransport.GroupMatch.STALE_OURS,
            WifiDirectTransport.classifyGroup(
                groupName = "DIRECT-ab-0123456789",
                isOwner = true,
                wantedName = null,
                wantedOwner = null,
                confirmed = emptyList(),
                pendingOwnerCreates = emptyList(),
                storedOwnedName = "DIRECT-ab-0123456789",
            ),
        )
        assertEquals(
            WifiDirectTransport.GroupMatch.FOREIGN,
            WifiDirectTransport.classifyGroup(
                groupName = "DIRECT-ab-0123456789",
                isOwner = false,
                wantedName = null,
                wantedOwner = null,
                confirmed = emptyList(),
                pendingOwnerCreates = emptyList(),
                storedOwnedName = "DIRECT-ab-0123456789",
            ),
        )
        // Active request replaced by Android Auto or another app is classified FOREIGN cleanly.
        assertEquals(
            WifiDirectTransport.GroupMatch.FOREIGN,
            WifiDirectTransport.classifyGroup(
                groupName = "DIRECT-AA-OtherApp",
                isOwner = true,
                wantedName = "DIRECT-ab-0123456789",
                wantedOwner = true,
                confirmed = emptyList(),
                pendingOwnerCreates = emptyList(),
                storedOwnedName = "DIRECT-ab-0123456789",
            ),
        )
    }

    @Test fun cleanupReconcilerBoundsRetriesAdvancesGenerationsAndResetsOnlyWhenDoneOrReenabled() {
        val r = WifiDirectTransport.CleanupReconciler(maxAttempts = 3)
        assertFalse(r.exhausted)
        assertEquals(0L, r.generation)

        // Probe sees STALE_OURS without calling onCleanupComplete(); retries must exhaust after 3 schedules.
        r.startNewCleanup()
        val g1 = r.generation
        assertTrue(r.canStartRemoval())
        assertTrue(r.trySchedule())
        assertFalse(r.trySchedule()) // already scheduled
        r.onScheduledRun()
        assertTrue(r.trySchedule())
        r.onScheduledRun()
        assertTrue(r.trySchedule())
        r.onScheduledRun()
        assertFalse(r.trySchedule()) // exhausted after maxAttempts
        assertTrue(r.exhausted)
        assertFalse(r.canStartRemoval()) // broadcast-triggered stale removal must not bypass exhaustion
        assertTrue(r.isCurrent(g1))

        // Starting a new cleanup advances generation and ignores a late give-up timer from g1.
        r.startNewCleanup()
        val g2 = r.generation
        assertTrue(r.canStartRemoval())
        assertFalse(r.exhausted)
        assertFalse(r.tryGiveUp(g1))
        assertTrue(r.isCurrent(g2))
        assertFalse(r.exhausted)
        assertTrue(r.canStartRemoval())

        // Matching-generation giveUp advances generation (invalidating in-flight removals) and stays exhausted.
        assertTrue(r.tryGiveUp(g2))
        assertFalse(r.isCurrent(g2))
        assertTrue(r.exhausted)
        assertFalse(r.canStartRemoval())
        assertFalse(r.scheduled)
        assertFalse(r.trySchedule())

        // Enabling a new session resets exhaustion and starts a new generation.
        r.startNewSession()
        assertFalse(r.exhausted)
        assertTrue(r.canStartRemoval())
        assertEquals(0, r.attempts)
        assertTrue(r.trySchedule())
        r.onScheduledRun()

        // Genuine completion resets attempts and exhaustion so future cleanups get the full budget.
        r.onCleanupComplete()
        assertFalse(r.exhausted)
        assertTrue(r.canStartRemoval())
        assertEquals(0, r.attempts)
        assertTrue(r.trySchedule())
    }
}
