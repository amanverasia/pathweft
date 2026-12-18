package org.estudely.pathweft

import org.estudely.pathweft.WifiDirectPolicy.Action
import org.estudely.pathweft.WifiDirectPolicy.Phase
import org.estudely.pathweft.WifiDirectPolicy.Self
import org.estudely.pathweft.WifiDirectProtocol.Ad
import org.estudely.pathweft.WifiDirectProtocol.Preamble
import org.estudely.pathweft.WifiDirectProtocol.Role
import org.estudely.pathweft.WifiDirectProtocol.Session
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class WifiDirectPolicyTest {
    private var clock = 1_000L
    private val activeOtherSlots = HashSet<String>()
    private var nextSessionSeq = 0

    private fun sessionWithNonce(nonce: String, seq: Int = ++nextSessionSeq) = Session(
        nonce = nonce,
        networkName = "DIRECT-pw-%010d".format(seq),
        passphrase = "PassWord%08d".format(seq),
        port = 50_000 + (seq % 1000),
    )

    private fun nonce(hexPrefix: String) = hexPrefix.padEnd(16, '0')

    private fun ad(
        nonce: String,
        role: Role = Role.LOOKING,
        aware: Boolean = false,
        lan: Boolean = false,
        hosting: List<String> = emptyList(),
    ) = Ad(sessionWithNonce(nonce, nonce.hashCode().and(0x7fff) + 1), role, aware, lan, hosting)

    private fun policy(fixedNonce: String): WifiDirectPolicy {
        var count = 0
        return WifiDirectPolicy(
            newSession = {
                count += 1
                sessionWithNonce(fixedNonce, count)
            },
            nowMs = { clock },
            slotActiveElsewhere = { it in activeOtherSlots },
        )
    }

    @Test fun nextWindowDelayAndCapacityAreExact() {
        assertEquals(WifiDirectPolicy.WINDOW_PERIOD_MS, WifiDirectPolicy.nextWindowDelay(0L))
        assertEquals(123_000L, WifiDirectPolicy.nextWindowDelay(300_000L - 123_000L))
        assertEquals(1L, WifiDirectPolicy.nextWindowDelay(299_999L))
        assertEquals(3, WifiDirectPolicy.capacity(0))
        assertEquals(3, WifiDirectPolicy.capacity(1))
        assertEquals(2, WifiDirectPolicy.capacity(2))
        assertEquals(1, WifiDirectPolicy.capacity(3))
        assertEquals(0, WifiDirectPolicy.capacity(4))
        assertEquals(0, WifiDirectPolicy.capacity(5))
    }

    @Test fun windowRespectsAwareLinksForcedThrottleAndBackoff() {
        val p = policy(nonce("20"))
        // With an active Wi-Fi Aware link, idle phone never opens a P2P window.
        assertFalse(p.openWindow(forced = true, Self(aware = true, lan = false, awareLinks = 1)))
        assertEquals(Phase.IDLE, p.phase())

        // Forced window opens once; second forced within FORCED_WINDOW_GAP_MS is throttled.
        assertTrue(p.openWindow(forced = true, Self(aware = false, lan = false, awareLinks = 0)))
        assertEquals(Phase.LOOKING, p.phase())
        assertTrue(p.windowOpen())
        assertFalse(p.openWindow(forced = true, Self(aware = false, lan = false, awareLinks = 0)))
        clock += WifiDirectPolicy.FORCED_WINDOW_GAP_MS
        assertTrue(p.openWindow(forced = true, Self(aware = false, lan = false, awareLinks = 0)))

        // Letting window expire ends it cleanly.
        clock += WifiDirectPolicy.WINDOW_MS
        assertEquals(Action.EndWindow, p.tick(Self(aware = false, lan = false, awareLinks = 0)))
        assertEquals(Phase.IDLE, p.phase())
        assertFalse(p.windowOpen())
    }

    @Test fun nonceElectionHostsSmallerPeersAndClientsDelayBeforeJoining() {
        val hostNonce = nonce("90")
        val clientNonce = nonce("10")
        val host = policy(hostNonce)
        val client = policy(clientNonce)
        val self = Self(aware = false, lan = false, awareLinks = 0)

        assertTrue(host.openWindow(forced = true, self))
        assertTrue(client.openWindow(forced = true, self))

        // Both hear each other right away.
        assertTrue(host.onAd(client.ad(self)!!))
        assertTrue(client.onAd(host.ad(self)!!))

        // Before SETTLE_MS, neither acts.
        assertEquals(Action.None, host.tick(self))
        assertEquals(Action.None, client.tick(self))

        // At SETTLE_MS, host enters LISTED and advertises client's prefix; client holds back due to larger nonce.
        clock += WifiDirectPolicy.SETTLE_MS
        assertEquals(Action.None, host.tick(self))
        assertEquals(Phase.LISTED, host.phase())
        val listedAd = host.ad(self)!!
        assertTrue(listedAd.hosts(clientNonce))
        assertEquals(Action.None, client.tick(self))

        // Client sees listed ad, waits JOIN_DELAY_MS before joining; host waits LIST_LEAD_MS before createGroup.
        assertTrue(client.onAd(listedAd))
        assertEquals(Action.None, client.tick(self))
        clock += WifiDirectPolicy.JOIN_DELAY_MS
        val clientAction = client.tick(self)
        assertTrue(clientAction is Action.Join)
        assertEquals(Phase.JOINING, client.phase())

        clock += WifiDirectPolicy.LIST_LEAD_MS - WifiDirectPolicy.JOIN_DELAY_MS
        assertEquals(Action.CreateGroup, host.tick(self))
        assertEquals(Phase.CREATING, host.phase())
        assertTrue(host.onGroupCreated())
        assertEquals(Phase.OWNER, host.phase())
        assertEquals(Role.OWNER_OPEN, host.ad(self)!!.role)

        // Admit client and owner links cleanly.
        val serverSlot = host.admitClient(Preamble(clientNonce, hostNonce), self)
        val clientSlot = client.admitOwner(self)
        assertEquals("p2p:1", serverSlot)
        assertEquals("p2p:1", clientSlot)
        assertEquals(Phase.CLIENT, client.phase())
    }

    @Test fun patienceExpiresSilentLargerLookingPeerSoSmallerPhoneCanHost() {
        val self = Self(aware = false, lan = false, awareLinks = 0)
        val p = policy(nonce("50"))
        assertTrue(p.openWindow(forced = true, self))
        val silentLarge = ad(nonce("90"), Role.LOOKING)
        val small = ad(nonce("10"), Role.LOOKING)
        assertTrue(p.onAd(silentLarge))
        assertTrue(p.onAd(small))

        clock += WifiDirectPolicy.SETTLE_MS
        // Refreshed silentLarge still holds back p until PATIENCE_MS from firstHeardMs.
        assertEquals(Action.None, p.tick(self))
        assertEquals(Phase.LOOKING, p.phase())

        clock += WifiDirectPolicy.PATIENCE_MS - WifiDirectPolicy.SETTLE_MS
        // Refresh ads so AD_FRESH_MS holds while firstHeardMs of silentLarge exceeds PATIENCE_MS.
        assertTrue(p.onAd(silentLarge))
        assertTrue(p.onAd(small))
        assertEquals(Action.None, p.tick(self))
        assertEquals(Phase.LISTED, p.phase())
    }

    @Test fun listedPhaseAbandonsCreateIfAllListedPeersVanish() {
        val self = Self(aware = false, lan = false, awareLinks = 0)
        val p = policy(nonce("80"))
        assertTrue(p.openWindow(forced = true, self))
        assertTrue(p.onAd(ad(nonce("20"), Role.LOOKING)))
        clock += WifiDirectPolicy.SETTLE_MS
        assertEquals(Action.None, p.tick(self))
        assertEquals(Phase.LISTED, p.phase())

        // After AD_FRESH_MS (> LIST_LEAD_MS), nobody listed is fresh anymore -> back to LOOKING or EndWindow.
        clock += WifiDirectPolicy.AD_FRESH_MS + 1L
        assertEquals(Action.None, p.tick(self))
        assertEquals(Phase.LOOKING, p.phase())
    }

    @Test fun awarePairAndLanPairAreSkippedWhileMixedAwareAndDirectPairConnects() {
        val awareSelf = Self(aware = true, lan = false, awareLinks = 0)
        val pAware = policy(nonce("10"))
        assertTrue(pAware.openWindow(forced = true, awareSelf))
        assertTrue(pAware.onAd(ad(nonce("90"), Role.OWNER_OPEN, aware = true, lan = false)))
        assertEquals("two Aware phones skip P2P", Action.None, pAware.tick(awareSelf))

        // Mixed: owner has Aware, looking phone does not -> joins over P2P.
        val directSelf = Self(aware = false, lan = false, awareLinks = 0)
        val pDirect = policy(nonce("10"))
        assertTrue(pDirect.openWindow(forced = true, directSelf))
        assertTrue(pDirect.onAd(ad(nonce("90"), Role.OWNER_OPEN, aware = true, lan = false)))
        assertTrue(pDirect.tick(directSelf) is Action.Join)

        // Both have working same-router LAN -> skipped.
        val lanSelf = Self(aware = false, lan = true, awareLinks = 0)
        val pLan = policy(nonce("10"))
        assertTrue(pLan.openWindow(forced = true, lanSelf))
        assertTrue(pLan.onAd(ad(nonce("90"), Role.OWNER_OPEN, aware = false, lan = true)))
        assertEquals("two LAN phones skip P2P", Action.None, pLan.tick(lanSelf))
    }

    @Test fun ownerEnforcesCapacityRateLimitFirstLinkAndEmptyGrace() {
        val openSelf = Self(aware = false, lan = false, awareLinks = 0)
        val self = Self(aware = false, lan = false, awareLinks = 1) // capacity = 3 once open
        val ownerNonce = nonce("90")
        val owner = policy(ownerNonce)
        assertTrue(owner.openWindow(forced = true, openSelf))
        assertTrue(owner.onAd(ad(nonce("10"))))
        clock += WifiDirectPolicy.SETTLE_MS
        owner.tick(openSelf)
        clock += WifiDirectPolicy.LIST_LEAD_MS
        assertEquals(Action.CreateGroup, owner.tick(openSelf))
        assertTrue(owner.onGroupCreated())

        // Allow 8 connections per minute; 9th is refused until 60s passes.
        repeat(8) { assertTrue("connection $it", owner.allowConnection()) }
        assertFalse(owner.allowConnection())
        clock += WifiDirectPolicy.RATE_WINDOW_MS
        assertTrue(owner.allowConnection())

        // Admit 3 clients; twin nonce rejected; 4th rejected; ad becomes OWNER_FULL.
        assertEquals("p2p:1", owner.admitClient(Preamble(nonce("10"), ownerNonce), self))
        assertNull(owner.admitClient(Preamble(nonce("10"), ownerNonce), self))
        assertNull(owner.admitClient(Preamble(nonce("20"), nonce("88")), self)) // wrong owner nonce
        assertNull(owner.admitClient(Preamble(ownerNonce, ownerNonce), self)) // self nonce
        assertEquals("p2p:2", owner.admitClient(Preamble(nonce("20"), ownerNonce), self))
        assertEquals("p2p:3", owner.admitClient(Preamble(nonce("30"), ownerNonce), self))
        assertNull(owner.admitClient(Preamble(nonce("40"), ownerNonce), self))
        assertEquals(Role.OWNER_FULL, owner.ad(self)!!.role)

        // When awareLinks rises to 2, capacity shrinks to 2 so closing 1 keeps OWNER_FULL until 1 left.
        assertEquals(Action.None, owner.onLinkClosed("p2p:3", null))
        assertEquals(Role.OWNER_FULL, owner.ad(self.copy(awareLinks = 2))!!.role)
        assertEquals(Action.None, owner.onLinkClosed("p2p:2", null))
        assertEquals(Role.OWNER_OPEN, owner.ad(self.copy(awareLinks = 2))!!.role)

        // Close last link -> owner waits OWNER_EMPTY_GRACE_MS, then ends group with linked=true (0 skipped).
        assertEquals(Action.None, owner.onLinkClosed("p2p:1", null))
        clock += WifiDirectPolicy.OWNER_EMPTY_GRACE_MS - 1L
        assertEquals(Action.None, owner.tick(self))
        clock += 1L
        val end = owner.tick(self)
        assertTrue(end is Action.EndGroup)
        assertEquals(0, owner.skippedWindows())

        // Owner with zero links times out at OWNER_FIRST_LINK_MS and backs off.
        val o2 = policy(ownerNonce)
        assertTrue(o2.openWindow(forced = true, openSelf))
        assertTrue(o2.onAd(ad(nonce("10"))))
        clock += WifiDirectPolicy.SETTLE_MS
        o2.tick(openSelf)
        clock += WifiDirectPolicy.LIST_LEAD_MS
        o2.tick(openSelf)
        o2.onGroupCreated()
        clock += WifiDirectPolicy.OWNER_FIRST_LINK_MS
        assertTrue(o2.tick(self) is Action.EndGroup)
        assertEquals(0, o2.skippedWindows()) // first failure in SKIPPED_WINDOWS is 0, second is 1
        clock += WifiDirectPolicy.FORCED_WINDOW_GAP_MS
        assertTrue(o2.openWindow(forced = true, openSelf))
        assertTrue(o2.onAd(ad(nonce("11"))))
        clock += WifiDirectPolicy.SETTLE_MS
        o2.tick(openSelf)
        clock += WifiDirectPolicy.LIST_LEAD_MS
        o2.tick(openSelf)
        o2.onGroupCreated()
        clock += WifiDirectPolicy.OWNER_FIRST_LINK_MS
        assertTrue(o2.tick(self) is Action.EndGroup)
        assertEquals(1, o2.skippedWindows())
        assertFalse(o2.openWindow(forced = false, openSelf))
        assertEquals(0, o2.skippedWindows())
    }

    @Test fun joinTimeoutCooldownAndAlsoOnSuppressionWorkAsSpecified() {
        val self = Self(aware = false, lan = false, awareLinks = 0)
        val c = policy(nonce("10"))
        val targetOwner = ad(nonce("90"), Role.OWNER_OPEN)
        assertTrue(c.openWindow(forced = true, self))
        assertTrue(c.onAd(targetOwner))
        assertEquals(Action.Join(targetOwner), c.tick(self))

        // First join fails at JOIN_TIMEOUT_MS -> target enters 15s cooldown while window stays open / next forced.
        clock += WifiDirectPolicy.JOIN_TIMEOUT_MS
        assertTrue(c.tick(self) is Action.EndGroup)
        assertEquals(Phase.IDLE, c.phase())

        // Re-open forced window 60s later -> also test also_on suppression via healthy/short close.
        clock += WifiDirectPolicy.FORCED_WINDOW_GAP_MS
        assertTrue(c.openWindow(forced = true, self))
        val target2 = ad(nonce("91"), Role.OWNER_OPEN)
        assertTrue(c.onAd(target2))
        assertEquals(Action.Join(target2), c.tick(self))
        assertEquals("p2p:1", c.admitOwner(self))

        // Node closes twin p2p:1 with also_on = "aware:1" while aware:1 is open (still inside this 30s window).
        activeOtherSlots.add("aware:1")
        clock += 5_000L
        assertEquals(Action.EndGroup(endWindow = false), c.onLinkClosed("p2p:1", "aware:1"))
        assertEquals(Phase.LOOKING, c.phase())
        assertTrue(c.onAd(target2))
        assertEquals("suppressed while aware:1 stays active", Action.None, c.tick(self))

        // Once aware:1 closes, target2 can be joined again.
        activeOtherSlots.clear()
        assertEquals(Action.Join(target2), c.tick(self))
    }

    @Test fun peerTableBoundedAt64AndStopForgetsWindow() {
        val self = Self(aware = false, lan = false, awareLinks = 0)
        val p = policy(nonce("10"))
        assertTrue(p.openWindow(forced = true, self))
        for (i in 1..70) {
            clock += 10L
            assertTrue(p.onAd(ad("%016x".format(i + 0x20))))
        }
        assertEquals(WifiDirectPolicy.MAX_PEERS, p.peerCount())
        p.stop()
        assertEquals(Phase.IDLE, p.phase())
        assertNull(p.session())
        assertEquals(0, p.peerCount())
        assertFalse(p.windowOpen())
    }

    @Test fun listedReverifiesEligibilityRoleAndCapacityBeforeCreatingAndStopsOnAwareLink() {
        val baseSelf = Self(aware = false, lan = false, awareLinks = 0)

        // Case 1: peer becomes l=1 (or flips to OWNER_OPEN / a=1) during LISTED lead -> back to LOOKING without CreateGroup.
        val p1 = policy(nonce("80"))
        assertTrue(p1.openWindow(forced = true, baseSelf))
        assertTrue(p1.onAd(ad(nonce("20"), Role.LOOKING)))
        clock += WifiDirectPolicy.SETTLE_MS
        assertEquals(Action.None, p1.tick(baseSelf))
        assertEquals(Phase.LISTED, p1.phase())
        assertTrue(p1.onAd(ad(nonce("20"), Role.OWNER_OPEN)))
        clock += WifiDirectPolicy.LIST_LEAD_MS
        assertEquals(Action.None, p1.tick(baseSelf))
        assertEquals(Phase.LOOKING, p1.phase())

        // Case 2: self loses capacity during LISTED lead (awareLinks becomes 4) -> ends window immediately on Aware link.
        val p2 = policy(nonce("81"))
        clock += WifiDirectPolicy.WINDOW_MS + WifiDirectPolicy.FORCED_WINDOW_GAP_MS
        assertTrue(p2.openWindow(forced = true, baseSelf))
        assertTrue(p2.onAd(ad(nonce("21"), Role.LOOKING)))
        clock += WifiDirectPolicy.SETTLE_MS
        assertEquals(Action.None, p2.tick(baseSelf))
        assertEquals(Phase.LISTED, p2.phase())
        clock += WifiDirectPolicy.LIST_LEAD_MS
        assertEquals(Action.EndWindow, p2.tick(baseSelf.copy(awareLinks = 1)))
        assertEquals(Phase.IDLE, p2.phase())
        assertFalse(p2.windowOpen())

        // Case 3: LOOKING closes window immediately when an Aware link comes up.
        val p3 = policy(nonce("82"))
        clock += WifiDirectPolicy.FORCED_WINDOW_GAP_MS
        assertTrue(p3.openWindow(forced = true, baseSelf))
        assertEquals(Phase.LOOKING, p3.phase())
        assertEquals(Action.EndWindow, p3.tick(baseSelf.copy(awareLinks = 1)))
        assertEquals(Phase.IDLE, p3.phase())
        assertFalse(p3.windowOpen())
    }
}
