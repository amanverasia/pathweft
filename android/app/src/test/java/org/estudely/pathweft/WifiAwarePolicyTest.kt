package org.estudely.pathweft

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Test

class WifiAwarePolicyTest {
    private var clock = 1_000L
    private fun nonce(firstByte: Int, tail: Int = 0) =
        byteArrayOf(firstByte.toByte(), 0, 0, 0, 0, 0, 0, tail.toByte())
    private fun attempt(id: Int) = byteArrayOf(0, 0, 0, 0, 0, 0, (id ushr 8).toByte(), id.toByte())

    @Test fun tieBreakingAllowsOnlySmallerNonceToInitiateAndRejectsMismatchedTargets() {
        val local = nonce(0x40)
        val policy = WifiAwarePolicy(local, hardwareMaxDataPaths = 4) { clock }

        // Remote > local -> we initiate; remote < local -> we wait for remote's REQ.
        assertTrue(policy.onPeerDiscovered(nonce(0x80), attempt(1)))
        assertFalse(policy.onPeerDiscovered(nonce(0x20), attempt(2)))
        assertFalse(policy.onPeerDiscovered(local, attempt(3)))

        // Inbound REQ only accepted if expectedResponderNonce == local and initiator < local.
        assertFalse(policy.onReqReceived(nonce(0x80), local, attempt(4))) // remote > local shouldn't initiate
        assertFalse(policy.onReqReceived(nonce(0x20), nonce(0x41), attempt(5))) // wrong target
        assertTrue(policy.onReqReceived(nonce(0x20), local, attempt(6)))
    }

    @Test fun singleDataPathBudgetAllowsEitherOneAcceptedOrOneDialled() {
        val local = nonce(0x40)
        val policy = WifiAwarePolicy(local, hardwareMaxDataPaths = 1) { clock }
        assertEquals(1, policy.maxLinks())

        assertTrue(policy.onPeerDiscovered(nonce(0x50), attempt(1)))
        assertFalse(policy.onReqReceived(nonce(0x20), local, attempt(2)))
        policy.onPendingFailed(attempt(1), nonce(0x50))

        assertTrue(policy.onReqReceived(nonce(0x20), local, attempt(3)))
        assertFalse(policy.onPeerDiscovered(nonce(0x60), attempt(4)))
    }

    @Test fun fourDataPathBudgetCapsAtTwoAcceptedAndTwoDialled() {
        val local = nonce(0x40)
        val policy = WifiAwarePolicy(local, hardwareMaxDataPaths = 8) { clock }
        assertEquals(4, policy.maxLinks())

        // Fill 2 dialled slots.
        assertTrue(policy.onPeerDiscovered(nonce(0x50), attempt(1)))
        assertTrue(policy.onAckReceived(attempt(1), nonce(0x50)))
        val slot1 = policy.reservedSlot(attempt(1))!!
        assertTrue(policy.onLinkOpened(slot1, nonce(0x50), WifiAwarePolicy.Origin.DIALLED))

        assertTrue(policy.onPeerDiscovered(nonce(0x51), attempt(2)))
        assertTrue(policy.onAckReceived(attempt(2), nonce(0x51)))
        val slot2 = policy.reservedSlot(attempt(2))!!
        assertTrue(policy.onLinkOpened(slot2, nonce(0x51), WifiAwarePolicy.Origin.DIALLED))

        // Third dialled rejected even though total links == 2 < 4.
        assertFalse(policy.onPeerDiscovered(nonce(0x52), attempt(3)))

        // Fill 2 accepted slots.
        assertTrue(policy.onReqReceived(nonce(0x10), local, attempt(4)))
        assertTrue(policy.onLinkOpened(policy.reservedSlot(attempt(4))!!, nonce(0x10), WifiAwarePolicy.Origin.ACCEPTED))
        assertTrue(policy.onReqReceived(nonce(0x11), local, attempt(5)))
        assertTrue(policy.onLinkOpened(policy.reservedSlot(attempt(5))!!, nonce(0x11), WifiAwarePolicy.Origin.ACCEPTED))
        assertEquals(4, policy.activeCount())

        // Third accepted rejected.
        assertFalse(policy.onReqReceived(nonce(0x12), local, attempt(6)))
    }

