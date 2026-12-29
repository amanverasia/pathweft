package org.estudely.pathweft

import org.junit.Assert.*
import org.junit.Test

/** The dial policy of design E-40 sections 2 and 5, driven with a fake clock and a fixed random delay. */
class BleDialPolicyTest {
    private val dialled = BleLinkBudgets.Origin.DIALLED
    private val accepted = BleLinkBudgets.Origin.ACCEPTED

    private class Rig(own: Int, var delayMs: Long = 300L) {
        var now = 0L
        val asked = mutableListOf<Pair<Long, Long>>()
        val openLinks = mutableSetOf<Long>()
        val budgets = BleLinkBudgets()
        val policy = BleDialPolicy(own, budgets, { now }, { it in openLinks }, { lo, hi -> asked.add(lo to hi); delayMs })

        fun poll(): BleDialPolicy.Decision = policy.poll()

        fun at(timeMs: Long): BleDialPolicy.Decision {
            now = timeMs
            return policy.poll()
        }

        /** When set, this advertiser is sighted again at every wake, as a running scan would. */
        var keepSeen: BleSighting? = null

        /** Moves the clock to the next dial and returns who to dial. */
        fun nextDial(limitMs: Long = 10 * 60_000L): BleSighting {
            val end = now + limitMs
            while (true) {
                when (val decision = policy.poll()) {
                    is BleDialPolicy.Decision.Dial -> return decision.sighting
                    is BleDialPolicy.Decision.WaitUntil -> {
                        check(decision.atMs <= end) { "next dial is later than $end: ${decision.atMs}" }
                        now = maxOf(now, decision.atMs)
                        keepSeen?.let { policy.sighted(it) }
                    }
                    is BleDialPolicy.Decision.Idle -> throw AssertionError("idle: ${decision.reason}")
                }
            }
        }

        fun failNextDial(timedOut: Boolean = false): BleSighting {
            val sighting = nextDial()
            policy.dialFailed(sighting.key, timedOut)
            return sighting
        }
    }

    private fun phone(address: String, psm: Int) = BleSighting(address, psm)
    private fun wait(atMs: Long) = BleDialPolicy.Decision.WaitUntil(atMs)
    private fun dial(sighting: BleSighting) = BleDialPolicy.Decision.Dial(sighting)

    // ---- A neighbour we already have ----------------------------------------------------

    /** Dials `sighting`, and the node closes the link a second later because link 1 leads there, too. */
    private fun Rig.dialSecondLinkTo(sighting: BleSighting) {
        policy.sighted(sighting)
        assertEquals(sighting, nextDial())
        policy.dialSucceeded(sighting.key)
        now += 1_000
        policy.linkClosed(sighting.key, sameAs = 1)
    }

    @Test fun aNeighbourWeAlreadyHaveIsNotDialledWhileItsLinkIsOpen() {
        val rig = Rig(own = 0x90, delayMs = 700)
        val (neighbour, other) = phone("AA", 0x90) to phone("BB", 0x90)
        rig.openLinks.add(1)
        rig.dialSecondLinkTo(neighbour)
        // It was no failure: nothing is paused, and nothing waits.
        assertEquals(BleDialPolicy.Status(dialling = false, pausedAdvertisers = 0, backoffRemainingMs = 0), rig.policy.status())
        for (step in 1..100) {
            rig.now += 10_000
            rig.policy.sighted(neighbour)
            assertEquals(BleDialPolicy.Decision.Idle(BleDialPolicy.Reason.NOTHING_TO_DIAL), rig.poll())
        }
        // Somebody else is dialled as usual.
        rig.policy.sighted(other)
        assertEquals(wait(rig.now + 700), rig.poll())
        assertEquals(other, rig.nextDial())
        rig.policy.dialSucceeded(other.key)
        // The link is over. The neighbour may be about to dial us, so we start with a new delay.
        rig.openLinks.clear()
        rig.policy.sighted(neighbour)
        assertEquals(wait(rig.now + 700), rig.poll())
        assertEquals(dial(neighbour), rig.at(rig.now + 700))
    }

    /** Five phones that start together can each have such links. They must not look like failing advertisers. */
    @Test fun closedSecondLinksNeverPauseAllDialling() {
        val rig = Rig(own = 0x90)
        rig.openLinks.add(1)
        for (n in 1..6) rig.dialSecondLinkTo(phone("A$n", 0x90))
        assertEquals(0L, rig.policy.status().backoffRemainingMs)
        val other = phone("BB", 0x90)
        rig.policy.sighted(other)
        assertEquals(dial(other), rig.at(rig.now + 300))
    }

