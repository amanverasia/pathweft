package org.estudely.pathweft

import org.estudely.pathweft.DirectWifiBudget.Kind
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import java.util.concurrent.CountDownLatch
import java.util.concurrent.atomic.AtomicInteger

class DirectWifiBudgetTest {
    @Test fun enforcesSharedFourSeatCapAndThreeDirectCapInBothOrders() {
        val budget = DirectWifiBudget(maxTotal = 4, maxDirect = 3)
        assertTrue(budget.tryReserve("p2p:slot:p2p:1", Kind.DIRECT))
        assertTrue(budget.tryReserve("p2p:slot:p2p:2", Kind.DIRECT))
        assertTrue(budget.tryReserve("p2p:slot:p2p:3", Kind.DIRECT))
        assertFalse("max 3 direct", budget.tryReserve("p2p:slot:p2p:4", Kind.DIRECT))
        // One remaining shared seat fits Aware (including pending setup), then 5th is rejected.
        assertTrue(budget.tryReserve("aware:in:a1", Kind.AWARE))
        assertFalse("max 4 total", budget.tryReserve("aware:out:a2", Kind.AWARE))
        assertEquals(0, budget.availableFor(Kind.AWARE))
        assertEquals(0, budget.availableFor(Kind.DIRECT))

        // Promoting aware:in:a1 to aware:slot:aware:1 keeps total == 4 without double-counting.
        assertTrue(budget.promote("aware:in:a1", "aware:slot:aware:1", Kind.AWARE))
        assertEquals(4, budget.totalCount())
        assertEquals(1, budget.count(Kind.AWARE))
        assertEquals(3, budget.count(Kind.DIRECT))
        assertFalse(budget.tryReserve("aware:in:a3", Kind.AWARE))

        // Idempotent repeat of same token + kind succeeds; mismatched kind is rejected.
        assertTrue(budget.tryReserve("aware:slot:aware:1", Kind.AWARE))
        assertFalse(budget.tryReserve("aware:slot:aware:1", Kind.DIRECT))

        // Releasing a direct slot frees capacity for Aware; releaseAll(AWARE) leaves DIRECT intact.
        budget.release("p2p:slot:p2p:3")
        assertTrue(budget.tryReserve("aware:out:a2", Kind.AWARE))
        assertEquals(4, budget.totalCount())
        budget.releaseAll(Kind.AWARE)
        assertEquals(2, budget.totalCount())
        assertEquals(0, budget.count(Kind.AWARE))
        assertEquals(2, budget.count(Kind.DIRECT))
        assertEquals(1, budget.availableFor(Kind.DIRECT))
        assertEquals(2, budget.availableFor(Kind.AWARE))
    }

    @Test fun simultaneousReservationsFromBothTransportsNeverExceedFourSeats() {
        val budget = DirectWifiBudget(maxTotal = 4, maxDirect = 3)
        val threads = 8
        val start = CountDownLatch(1)
        val done = CountDownLatch(threads)
        val wins = AtomicInteger(0)
        for (i in 0 until threads) {
            val kind = if (i % 2 == 0) Kind.AWARE else Kind.DIRECT
            Thread {
                start.await()
                if (budget.tryReserve("t:$i", kind)) wins.incrementAndGet()
                done.countDown()
            }.start()
        }
        start.countDown()
        done.await()
        assertEquals(4, wins.get())
        assertEquals(4, budget.totalCount())
        assertTrue(budget.count(Kind.DIRECT) <= 3)
    }
}
