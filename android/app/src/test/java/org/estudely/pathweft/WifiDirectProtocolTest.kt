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

    @Test fun awareYieldStateTracksAsyncPauseSettleCancelAndReleaseWithoutLeaks() {
        val state = WifiDirectTransport.AwareYieldState()
        var resumeCalls = 0

        // BUSY returns to IDLE and releaseIfHeld is a no-op.
        val busyGen = requireNotNull(state.beginAcquire())
        assertTrue(state.holding)
        assertTrue(state.waitingForRelease)
        assertNull(state.beginAcquire()) // idempotent while PAUSING
        assertEquals(
            WifiDirectTransport.AwareYieldState.AcquireOutcome.BUSY,
            state.onPauseAcknowledged(busyGen, WifiAwareTransport.PauseResult.BUSY),
        )
        assertFalse(state.holding)
        assertFalse(state.waitingForRelease)
        assertNull(state.onPauseAcknowledged(busyGen, WifiAwareTransport.PauseResult.ALREADY_FREE))
        assertFalse(state.releaseIfHeld { resumeCalls += 1 })
        assertEquals(0, resumeCalls)

        // ALREADY_FREE enters READY and releases once.
        val readyGen = requireNotNull(state.beginAcquire())
        assertEquals(
            WifiDirectTransport.AwareYieldState.AcquireOutcome.READY_NOW,
            state.onPauseAcknowledged(readyGen, WifiAwareTransport.PauseResult.ALREADY_FREE),
        )
        assertTrue(state.holding)
        assertFalse(state.waitingForRelease)
        assertNull(state.beginAcquire()) // idempotent while READY
        assertTrue(state.releaseIfHeld { resumeCalls += 1 })
        assertFalse(state.holding)
        assertFalse(state.releaseIfHeld { resumeCalls += 1 })
        assertEquals(1, resumeCalls)

        // PAUSED_WAIT enters SETTLING only after acknowledgement, rejects stale gen, transitions on matching gen.
        val settleGen = requireNotNull(state.beginAcquire())
        assertNull(state.onPauseAcknowledged(settleGen - 1L, WifiAwareTransport.PauseResult.PAUSED_WAIT))
        assertEquals(
            WifiDirectTransport.AwareYieldState.AcquireOutcome.WAIT_FOR_RELEASE,
            state.onPauseAcknowledged(settleGen, WifiAwareTransport.PauseResult.PAUSED_WAIT),
        )
        assertTrue(state.holding)
        assertTrue(state.waitingForRelease)
        assertNull(state.beginAcquire()) // idempotent while SETTLING
        assertFalse(state.finishReleaseWait(settleGen - 1L))
        assertTrue(state.waitingForRelease)
        assertTrue(state.finishReleaseWait(settleGen))
        assertFalse(state.waitingForRelease)
        assertFalse(state.finishReleaseWait(settleGen))
        assertTrue(state.holding)
        assertTrue(state.releaseIfHeld { resumeCalls += 1 })
        assertEquals(2, resumeCalls)

        // Stale pause acknowledgement after releaseIfHeld during PAUSING is ignored.
        val canceledPauseGen = requireNotNull(state.beginAcquire())
        assertTrue(state.releaseIfHeld { resumeCalls += 1 })
        assertFalse(state.holding)
        assertNull(state.onPauseAcknowledged(canceledPauseGen, WifiAwareTransport.PauseResult.PAUSED_WAIT))
        assertFalse(state.holding)
        assertEquals(3, resumeCalls)

        // cancelReleaseWait clears SETTLING/PAUSING and invalidates generation while keeping holding until releaseIfHeld.
        val g2 = requireNotNull(state.beginAcquire())
        assertEquals(
            WifiDirectTransport.AwareYieldState.AcquireOutcome.WAIT_FOR_RELEASE,
            state.onPauseAcknowledged(g2, WifiAwareTransport.PauseResult.PAUSED_WAIT),
        )
        state.cancelReleaseWait()
        assertFalse(state.waitingForRelease)
        assertTrue(state.holding)
        assertFalse(state.finishReleaseWait(g2))
        assertTrue(state.releaseIfHeld { resumeCalls += 1 })
        assertFalse(state.holding)
        assertEquals(4, resumeCalls)
    }

    @Test fun directRadioLifecycleReleasesAwareAfterChannelLossDuringCreateAndFailedReconciliation() {
        val lifecycle = WifiDirectTransport.DirectRadioLifecycle(maxReconcileAttempts = 3)
        var resumed = 0

        // Acquire pause, acknowledge ALREADY_FREE, then lose channel during unconfirmed createGroup.
        val g1 = requireNotNull(lifecycle.awareYield.beginAcquire())
        assertEquals(
            WifiDirectTransport.AwareYieldState.AcquireOutcome.READY_NOW,
            lifecycle.awareYield.onPauseAcknowledged(g1, WifiAwareTransport.PauseResult.ALREADY_FREE),
        )
        val lost = lifecycle.onChannelLost(
            formerOwnerCreate = "DIRECT-ab-0123456789",
            hasOtherCleanupWork = false,
            canReconcile = true,
        )
        assertTrue(lost.armGiveUp)
        assertTrue(lost.reconcile)
        assertFalse(lost.abandon)
        assertEquals(listOf("DIRECT-ab-0123456789"), lifecycle.pendingOwnerCreates.toList())
        assertFalse(lifecycle.tryReleaseAwareIfIdle(hasRequest = false, phaseIsIdle = true) { resumed += 1 })

        // Exhaust all 3 reconciliation attempts -> fourth request abandons cleanup and releases Aware.
        repeat(3) {
            assertEquals(WifiDirectTransport.DirectRadioLifecycle.ReconcileOutcome.SCHEDULED, lifecycle.onReconcileRequested(true))
            lifecycle.cleanup.onScheduledRun()
            assertFalse(lifecycle.tryReleaseAwareIfIdle(hasRequest = false, phaseIsIdle = true) { resumed += 1 })
        }
        assertEquals(
            WifiDirectTransport.DirectRadioLifecycle.ReconcileOutcome.ABANDONED,
            lifecycle.onReconcileRequested(true),
        )
        assertTrue(lifecycle.cleanup.exhausted)
        assertTrue(lifecycle.pendingOwnerCreates.isEmpty())
        assertTrue(lifecycle.tryReleaseAwareIfIdle(hasRequest = false, phaseIsIdle = true) { resumed += 1 })
        assertEquals(1, resumed)

        // Separate scenario: channel loss with canReconcile=false abandons immediately and releases Aware.
        val l2 = WifiDirectTransport.DirectRadioLifecycle(maxReconcileAttempts = 3)
        val g2 = requireNotNull(l2.awareYield.beginAcquire())
        l2.awareYield.onPauseAcknowledged(g2, WifiAwareTransport.PauseResult.ALREADY_FREE)
        val immediate = l2.onChannelLost(
            formerOwnerCreate = "DIRECT-cd-9876543210",
            hasOtherCleanupWork = false,
            canReconcile = false,
        )
        assertTrue(immediate.abandon)
        assertFalse(immediate.reconcile)
        assertTrue(l2.pendingOwnerCreates.isEmpty())
        assertTrue(l2.tryReleaseAwareIfIdle(hasRequest = false, phaseIsIdle = true) { resumed += 1 })
        assertEquals(2, resumed)
    }

    @Test fun directRadioLifecycleCancelsOutstandingProbesOnGiveUpAndTimeout() {
        val lifecycle = WifiDirectTransport.DirectRadioLifecycle(maxReconcileAttempts = 3)
        var resumed = 0

        // Acquire pause, begin cleanup with an outstanding probe, then hit 30 s giveUpStale.
        val pauseGen = requireNotNull(lifecycle.awareYield.beginAcquire())
        lifecycle.awareYield.onPauseAcknowledged(pauseGen, WifiAwareTransport.PauseResult.ALREADY_FREE)
        lifecycle.addPendingOwnerCreate("DIRECT-ab-0123456789")
        lifecycle.pendingRemovals.add(WifiDirectTransport.GroupKey("DIRECT-ab-0123456789", owner = true))
        val cGen = lifecycle.cleanup.generation
        val probeGen = requireNotNull(lifecycle.beginProbe())
        assertTrue(lifecycle.probeInFlight)
        assertFalse(lifecycle.tryReleaseAwareIfIdle(hasRequest = false, phaseIsIdle = true) { resumed += 1 })

        assertTrue(lifecycle.onGiveUp(cGen))
        assertFalse(lifecycle.probeInFlight)
        assertTrue(lifecycle.pendingOwnerCreates.isEmpty())
        assertTrue(lifecycle.pendingRemovals.isEmpty())
        assertTrue(lifecycle.tryReleaseAwareIfIdle(hasRequest = false, phaseIsIdle = true) { resumed += 1 })
        assertEquals(1, resumed)

        // Delayed callback from the pre-giveUp probe is ignored.
        assertFalse(lifecycle.completeProbe(probeGen))
        assertFalse(lifecycle.probeInFlight)

        // Separate scenario: missing probe callback hits bounded probe timeout and releases Aware.
        val l2 = WifiDirectTransport.DirectRadioLifecycle(maxReconcileAttempts = 3)
        val pg2 = requireNotNull(l2.awareYield.beginAcquire())
        l2.awareYield.onPauseAcknowledged(pg2, WifiAwareTransport.PauseResult.ALREADY_FREE)
        val pGen2 = requireNotNull(l2.beginProbe())
        assertFalse(l2.tryReleaseAwareIfIdle(hasRequest = false, phaseIsIdle = true) { resumed += 1 })
        assertTrue(l2.onProbeTimeout(pGen2))
        assertFalse(l2.onProbeTimeout(pGen2)) // idempotent / invalidated
        assertFalse(l2.probeInFlight)
        assertTrue(l2.tryReleaseAwareIfIdle(hasRequest = false, phaseIsIdle = true) { resumed += 1 })
        assertEquals(2, resumed)
    }

    @Test fun awareAttachGateSerializesHandlerAttachAndPauseInterleaving() {
        val gate = WifiAwareTransport.AwareAttachGate()
        val handlerQueue = ArrayDeque<() -> Unit>()
        var attachSubmitted = 0
        var ackedResult: WifiAwareTransport.PauseResult? = null

        // Busy link refuses pause without mutating gate state and lets attach continue.
        assertEquals(WifiAwareTransport.PauseResult.BUSY, gate.pause(isBusy = true, hasRadioSession = true))
        assertFalse(gate.pausedForDirect)

        // 1. ensureStarted begins attach and posts performAttachOnHandler to FIFO queue.
        val epoch1 = requireNotNull(gate.beginAttach(enabled = true, hasSession = false))
        assertTrue(gate.attaching)
        handlerQueue.addLast {
            if (gate.shouldSubmitAttach(epoch1, enabled = true, hasSession = false)) {
                attachSubmitted += 1
            }
        }

        // 2. Before handler drains, Direct requests pause; fence ack queues strictly behind the pending attach.
        assertEquals(WifiAwareTransport.PauseResult.PAUSED_WAIT, gate.pause(isBusy = false, hasRadioSession = false))
        assertTrue(gate.pausedForDirect)
        assertFalse(gate.attaching)
        handlerQueue.addLast {
            ackedResult = WifiAwareTransport.PauseResult.PAUSED_WAIT
        }

        // 3. Draining FIFO queue drops the stale attach before acknowledging pause to Direct.
        while (handlerQueue.isNotEmpty()) handlerQueue.removeFirst().invoke()
        assertEquals(0, attachSubmitted)
        assertEquals(WifiAwareTransport.PauseResult.PAUSED_WAIT, ackedResult)
        assertNull(gate.beginAttach(enabled = true, hasSession = false))

        // 4. Resume + fast subsequent pause/resume + queued fence still allows the resumed epoch after drain.
        assertTrue(gate.resume())
        assertFalse(gate.resume())
        handlerQueue.addLast { ackedResult = WifiAwareTransport.PauseResult.ALREADY_FREE }
        val epoch2 = requireNotNull(gate.beginAttach(enabled = true, hasSession = false))
        handlerQueue.addLast {
            if (gate.shouldSubmitAttach(epoch2, enabled = true, hasSession = false)) {
                attachSubmitted += 1
                gate.onAttachSettled()
            }
        }
        while (handlerQueue.isNotEmpty()) handlerQueue.removeFirst().invoke()
        assertEquals(1, attachSubmitted)
        assertFalse(gate.attaching)
    }

    @Test fun directRadioLifecycleBoundsMissingRequestGroupInfoAndRemoveGroupCallbacks() {
        val key = WifiDirectTransport.GroupKey("DIRECT-ab-0123456789", owner = true)
        var resumed = 0

        // 1. Missing requestGroupInfo() callback inside removeVerifiedGroup: timeout clears removal and releases Aware.
        val l1 = WifiDirectTransport.DirectRadioLifecycle(maxReconcileAttempts = 3)
        val p1 = requireNotNull(l1.awareYield.beginAcquire())
        l1.awareYield.onPauseAcknowledged(p1, WifiAwareTransport.PauseResult.ALREADY_FREE)
        l1.cleanup.startNewCleanup()
        val c1 = l1.cleanup.generation
        val infoToken1 = requireNotNull(l1.beginRemovalAttempt(key, c1))
        assertTrue(key in l1.pendingRemovals)
        assertTrue(l1.isCurrentRemovalAttempt(key, c1, infoToken1))
        assertFalse(l1.tryReleaseAwareIfIdle(hasRequest = false, phaseIsIdle = true) { resumed += 1 })

        assertTrue(l1.onRemovalCallbackTimeout(key, c1, infoToken1))
        assertFalse(l1.onRemovalCallbackTimeout(key, c1, infoToken1))
        assertFalse(l1.isCurrentRemovalAttempt(key, c1, infoToken1))
        assertTrue(l1.pendingRemovals.isEmpty())
        assertTrue(l1.tryReleaseAwareIfIdle(hasRequest = false, phaseIsIdle = true) { resumed += 1 })
        assertEquals(1, resumed)

        // 2. requestGroupInfo() completes and starts removeGroup(), whose callback never arrives: timeout frees Aware.
        val l2 = WifiDirectTransport.DirectRadioLifecycle(maxReconcileAttempts = 3)
        val p2 = requireNotNull(l2.awareYield.beginAcquire())
        l2.awareYield.onPauseAcknowledged(p2, WifiAwareTransport.PauseResult.ALREADY_FREE)
        l2.cleanup.startNewCleanup()
        val c2 = l2.cleanup.generation
        val infoToken2 = requireNotNull(l2.beginRemovalAttempt(key, c2))
        val removeToken2 = requireNotNull(l2.beginRemovalAttempt(key, c2))
        assertFalse(l2.isCurrentRemovalAttempt(key, c2, infoToken2))
        assertTrue(l2.isCurrentRemovalAttempt(key, c2, removeToken2))
        assertFalse(l2.tryReleaseAwareIfIdle(hasRequest = false, phaseIsIdle = true) { resumed += 1 })

        assertTrue(l2.onRemovalCallbackTimeout(key, c2, removeToken2))
        assertFalse(l2.isCurrentRemovalAttempt(key, c2, removeToken2))
        assertTrue(l2.pendingRemovals.isEmpty())
        assertTrue(l2.tryReleaseAwareIfIdle(hasRequest = false, phaseIsIdle = true) { resumed += 1 })
        assertEquals(2, resumed)

        // 3. Overall giveUp deadline also invalidates an active removeGroup() token and frees Aware immediately.
        val l3 = WifiDirectTransport.DirectRadioLifecycle(maxReconcileAttempts = 3)
        val p3 = requireNotNull(l3.awareYield.beginAcquire())
        l3.awareYield.onPauseAcknowledged(p3, WifiAwareTransport.PauseResult.ALREADY_FREE)
        l3.cleanup.startNewCleanup()
        val c3 = l3.cleanup.generation
        val removeToken3 = requireNotNull(l3.beginRemovalAttempt(key, c3))
        assertTrue(l3.onGiveUp(c3))
        assertFalse(l3.isCurrentRemovalAttempt(key, c3, removeToken3))
        assertTrue(l3.pendingRemovals.isEmpty())
        assertTrue(l3.tryReleaseAwareIfIdle(hasRequest = false, phaseIsIdle = true) { resumed += 1 })
        assertEquals(3, resumed)
    }

    @Test fun directRadioLifecycleHandlesReenableNoPermissionDisabledDrainAndStaleRetryTokens() {
        val key = WifiDirectTransport.GroupKey("DIRECT-ab-0123456789", owner = true)
        var resumed = 0

        // 1. Re-enable without permission abandons retained pendingOwnerCreates and releases Aware.
        val l1 = WifiDirectTransport.DirectRadioLifecycle(maxReconcileAttempts = 3)
        val p1 = requireNotNull(l1.awareYield.beginAcquire())
        l1.awareYield.onPauseAcknowledged(p1, WifiAwareTransport.PauseResult.ALREADY_FREE)
        l1.addPendingOwnerCreate(key.name)
        l1.cleanup.startNewSession()
        assertFalse(l1.tryReleaseAwareIfIdle(hasRequest = false, phaseIsIdle = true) { resumed += 1 })
        l1.abandonPendingCleanup()
        assertTrue(l1.pendingOwnerCreates.isEmpty())
        assertTrue(l1.tryReleaseAwareIfIdle(hasRequest = false, phaseIsIdle = true) { resumed += 1 })
        assertEquals(1, resumed)

        // 2. Disabled cleanup drain check retains cleanup while confirmedGroups remain unexhausted, then drains.
        val l2 = WifiDirectTransport.DirectRadioLifecycle(maxReconcileAttempts = 3)
        l2.cleanup.startNewCleanup()
        val c2 = l2.cleanup.generation
        assertTrue(l2.hasActiveDisabledCleanup(hasConfirmedGroups = true))
        assertFalse(l2.hasActiveDisabledCleanup(hasConfirmedGroups = false))
        assertTrue(l2.onGiveUp(c2))
        assertFalse(l2.hasActiveDisabledCleanup(hasConfirmedGroups = true))

        val l2b = WifiDirectTransport.DirectRadioLifecycle(maxReconcileAttempts = 2)
        assertTrue(l2b.hasActiveDisabledCleanup(hasConfirmedGroups = true))
        repeat(2) {
            assertEquals(WifiDirectTransport.DirectRadioLifecycle.ReconcileOutcome.SCHEDULED, l2b.onReconcileRequested(true))
            l2b.cleanup.onScheduledRun()
        }
        assertEquals(WifiDirectTransport.DirectRadioLifecycle.ReconcileOutcome.ABANDONED, l2b.onReconcileRequested(true))
        assertFalse(l2b.hasActiveDisabledCleanup(hasConfirmedGroups = true))

        // 3. Channel loss or abandonment invalidates a pending delayed retry token even on unchanged cleanup generation.
        val l3 = WifiDirectTransport.DirectRadioLifecycle(maxReconcileAttempts = 3)
        val c3 = l3.cleanup.generation
        val token1 = requireNotNull(l3.beginRemovalAttempt(key, c3))
        assertTrue(l3.isCurrentRemovalAttempt(key, c3, token1))
        l3.onChannelLost(formerOwnerCreate = null, hasOtherCleanupWork = true, canReconcile = true)
        assertTrue(l3.cleanup.isCurrent(c3))
        assertFalse(l3.isCurrentRemovalAttempt(key, c3, token1))
        val token2 = requireNotNull(l3.beginRemovalAttempt(key, c3))
        assertFalse(l3.isCurrentRemovalAttempt(key, c3, token1))
        assertTrue(l3.isCurrentRemovalAttempt(key, c3, token2))
        l3.abandonPendingCleanup()
        assertFalse(l3.isCurrentRemovalAttempt(key, c3, token2))
    }
}