    @Test fun aNeighbourThatIsNotSeenForAMinuteIsForgotten() {
        val rig = Rig(own = 0x90)
        val neighbour = phone("AA", 0x90)
        rig.openLinks.add(1)
        rig.dialSecondLinkTo(neighbour)
        rig.at(rig.now + BleDialPolicy.CANDIDATE_UNSEEN_MS - 1)
        rig.policy.sighted(neighbour)
        assertEquals(BleDialPolicy.Decision.Idle(BleDialPolicy.Reason.NOTHING_TO_DIAL), rig.at(rig.now + BleDialPolicy.CANDIDATE_UNSEEN_MS - 1))
        rig.at(rig.now + 1)
        rig.policy.sighted(neighbour)
        assertEquals(dial(neighbour), rig.at(rig.now + 300))
    }

    @Test fun stoppingForgetsNeighbours() {
        val rig = Rig(own = 0x90)
        val neighbour = phone("AA", 0x90)
        rig.openLinks.add(1)
        rig.dialSecondLinkTo(neighbour)
        rig.policy.reset()
        rig.policy.sighted(neighbour)
        assertEquals(dial(neighbour), rig.at(rig.now + 300))
    }

    // ---- Which side dials --------------------------------------------------------------

    @Test fun theLowerNumberDialsAfterTheRandomDelay() {
        val rig = Rig(own = 0x90, delayMs = 1_000)
        val other = phone("AA", 0xa0) // The other phone's number is higher, so we are the lower one.
        rig.policy.sighted(other)
        assertEquals(wait(1_000), rig.at(0))
        assertEquals(wait(1_000), rig.at(999))
        assertEquals(dial(other), rig.at(1_000))
        assertEquals(listOf(300L to 3_000L), rig.asked)
    }

    @Test fun theRandomDelayStaysBetweenThreeHundredMillisecondsAndThreeSeconds() {
        for ((given, expected) in listOf(0L to 300L, -5L to 300L, 299L to 300L, 300L to 300L,
            3_000L to 3_000L, 3_001L to 3_000L, 1_000_000L to 3_000L)) {
            val rig = Rig(own = 0x90, delayMs = given)
            rig.policy.sighted(phone("AA", 0xa0))
            assertEquals("delay $given", wait(expected), rig.at(0))
        }
    }

    @Test fun theHigherNumberWaitsTenSecondsThenDialsAfterTheDelay() {
        val rig = Rig(own = 0x90, delayMs = 500)
        val other = phone("AA", 0x82) // Lower than ours: the other phone dials first.
        rig.policy.sighted(other)
        assertEquals(wait(10_500), rig.at(0))
        assertEquals(wait(10_500), rig.at(10_499))
        assertEquals(dial(other), rig.at(10_500))
    }

    private val nothing = BleDialPolicy.Decision.Idle(BleDialPolicy.Reason.NOTHING_TO_DIAL)

    @Test fun theHigherNumberKeepsSkippingWhileTheAcceptedLinkStaysOpen() {
        val rig = Rig(own = 0x90, delayMs = 500)
        val other = phone("AA", 0x82)
        rig.policy.sighted(other)
        rig.now = 4_000
        rig.policy.linkAccepted("somebody") // The other phone dialled us, and the link stays open.
        assertEquals(nothing, rig.at(10_500))
        // The scan keeps reporting it: it is never dialled while that link is open.
        for (time in 11_000L..100_000L step 10_000L) {
            rig.now = time
            rig.policy.sighted(other)
            assertEquals("at $time", nothing, rig.poll())
        }
    }

    @Test fun theHigherNumberDialsTenSecondsAfterTheAcceptedLinkCloses() {
        val rig = Rig(own = 0x90, delayMs = 500)
        val other = phone("AA", 0x82)
        rig.policy.sighted(other)
        rig.now = 4_000
        val link = rig.policy.linkAccepted("somebody")
        for (time in 10_000L..40_000L step 10_000L) {
            rig.now = time
            rig.policy.sighted(other)
        }
        assertEquals(nothing, rig.poll())
        rig.policy.acceptedLinkClosed(link) // At t = 40 s.
        assertEquals("the 10 s rule starts over", wait(50_500), rig.poll())
        assertEquals(wait(50_500), rig.at(50_499))
        assertEquals(dial(other), rig.at(50_500))
    }

    @Test fun aShortAcceptedLinkRestartsTheWaitWhenItCloses() {
        val rig = Rig(own = 0x90, delayMs = 500)
        val other = phone("AA", 0x82)
        rig.policy.sighted(other)
        rig.now = 4_000
        val link = rig.policy.linkAccepted(null)
        rig.now = 6_000
        rig.policy.acceptedLinkClosed(link)
        assertEquals(wait(16_500), rig.poll())
        assertEquals(dial(other), rig.at(16_500))
    }

