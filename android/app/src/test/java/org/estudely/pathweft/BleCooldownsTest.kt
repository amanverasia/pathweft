package org.estudely.pathweft

import org.junit.Assert.*
import org.junit.Test

/**
 * Ports of `crates/pathweft-ble/src/cooldown.rs` tests and of the candidate tests in `bluez.rs`
 * (`a_failing_decoy_does_not_shut_out_an_earlier_real_peer`,
 * `a_lone_failing_advertiser_is_still_retried_every_second`).
 */
class BleCooldownsTest {
    private val start = 5_000L

    @Test fun aPeerWhoseLinkFailedOrEndedQuicklyIsPausedThenTriedAgain() {
        val cooldowns = BleCooldowns<String>()
        // Failed before the channel opened (connect error, bad channel number, timeout).
        assertTrue(cooldowns.linkEnded("a", null, start))
        // Ended soon after opening (a pinned handshake the node refused).
        assertTrue(cooldowns.linkEnded("b", start, start + 10_000))
        val later = start + 10_000
        assertNotNull(cooldowns.remaining("a", later))
        assertNotNull(cooldowns.remaining("b", later))
        assertNull("unknown peers are never paused", cooldowns.remaining("c", later))
        // The pause ends after COOLDOWN_MS.
        assertNull(cooldowns.remaining("a", start + BleCooldowns.COOLDOWN_MS))
        assertNotNull(cooldowns.remaining("b", start + BleCooldowns.COOLDOWN_MS))
        assertNull(cooldowns.remaining("b", start + 10_000 + BleCooldowns.COOLDOWN_MS))
    }

    /** E-106: repeated timeouts pause ever longer; a lasting link clears the count. */
    @Test fun aDeviceThatKeepsTimingOutIsPausedEverLonger() {
        val cooldowns = BleCooldowns<String>()
        var now = start
        for (pause in listOf(60_000L, 120_000L, 240_000L, 480_000L, 480_000L)) {
            assertTrue(cooldowns.linkEnded("a", null, now, timedOut = true))
            assertEquals(pause, cooldowns.remaining("a", now))
            now += pause
        }
        // A refusal (not a timeout) pauses for the plain minute.
        assertTrue(cooldowns.linkEnded("b", null, start))
        assertEquals(BleCooldowns.COOLDOWN_MS, cooldowns.remaining("b", start))
        // A link that lasts clears the timeout count: the next timeout pauses one minute again.
        assertFalse(cooldowns.linkEnded("a", now, now + BleCooldowns.FAILED_LINK_WINDOW_MS))
        val after = now + BleCooldowns.FAILED_LINK_WINDOW_MS
        assertTrue(cooldowns.linkEnded("a", null, after, timedOut = true))
        assertEquals(BleCooldowns.COOLDOWN_MS, cooldowns.remaining("a", after))
    }

    @Test fun constantsMatchTheRustCentral() {
        assertEquals(15_000L, BleCooldowns.FAILED_LINK_WINDOW_MS)
        assertEquals(60_000L, BleCooldowns.COOLDOWN_MS)
        assertEquals(480_000L, BleCooldowns.MAX_TIMEOUT_COOLDOWN_MS)
        assertEquals(32, BleCooldowns.MAX_COOLDOWNS)
        assertEquals(8, BleCandidates.MAX_CANDIDATES)
    }

    @Test fun remainingCountsDownToTheEndOfThePause() {
        val cooldowns = BleCooldowns<String>()
        cooldowns.linkEnded("a", null, start)
        assertEquals(BleCooldowns.COOLDOWN_MS, cooldowns.remaining("a", start))
        assertEquals(BleCooldowns.COOLDOWN_MS - 7_000, cooldowns.remaining("a", start + 7_000))
    }

    @Test fun aLinkThatCarriedTrafficDoesNotPauseItsPeer() {
        val cooldowns = BleCooldowns<String>()
        val opened = start
        assertFalse(cooldowns.linkEnded("a", opened, opened + BleCooldowns.FAILED_LINK_WINDOW_MS))
        assertNull(cooldowns.remaining("a", opened + BleCooldowns.FAILED_LINK_WINDOW_MS))
        // One millisecond short of the window still counts as failed.
        assertTrue(cooldowns.linkEnded("b", opened, opened + BleCooldowns.FAILED_LINK_WINDOW_MS - 1))
    }

    @Test fun manyFailingAdvertisersCannotGrowTheList() {
        val cooldowns = BleCooldowns<String>()
        for (index in 0 until BleCooldowns.MAX_COOLDOWNS * 4) {
            val at = start + index
            assertTrue(cooldowns.linkEnded("peer-$index", null, at))
            assertTrue(cooldowns.size <= BleCooldowns.MAX_COOLDOWNS)
        }
        // The newest failure is always remembered.
        val last = "peer-${BleCooldowns.MAX_COOLDOWNS * 4 - 1}"
        assertNotNull(cooldowns.remaining(last, start + 1_000))
    }