    @Test fun duplicatePeerAndInboundFloodRateLimitAreRejected() {
        val local = nonce(0x40)
        val policy = WifiAwarePolicy(local, hardwareMaxDataPaths = 4) { clock }

        // Same peer rejected while pending or active.
        assertTrue(policy.onPeerDiscovered(nonce(0x50), attempt(1)))
        assertFalse(policy.onPeerDiscovered(nonce(0x50), attempt(2)))
        assertTrue(policy.onAckReceived(attempt(1), nonce(0x50)))
        assertTrue(policy.onLinkOpened("aware:1", nonce(0x50), WifiAwarePolicy.Origin.DIALLED))
        assertFalse(policy.onPeerDiscovered(nonce(0x50), attempt(3)))

        // 8 accepted REQs within 60s succeed; 9th is refused; after 60s window slides, next succeeds.
        for (i in 1..8) {
            val remote = nonce(0x10, i)
            assertTrue("REQ $i should succeed", policy.onReqReceived(remote, local, attempt(10 + i)))
            policy.onPendingFailed(attempt(10 + i), remote)
        }
        assertFalse("9th REQ within 60s must be rate-limited", policy.onReqReceived(nonce(0x10, 9), local, attempt(19)))
        clock += 60_001L
        assertTrue("REQ after 60s window must succeed", policy.onReqReceived(nonce(0x10, 9), local, attempt(20)))
    }

    @Test fun peerTableBoundedToSixtyFourEvictsOldestIdlePeer() {
        val local = nonce(0x40)
        val policy = WifiAwarePolicy(local, hardwareMaxDataPaths = 4) { clock }
        // 1 active link + 64 discovered/failed peers -> oldest idle peer evicted cleanly without failing.
        assertTrue(policy.onPeerDiscovered(nonce(0x50, 0), attempt(1)))
        assertTrue(policy.onAckReceived(attempt(1), nonce(0x50, 0)))
        assertTrue(policy.onLinkOpened("aware:1", nonce(0x50, 0), WifiAwarePolicy.Origin.DIALLED))
        for (i in 1..80) {
            clock += 10
            val p = nonce(0x51, i)
            assertTrue("peer $i should succeed after evicting oldest idle", policy.onPeerDiscovered(p, attempt(100 + i)))
            policy.onPendingFailed(attempt(100 + i), p)
        }
        // Active peer still active and not evicted.
        assertEquals(1, policy.activeCount())
        assertFalse(policy.onPeerDiscovered(nonce(0x50, 0), attempt(999)))
    }

    @Test fun cooldownBacksOffExponentiallyAndResetsAfterHealthyLink() {
        val local = nonce(0x40)
        val policy = WifiAwarePolicy(local, hardwareMaxDataPaths = 4) { clock }
        val peer = nonce(0x60)

        // Failure 1 -> 15s cooldown.
        assertTrue(policy.onPeerDiscovered(peer, attempt(1)))
        policy.onPendingFailed(attempt(1), peer)
        assertFalse(policy.onPeerDiscovered(peer, attempt(2)))
        clock += 14_999L
        assertFalse(policy.onPeerDiscovered(peer, attempt(3)))
        clock += 1L
        assertTrue(policy.onPeerDiscovered(peer, attempt(4)))

        // Failure 2 -> 30s cooldown.
        policy.onPendingFailed(attempt(4), peer)
        clock += 29_999L
        assertFalse(policy.onPeerDiscovered(peer, attempt(5)))
        clock += 1L
        assertTrue(policy.onPeerDiscovered(peer, attempt(6)))

        // Failure 3 -> 60s cooldown, capped at 60s.
        policy.onPendingFailed(attempt(6), peer)
        clock += 59_999L
        assertFalse(policy.onPeerDiscovered(peer, attempt(7)))
        clock += 1L
        assertTrue(policy.onPeerDiscovered(peer, attempt(8)))

        // Open healthy link >= 30s -> resets cooldown.
        assertTrue(policy.onAckReceived(attempt(8), peer))
        assertTrue(policy.onLinkOpened("aware:1", peer, WifiAwarePolicy.Origin.DIALLED))
        clock += 30_000L
        policy.onLinkClosed("aware:1", alsoOn = null)
        assertTrue(policy.onPeerDiscovered(peer, attempt(9)))
    }

    @Test fun pendingSetupsExpireAfterTwentySecondsAndAlsoOnSuppressesUntilOtherSlotCloses() {
        val local = nonce(0x40)
        val policy = WifiAwarePolicy(local, hardwareMaxDataPaths = 4) { clock }
        val peer = nonce(0x70)
        val otherPeer = nonce(0x20)

        assertTrue(policy.onPeerDiscovered(peer, attempt(1)))
        assertTrue(policy.onReqReceived(otherPeer, local, attempt(2)))
        clock += 20_000L
        val expired = policy.sweepExpired()
        assertEquals(2, expired.size)

        // Open two links, then close aware:1 with also_on = aware:2 -> redial suppressed until aware:2 closes.
        assertTrue(policy.onLinkOpened("aware:2", otherPeer, WifiAwarePolicy.Origin.ACCEPTED))
        clock += 60_000L // past cooldown for peer
        assertTrue(policy.onPeerDiscovered(peer, attempt(3)))
        assertTrue(policy.onAckReceived(attempt(3), peer))
        val slot = policy.reservedSlot(attempt(3))
        assertNotNull(slot)
        assertTrue(policy.onLinkOpened(slot!!, peer, WifiAwarePolicy.Origin.DIALLED))

        policy.onLinkClosed(slot, alsoOn = "aware:2")
        assertFalse("suppressed while aware:2 stays open", policy.onPeerDiscovered(peer, attempt(4)))

        policy.onLinkClosed("aware:2", alsoOn = null)
        assertTrue("released as soon as aware:2 closes", policy.onPeerDiscovered(peer, attempt(5)))
    }