    @Test fun anUnrelatedAcceptedLinkClosingWhileAnotherStaysOpenChangesNothing() {
        val rig = Rig(own = 0x90, delayMs = 500)
        val other = phone("AA", 0x82)
        rig.policy.sighted(other)
        rig.now = 2_000
        val first = rig.policy.linkAccepted("one")
        rig.now = 3_000
        val second = rig.policy.linkAccepted("two")
        rig.now = 5_000
        rig.policy.acceptedLinkClosed(first)
        assertEquals("the other link still holds it back", nothing, rig.poll())
        rig.now = 30_000
        rig.policy.sighted(other)
        assertEquals(nothing, rig.poll())
        rig.now = 40_000
        rig.policy.acceptedLinkClosed(second) // The last one: the wait starts over from here.
        assertEquals(wait(50_500), rig.poll())
        assertEquals(dial(other), rig.at(50_500))
    }

    @Test fun aLinkAcceptedAfterTheTenSecondWindowStillHoldsTheAdvertiserBack() {
        val rig = Rig(own = 0x90, delayMs = 500)
        rig.policy.sighted(phone("AA", 0x82))
        rig.now = 10_001
        rig.policy.linkAccepted(null)
        assertEquals(nothing, rig.at(10_500))
    }

    @Test fun anAcceptedLinkThatClosesBeforeTheAdvertiserWasSeenChangesNothing() {
        val rig = Rig(own = 0x90, delayMs = 500)
        val early = rig.policy.linkAccepted(null)
        rig.now = 1_000
        rig.policy.sighted(phone("AA", 0x82)) // Ready at 11.5 s.
        rig.now = 2_000
        rig.policy.acceptedLinkClosed(early)
        assertEquals(dial(phone("AA", 0x82)), rig.at(11_500))
    }

    @Test fun onlyTheEightNewestAcceptedLinksAreTracked() {
        val rig = Rig(own = 0x90, delayMs = 500)
        val other = phone("AA", 0x82)
        rig.policy.sighted(other)
        val links = (1..12).map { rig.policy.linkAccepted("peer-$it") }
        assertEquals(8, rig.policy.trackedAcceptedLinks())
        assertEquals(nothing, rig.at(20_000))
        rig.now = 30_000
        rig.policy.sighted(other)
        // The four oldest were treated as closed; closing the eight left starts the wait over.
        for (link in links.drop(4)) rig.policy.acceptedLinkClosed(link)
        assertEquals(wait(40_500), rig.poll())
    }

    @Test fun aLinkAcceptedBeforeTheSightingDoesNotSkip() {
        val rig = Rig(own = 0x90, delayMs = 500)
        rig.policy.linkAccepted(null)
        rig.now = 1_000
        rig.policy.sighted(phone("AA", 0x82))
        assertEquals(dial(phone("AA", 0x82)), rig.at(11_500))
    }

    @Test fun aLinkAcceptedWhileTheLowerNumberWaitsToDialDoesNotSkip() {
        // The skip rule is the higher phone's; the lower phone still dials.
        val rig = Rig(own = 0x90, delayMs = 500)
        rig.policy.sighted(phone("AA", 0xa0))
        rig.now = 100
        rig.policy.linkAccepted("BB")
        assertEquals(dial(phone("AA", 0xa0)), rig.at(500))
    }

    @Test fun equalNumbersCountAsTheLowerOne() {
        val rig = Rig(own = 0x90, delayMs = 500)
        val other = phone("AA", 0x90)
        rig.policy.sighted(other)
        assertEquals(wait(500), rig.at(0))
        assertEquals(dial(other), rig.at(500))
    }

    @Test fun aComputerNameIsDialledAtOnce() {
        val rig = Rig(own = 0x90, delayMs = 2_000)
        // Its number is lower than ours; a phone would be waited for, a computer never dials back.
        val computer = BleSighting("CC", 0x82, computer = true)
        rig.policy.sighted(computer)
        assertEquals(dial(computer), rig.at(0))
    }

    @Test fun aComputerNameIsNotSkippedBecauseOfAnAcceptedLink() {
        val rig = Rig(own = 0x90)
        val computer = BleSighting("CC", 0x82, computer = true)
        rig.policy.linkAccepted("CC-other")
        rig.policy.sighted(computer)
        assertEquals(dial(computer), rig.at(0))
    }