    @Test fun whenFullTheSoonestToExpireIsDroppedFirst() {
        val cooldowns = BleCooldowns<String>()
        for (index in 0 until BleCooldowns.MAX_COOLDOWNS) cooldowns.linkEnded("peer-$index", null, start + index)
        cooldowns.linkEnded("new", null, start + 100)
        assertNull("the oldest pause went first", cooldowns.remaining("peer-0", start + 101))
        assertNotNull(cooldowns.remaining("peer-1", start + 101))
        assertNotNull(cooldowns.remaining("new", start + 101))
        // A peer that is already remembered renews its pause and evicts nobody.
        cooldowns.linkEnded("peer-1", null, start + 200)
        assertNotNull(cooldowns.remaining("peer-2", start + 201))
        assertEquals(BleCooldowns.MAX_COOLDOWNS, cooldowns.size)
    }

    @Test fun theCandidateBookKeepsTheEightNewestAdvertisers() {
        val book = BleCandidates<Int>()
        for (value in 1..8) assertNull(book.saw(value))
        assertEquals(8, book.size)
        assertEquals("the oldest is forgotten", 1, book.saw(9))
        assertEquals(8, book.size)
        assertFalse(1 in book)
        assertEquals(listOf(2, 3, 4, 5, 6, 7, 8, 9), book.all())
        // Seeing a known advertiser again makes it the newest and forgets nobody.
        assertNull(book.saw(3))
        assertEquals(listOf(2, 4, 5, 6, 7, 8, 9, 3), book.all())
    }

    @Test fun bestIsTheNewestAdvertiserThatIsNotPaused() {
        val cooldowns = BleCooldowns<Int>()
        val book = BleCandidates<Int>()
        assertNull(book.best(cooldowns, start))
        book.saw(1); book.saw(2); book.saw(3)
        assertEquals(3, book.best(cooldowns, start))
        cooldowns.linkEnded(3, null, start)
        assertEquals(2, book.best(cooldowns, start + 1))
        cooldowns.linkEnded(2, null, start + 1)
        assertEquals(1, book.best(cooldowns, start + 2))
    }

    @Test fun whenEveryAdvertiserIsPausedTheOneWhosePauseEndsFirstIsChosen() {
        val cooldowns = BleCooldowns<Int>()
        val book = BleCandidates<Int>()
        book.saw(1); book.saw(2); book.saw(3)
        cooldowns.linkEnded(2, null, start)
        cooldowns.linkEnded(1, null, start + 10)
        cooldowns.linkEnded(3, null, start + 20)
        assertEquals(2, book.best(cooldowns, start + 30))
        // Equal pauses go to the older advertiser.
        val tied = BleCooldowns<Int>()
        val tiedBook = BleCandidates<Int>()
        tiedBook.saw(1); tiedBook.saw(2)
        tied.linkEnded(1, null, start)
        tied.linkEnded(2, null, start)
        assertEquals(1, tiedBook.best(tied, start + 1))
    }

    @Test fun bestLeavesOutCandidatesThatAreNotEligible() {
        val cooldowns = BleCooldowns<Int>()
        val book = BleCandidates<Int>()
        book.saw(1); book.saw(2)
        assertEquals(1, book.best(cooldowns, start) { it != 2 })
        assertNull(book.best(cooldowns, start) { false })
    }

    /** Review B-3: a real peer fails once, then a decoy that always fails appears. */
    @Test fun aFailingDecoyDoesNotShutOutAnEarlierRealPeer() {
        val cooldowns = BleCooldowns<Int>()
        val book = BleCandidates<Int>()
        val attempts = mutableListOf<Int>()
        var now = start
        book.saw(128)
        // The real peer is dialled and fails once; then the decoy shows up.
        attempts.add(book.best(cooldowns, now)!!)
        cooldowns.linkEnded(128, null, now)
        now += 1_000
        book.saw(200)
        // The decoy is the newest advertiser that is not paused.
        attempts.add(book.best(cooldowns, now)!!)
        cooldowns.linkEnded(200, null, now)
        now += 1_000
        // Both are paused: the one whose pause ends first is the real peer.
        attempts.add(book.best(cooldowns, now)!!)
        assertEquals(listOf(128, 200, 128), attempts)
    }

    /** A lone advertiser that fails is still retried at the normal pace, not after the 60 s pause. */
    @Test fun aLoneFailingAdvertiserIsStillRetriedEverySecond() {
        val cooldowns = BleCooldowns<Int>()
        val book = BleCandidates<Int>()
        book.saw(128)
        var now = start
        var attempts = 0
        while (true) {
            val target = book.best(cooldowns, now)
            assertEquals(128, target)
            attempts += 1
            if (attempts > 5) break
            cooldowns.linkEnded(128, null, now)
            now += 1_000
        }
        assertEquals(6, attempts)
        assertTrue(now - start < 10_000)
    }
}