    @Test fun expiredSetupCannotHijackSlotReservedByAnotherPendingSetup() {
        val local = nonce(0x40)
        val policy = WifiAwarePolicy(local, hardwareMaxDataPaths = 4) { clock }
        val peerA = nonce(0x10)
        val peerB = nonce(0x11)

        // peerA reserves aware:1, then times out after 20s and loses its slot reservation.
        assertTrue(policy.onReqReceived(peerA, local, attempt(1)))
        assertEquals("aware:1", policy.reservedSlot(attempt(1)))
        clock += 20_000L
        assertEquals(1, policy.sweepExpired().size)

        // peerB now cleanly reserves aware:1.
        assertTrue(policy.onReqReceived(peerB, local, attempt(2)))
        assertEquals("aware:1", policy.reservedSlot(attempt(2)))

        // Late completion from expired peerA must not hijack aware:1 reserved by peerB.
        assertFalse(policy.onLinkOpened("aware:1", peerA, WifiAwarePolicy.Origin.ACCEPTED))
        assertEquals(0, policy.activeCount())

        // peerB still opens aware:1 cleanly.
        assertTrue(policy.onLinkOpened("aware:1", peerB, WifiAwarePolicy.Origin.ACCEPTED))
        assertEquals(1, policy.activeCount())
    }

    @Test fun expiredAttemptsTriggeredByOtherCallsStillDrainThroughSweepExpired() {
        val local = nonce(0x40)
        val policy = WifiAwarePolicy(local, hardwareMaxDataPaths = 4) { clock }

        assertTrue(policy.onPeerDiscovered(nonce(0x50), attempt(1)))
        clock += WifiAwarePolicy.PENDING_TIMEOUT_MS
        // Another callback invokes internal sweepExpiredLocked(now) before periodic runSweep runs.
        assertTrue(policy.onPeerDiscovered(nonce(0x60), attempt(2)))

        // Periodic sweepExpired must still report attempt(1) so transport closes its sockets/callbacks.
        assertEquals(listOf(WifiAwareProtocol.toHex(attempt(1))), policy.sweepExpired())
        assertTrue(policy.sweepExpired().isEmpty())
    }

    @Test fun rejectedInboundFloodDoesNotEvictCooldownOfExistingPeers() {
        val local = nonce(0x40)
        val policy = WifiAwarePolicy(local, hardwareMaxDataPaths = 4) { clock }

        // Peer 0x70 builds a cooldown at clock = 1000.
        val victim = nonce(0x70)
        assertTrue(policy.onPeerDiscovered(victim, attempt(1)))
        policy.onPendingFailed(attempt(1), victim)
        assertFalse(policy.onPeerDiscovered(victim, attempt(2)))

        // Fill all 2 inbound pending seats.
        assertTrue(policy.onReqReceived(nonce(0x10, 1), local, attempt(3)))
        assertTrue(policy.onReqReceived(nonce(0x10, 2), local, attempt(4)))

        // Flood 80 rejected REQs from distinct nonces while inbound seats are full.
        for (i in 1..80) {
            clock += 1
            assertFalse(policy.onReqReceived(nonce(0x11, i), local, attempt(10 + i)))
        }

        // Cooldown for victim must still be intact (not evicted by rejected REQs).
        assertFalse(policy.onPeerDiscovered(victim, attempt(200)))
    }

    @Test fun failedCapCheckInOnLinkOpenedLeavesPendingForCooldown() {
        val local = nonce(0x40)
        val policy = WifiAwarePolicy(local, hardwareMaxDataPaths = 1) { clock }
        val activePeer = nonce(0x10)
        val blockedPeer = nonce(0x60)

        assertTrue(policy.onPeerDiscovered(blockedPeer, attempt(1)))
        assertTrue(policy.onAckReceived(attempt(1), blockedPeer))
        assertTrue(policy.onLinkOpened("aware:2", activePeer, WifiAwarePolicy.Origin.ACCEPTED))

        // blockedPeer fails onLinkOpened due to maxLinks == 1 cap -> pending stays so onPendingFailed triggers cooldown.
        assertFalse(policy.onLinkOpened("aware:1", blockedPeer, WifiAwarePolicy.Origin.DIALLED))
        policy.onPendingFailed(attempt(1), blockedPeer)

        policy.onLinkClosed("aware:2", alsoOn = null)
        assertFalse("cooldown must still apply after failed cap check", policy.onPeerDiscovered(blockedPeer, attempt(2)))
    }
}