    @Test fun aPhoneWithNoFreeDialSeatLeavesTheOtherPhoneToDial() {
        // The lower phone has every dial seat taken. The higher phone sees no accepted link.
        val lower = Rig(own = 0x90, delayMs = 500)
        repeat(lower.budgets.dialledLimit) { lower.budgets.claim(dialled) }
        lower.policy.sighted(phone("HIGHER", 0xa0))
        assertEquals(BleDialPolicy.Decision.Idle(BleDialPolicy.Reason.NO_FREE_DIAL_SEAT), lower.at(5_000))

        val higher = Rig(own = 0xa0, delayMs = 500)
        higher.policy.sighted(phone("LOWER", 0x90))
        assertEquals(wait(10_500), higher.at(0))
        assertEquals(dial(phone("LOWER", 0x90)), higher.at(10_500))
    }

    @Test fun aFreedDialSeatLetsDiallingResume() {
        val rig = Rig(own = 0x90, delayMs = 500)
        val first = rig.budgets.claim(dialled)!!
        repeat(rig.budgets.dialledLimit - 1) { rig.budgets.claim(dialled) }
        rig.policy.sighted(phone("AA", 0xa0))
        assertEquals(BleDialPolicy.Decision.Idle(BleDialPolicy.Reason.NO_FREE_DIAL_SEAT), rig.at(1_000))
        rig.budgets.release(first)
        assertEquals(dial(phone("AA", 0xa0)), rig.at(1_000))
    }

    @Test fun fullAcceptedSeatsDoNotStopDialling() {
        val rig = Rig(own = 0x90, delayMs = 500)
        repeat(rig.budgets.acceptedLimit) { rig.budgets.claim(accepted) }
        rig.policy.sighted(phone("AA", 0xa0))
        assertEquals(dial(phone("AA", 0xa0)), rig.at(500))
    }

    @Test fun theInboundHintHoldsWhileTheLinkIsOpen() {
        val rig = Rig(own = 0x90, delayMs = 300)
        val link = rig.policy.linkAccepted("AA")
        rig.policy.sighted(phone("AA", 0xa0))
        assertEquals(nothing, rig.at(300))
        rig.now = 30_000
        rig.policy.sighted(phone("AA", 0xa0))
        assertEquals("well past 15 s, the link is still open", nothing, rig.poll())
        rig.now = 50_000
        rig.policy.sighted(phone("AA", 0xa0))
        rig.policy.acceptedLinkClosed(link) // Open for 50 s: the hint ends with the link.
        assertEquals(dial(phone("AA", 0xa0)), rig.poll())
    }

    @Test fun theInboundHintLastsFifteenSecondsFromAcceptanceEvenIfTheLinkClosesSooner() {
        val rig = Rig(own = 0x90, delayMs = 300)
        val link = rig.policy.linkAccepted("AA")
        rig.policy.sighted(phone("AA", 0xa0))
        rig.now = 5_000
        rig.policy.acceptedLinkClosed(link)
        assertEquals(wait(15_000), rig.poll())
        assertEquals(wait(15_000), rig.at(14_999))
        assertEquals(dial(phone("AA", 0xa0)), rig.at(15_000))
    }

    @Test fun theInboundHintOnlyCoversTheSameAddress() {
        val rig = Rig(own = 0x90, delayMs = 300)
        rig.policy.linkAccepted("AA")
        rig.policy.sighted(phone("BB", 0xa0))
        assertEquals(dial(phone("BB", 0xa0)), rig.at(300))
    }

    @Test fun theInboundHintLeavesOtherReadyAdvertisersDialable() {
        val rig = Rig(own = 0x90, delayMs = 300)
        rig.policy.sighted(phone("BB", 0xa1))
        rig.policy.linkAccepted("AA")
        rig.policy.sighted(phone("AA", 0xa0)) // The newest, but hinted away.
        assertEquals(dial(phone("BB", 0xa1)), rig.at(300))
    }

    // ---- One dial at a time, seats ---------------------------------------------------------

    @Test fun onlyOneDialRunsAtATime() {
        val rig = Rig(own = 0x90, delayMs = 300)
        rig.policy.sighted(phone("AA", 0xa0))
        rig.policy.sighted(phone("BB", 0xa1))
        val first = rig.nextDial()
        assertEquals(phone("BB", 0xa1), first) // The newest advertiser first.
        assertEquals(BleDialPolicy.Decision.Idle(BleDialPolicy.Reason.DIAL_IN_PROGRESS), rig.poll())
        rig.policy.dialFailed(first.key)
        // The next dial waits one second after a failure, and takes the other advertiser.
        assertEquals(wait(rig.now + 1_000), rig.poll())
        assertEquals(phone("AA", 0xa0), rig.nextDial())
        rig.policy.dialSucceeded(phone("AA", 0xa0).key)
        assertNotEquals(BleDialPolicy.Decision.Idle(BleDialPolicy.Reason.DIAL_IN_PROGRESS), rig.poll())
    }

    @Test fun nothingIsDialledWithoutASighting() {
        val rig = Rig(own = 0x90)
        assertEquals(BleDialPolicy.Decision.Idle(BleDialPolicy.Reason.NOTHING_TO_DIAL), rig.poll())
    }

    @Test fun aRepeatSightingKeepsItsOriginalDelay() {
        val rig = Rig(own = 0x90, delayMs = 2_000)
        rig.policy.sighted(phone("AA", 0xa0))
        rig.now = 1_500
        rig.delayMs = 300 // A new draw would give an earlier time.
        rig.policy.sighted(phone("AA", 0xa0))
        assertEquals(dial(phone("AA", 0xa0)), rig.at(2_000))
    }

    @Test fun resetForgetsEverything() {
        val rig = Rig(own = 0x90)
        rig.policy.sighted(phone("AA", 0xa0))
        rig.policy.linkAccepted("AA")
        rig.policy.reset()
        assertEquals(BleDialPolicy.Decision.Idle(BleDialPolicy.Reason.NOTHING_TO_DIAL), rig.at(10_000))
    }

    // ---- Cooldowns -----------------------------------------------------------------------

    /** Review B-3 through the policy: a failing decoy does not shut out the real peer. */
    @Test fun aFailingDecoyDoesNotShutOutTheRealPeer() {
        val rig = Rig(own = 0x90, delayMs = 300)
        val real = phone("REAL", 0xa0)
        val decoy = phone("DECOY", 0xa1)
        rig.policy.sighted(real)
        val order = mutableListOf<BleSighting>()
        order.add(rig.failNextDial())
        rig.policy.sighted(decoy)
        order.add(rig.failNextDial())
        order.add(rig.nextDial())
        assertEquals(listOf(real, decoy, real), order)
    }

    /** Fails the next dial while the scan keeps reporting `peer`; returns when the dial was made. */
    private fun failWhileSeen(rig: Rig, peer: BleSighting): Long {
        rig.policy.sighted(peer)
        assertEquals(peer, rig.failNextDial())
        return rig.now
    }

    /** A lone advertiser that fails is retried soon, not after the 60 s pause, but ever more slowly. */
    @Test fun aLoneFailingAdvertiserIsRetriedWithGrowingWaits() {
        val rig = Rig(own = 0x90, delayMs = 300)
        val peer = phone("AA", 0xa0)
        rig.keepSeen = peer // The scan keeps seeing it while the waits grow past a minute.
        val times = List(9) { failWhileSeen(rig, peer) }
        assertEquals(300L, times[0])
        // The waits double until they reach the 60 s pause itself: an ended pause is never held back.
        assertEquals(listOf(1L, 2L, 4L, 8L, 16L, 32L, 60L, 60L), times.zipWithNext { a, b -> (b - a) / 1_000 })
    }

    @Test fun aLoneAdvertiserFailingManyTimesNeverTriggersTheBackoff() {
        val rig = Rig(own = 0x90, delayMs = 300)
        rig.keepSeen = phone("AA", 0xa0)
        repeat(12) { failWhileSeen(rig, phone("AA", 0xa0)) }
        assertEquals(0L, rig.policy.status().backoffRemainingMs)
        val failedAt = rig.now
        assertEquals(wait(failedAt + 1_000), rig.poll()) // Any dial waits 1 s after a failure.
        // Then the wait ends with the 60 s pause, well before the 120 s longest paused wait.
        assertEquals(wait(failedAt + BleCooldowns.COOLDOWN_MS), rig.at(failedAt + 1_000))
    }

    /** The long waits are for advertisers that failed. A new one is dialled after its own delay. */
    @Test fun aNewAdvertiserDoesNotWaitForAFailingOne() {
        val rig = Rig(own = 0x90, delayMs = 300)
        val failing = phone("FULL", 0xa0)
        repeat(6) { failWhileSeen(rig, failing) }
        val failedAt = rig.now
        assertEquals(wait(failedAt + 32_000), rig.at(failedAt + 5_000))
        val fresh = phone("NEW", 0xa1)
        rig.policy.sighted(fresh)
        assertEquals(wait(failedAt + 5_300), rig.poll())
        assertEquals(dial(fresh), rig.at(failedAt + 5_300))
    }

    /** E-106: a device that keeps timing out is paused ever longer, so a healthy one goes next. */
    @Test fun aDeviceThatKeepsTimingOutNeverDelaysAHealthyOne() {
        val rig = Rig(own = 0x90, delayMs = 300)
        val dead = phone("DEAD", 0xa0)
        repeat(3) {
            rig.policy.sighted(dead)
            assertEquals(dead, rig.failNextDial(timedOut = true))
        }
        val failedAt = rig.now
        val healthy = phone("OK", 0xa1)
        rig.policy.sighted(healthy)
        assertEquals(healthy, rig.nextDial())
        assertTrue("only the 1 s retry gap waits: ${rig.now - failedAt}", rig.now - failedAt <= 1_000)
    }

    /** E-106: a lone device that keeps timing out is retried at most every 120 s, never faster. */
    @Test fun aDeviceThatKeepsTimingOutAloneIsRetriedAtMostEveryTwoMinutes() {
        val rig = Rig(own = 0x90, delayMs = 300)
        val dead = phone("DEAD", 0xa0)
        rig.keepSeen = dead
        val times = List(10) {
            rig.policy.sighted(dead)
            assertEquals(dead, rig.nextDial())
            val at = rig.now
            rig.policy.dialFailed(dead.key, timedOut = true)
            at
        }
        val gaps = times.zipWithNext { a, b -> (b - a) / 1_000 }
        assertTrue("gaps=$gaps", gaps.takeLast(2).all { it == 120L } && gaps.all { it <= 120L })
        assertEquals(120_000L, BleDialPolicy.PAUSED_RETRY_MAX_MS)
    }

    /** Review F2: a link that lasted clears the advertiser's escalating timeout pause. */
    @Test fun aLinkThatLastsClearsTheAdvertisersTimeoutPause() {
        val rig = Rig(own = 0x90, delayMs = 300)
        val peer = phone("AA", 0xa0)
        rig.keepSeen = peer
        repeat(2) {
            rig.policy.sighted(peer)
            assertEquals(peer, rig.failNextDial(timedOut = true))
        }
        assertEquals("paused 120 s after two timeouts", 1, rig.policy.status().pausedAdvertisers)
        rig.policy.sighted(peer)
        assertEquals(peer, rig.nextDial())
        rig.policy.dialSucceeded(peer.key)
        rig.now += BleDialPolicy.GOOD_LINK_MS
        rig.policy.linkClosed(peer.key) // Lasted 15 s: a good link.
        assertEquals("the good link cleared its pause", 0, rig.policy.status().pausedAdvertisers)
    }

    /** An advertiser whose pause ends earlier than the long wait is dialled when it ends. */
    @Test fun anEndedPauseIsNotHeldBackByTheLongWait() {
        val rig = Rig(own = 0x90, delayMs = 300)
        val early = phone("EARLY", 0xa0)
        val failing = phone("FULL", 0xa1)
        val earlyFailed = failWhileSeen(rig, early) // Paused until 60 s after this.
        rig.policy.linkAccepted("EARLY").let { id -> // Held back for now, so only FULL is tried.
            repeat(5) { failWhileSeen(rig, failing) }
            rig.policy.sighted(early)
            rig.policy.acceptedLinkClosed(id)
        }
        assertTrue(rig.now < earlyFailed + 60_000)
        assertEquals(early, rig.nextDial())
        assertEquals(earlyFailed + 60_000, rig.now)
    }

    @Test fun aLinkThatLastsMakesTheNextRetriesQuickAgain() {
        val rig = Rig(own = 0x90, delayMs = 300)
        val peer = phone("AA", 0xa0)
        repeat(5) { failWhileSeen(rig, peer) }
        rig.policy.sighted(peer)
        rig.policy.dialSucceeded(rig.nextDial().key)
        rig.now += BleDialPolicy.GOOD_LINK_MS
        rig.policy.linkClosed(peer.key)
        val first = failWhileSeen(rig, peer)
        assertEquals(1_000L, failWhileSeen(rig, peer) - first)
    }

    // ---- Global back-off -------------------------------------------------------------------

    private fun rigWithFourAdvertisers(): Rig {
        val rig = Rig(own = 0x90, delayMs = 300)
        sightFour(rig)
        return rig
    }

    /** The scan reports A to D again (an advertiser not seen for 60 s is forgotten). */
    private fun sightFour(rig: Rig) {
        for ((index, name) in listOf("A", "B", "C", "D").withIndex()) rig.policy.sighted(phone(name, 0xa0 + index))
    }

    /** Fails four dials in a row; returns the distinct advertisers dialled. */
    private fun failFour(rig: Rig): Set<String> {
        val names = mutableSetOf<String>()
        repeat(4) { names.add(rig.failNextDial().address) }
        return names
    }

    @Test fun fourDifferentAdvertisersFailingPauseDiallingForThirtySeconds() {
        val rig = rigWithFourAdvertisers()
        val names = failFour(rig)
        assertEquals(setOf("A", "B", "C", "D"), names)
        val failedAt = rig.now
        assertEquals(wait(failedAt + 30_000), rig.poll())
        // A new advertiser seen during the pause is not dialled until it ends.
        rig.policy.sighted(phone("E", 0xb0))
        assertEquals(wait(failedAt + 30_000), rig.at(failedAt + 29_999))
        assertEquals(dial(phone("E", 0xb0)), rig.at(failedAt + 30_000))
    }

    @Test fun threeDifferentAdvertisersFailingDoNotPauseDialling() {
        val rig = rigWithFourAdvertisers()
        repeat(3) { rig.failNextDial() }
        val decision = rig.poll()
        val limit = rig.now + BleDialPolicy.RETRY_GAP_MS
        assertTrue(decision.toString(), decision is BleDialPolicy.Decision.WaitUntil && decision.atMs <= limit)
    }

    @Test fun theBackoffDoublesEachTimeUpToFiveMinutes() {
        val rig = rigWithFourAdvertisers()
        for (expectedSeconds in listOf(30L, 60L, 120L, 240L, 300L, 300L)) {
            sightFour(rig)
            failFour(rig)
            val failedAt = rig.now
            val decision = rig.poll()
            assertEquals("pause after the failures at $failedAt", wait(failedAt + expectedSeconds * 1_000), decision)
            rig.now = (decision as BleDialPolicy.Decision.WaitUntil).atMs
        }
    }

    @Test fun failuresMoreThanSixtySecondsApartDoNotAddUp() {
        val rig = rigWithFourAdvertisers()
        repeat(3) { rig.failNextDial() }
        rig.now += 61_000 // The three earlier failures are out of the window.
        sightFour(rig)
        rig.failNextDial() // A fourth failure, but the earlier ones no longer count.
        val decision = rig.poll()
        val limit = rig.now + BleDialPolicy.RETRY_GAP_MS
        assertTrue(decision.toString(), decision is BleDialPolicy.Decision.WaitUntil && decision.atMs <= limit)
    }

    @Test fun aLinkThatEndsQuicklyCountsAsAFailure() {
        val rig = rigWithFourAdvertisers()
        repeat(4) {
            val target = rig.nextDial()
            rig.policy.dialSucceeded(target.key)
            rig.now += 2_000
            rig.policy.linkClosed(target.key) // Ended 2 s after opening: a failed attempt.
        }
        val decision = rig.poll()
        assertTrue(decision.toString(),
            decision is BleDialPolicy.Decision.WaitUntil && decision.atMs == rig.now + 30_000)
    }

    @Test fun aLinkThatLastsFifteenSecondsResetsTheBackoffWhenItCloses() {
        val rig = rigWithFourAdvertisers()
        failFour(rig)
        rig.now = (rig.poll() as BleDialPolicy.Decision.WaitUntil).atMs // The first pause (30 s) is over.
        val good = rig.nextDial()
        rig.policy.dialSucceeded(good.key)
        rig.now += BleDialPolicy.GOOD_LINK_MS
        rig.policy.linkClosed(good.key) // Lasted 15 s: no pause for it, and the back-off starts over.
        failFour(rig)
        val failedAt = rig.now
        assertEquals("30 s again, not 60 s", wait(failedAt + 30_000), rig.poll())
    }

    @Test fun anOpenLinkThatReachesFifteenSecondsLiftsAPauseAndResetsTheBackoff() {
        val rig = Rig(own = 0x90, delayMs = 300)
        val good = phone("GOOD", 0xb0)
        rig.policy.sighted(good)
        val first = rig.nextDial()
        assertEquals(good, first)
        rig.policy.dialSucceeded(first.key) // Open from t = 300.
        for ((index, name) in listOf("A", "B", "C", "D").withIndex()) rig.policy.sighted(phone(name, 0xa0 + index))
        failFour(rig)
        // The pause is 30 s, but the dialler must wake when the open link has lasted 15 s.
        val good15 = 300 + BleDialPolicy.GOOD_LINK_MS
        assertTrue(rig.now + 30_000 > good15)
        assertEquals(wait(good15), rig.poll())
        assertEquals(wait(good15), rig.at(good15 - 1))
        val lifted = rig.at(good15) as BleDialPolicy.Decision.Dial // The pause is lifted.
        // That moment is over now. Waking for it again would make the dialler spin.
        rig.policy.dialFailed(lifted.sighting.key)
        rig.failNextDial()
        rig.now += BleDialPolicy.RETRY_GAP_MS
        assertEquals("twice the gap after a second failure", wait(rig.now + BleDialPolicy.RETRY_GAP_MS), rig.poll())
    }

    // ---- Links we already hold -----------------------------------------------------------------

    @Test fun anAdvertiserWeAreLinkedToIsNotDialledAgain() {
        val rig = Rig(own = 0x90, delayMs = 300)
        val other = phone("AA", 0xa0)
        rig.policy.sighted(other)
        assertEquals(other, rig.nextDial())
        rig.policy.dialSucceeded(other.key)
        rig.now += 5_000
        rig.policy.sighted(other) // The scan reports it again.
        assertEquals(BleDialPolicy.Decision.Idle(BleDialPolicy.Reason.NOTHING_TO_DIAL), rig.poll())
    }

    @Test fun aLinkThatLastedLongIsDialledAgainAfterANewRandomDelay() {
        val rig = Rig(own = 0x90, delayMs = 300)
        val other = phone("AA", 0xa0)
        rig.policy.sighted(other)
        assertEquals(other, rig.nextDial())
        rig.policy.dialSucceeded(other.key)
        rig.now += 20_000
        rig.policy.linkClosed(other.key)
        assertEquals(wait(rig.now + 300), rig.poll())
        assertEquals(other, rig.nextDial())
    }

    @Test fun aLinkThatEndedQuicklyPausesItsAdvertiser() {
        val rig = Rig(own = 0x90, delayMs = 300)
        val older = phone("X", 0x82) // Higher phone: not ready before t = 10.3 s.
        val newer = phone("Y", 0xa1) // Ready at 0.3 s.
        rig.policy.sighted(older)
        rig.policy.sighted(newer)
        assertEquals(newer, rig.nextDial())
        rig.policy.dialSucceeded(newer.key)
        rig.now = 10_000
        rig.policy.linkClosed(newer.key) // Open for 9.7 s: a failed attempt, paused for 60 s.
        // At 10.3 s both are ready. The newest is Y, but it is paused, so X goes first.
        assertEquals(older, rig.nextDial())
    }

    // ---- Candidates that are no longer seen ------------------------------------------------------

    @Test fun aCandidateNotSeenForSixtySecondsIsForgotten() {
        val rig = Rig(own = 0x90, delayMs = 300)
        val held = List(rig.budgets.dialledLimit) { rig.budgets.claim(dialled)!! }
        rig.policy.sighted(phone("AA", 0xa0)) // Seen at t = 0 only.
        val full = BleDialPolicy.Decision.Idle(BleDialPolicy.Reason.NO_FREE_DIAL_SEAT)
        assertEquals(full, rig.at(59_999))
        assertEquals(full, rig.at(60_000))
        held.forEach { rig.budgets.release(it) }
        assertEquals("it went after 60 s without a sighting", nothing, rig.poll())
    }

    @Test fun aRepeatSightingKeepsACandidateFromExpiring() {
        val rig = Rig(own = 0x90, delayMs = 300)
        val held = List(rig.budgets.dialledLimit) { rig.budgets.claim(dialled)!! }
        rig.policy.sighted(phone("AA", 0xa0))
        rig.now = 50_000
        rig.policy.sighted(phone("AA", 0xa0))
        held.forEach { rig.budgets.release(it) }
        assertEquals(dial(phone("AA", 0xa0)), rig.at(100_000))
    }

    @Test fun aClosedLinkDoesNotCountAsASighting() {
        // E-40 review: a close must not renew the candidate, or an advertiser that stopped
        // advertising but still accepts and drops connections would be redialled for ever.
        val rig = Rig(own = 0x90, delayMs = 300)
        val other = phone("AA", 0xa0) // Seen at t = 0 only.
        rig.policy.sighted(other)
        assertEquals(other, rig.nextDial())
        rig.policy.dialSucceeded(other.key)
        rig.now = 50_000
        rig.policy.linkClosed(other.key) // Lasted long: no pause, a new random delay.
        assertEquals(wait(50_300), rig.poll())
        assertEquals("forgotten 60 s after the last real sighting", nothing, rig.at(60_000))
    }

    @Test fun onlyTheEightNewestAdvertisersAreRemembered() {
        val rig = Rig(own = 0x90, delayMs = 300)
        for (index in 0 until 10) rig.policy.sighted(phone("P$index", 0xa0 + index))
        val dialledNames = mutableListOf<String>()
        repeat(8) { dialledNames.add(rig.failNextDial().address) }
        assertEquals(listOf("P9", "P8", "P7", "P6", "P5", "P4", "P3", "P2"), dialledNames)
    }
}
