package org.estudely.pathweft

import org.junit.Assert.*
import org.junit.Test

class BleLinkBudgetsTest {
    private val accepted = BleLinkBudgets.Origin.ACCEPTED
    private val dialled = BleLinkBudgets.Origin.DIALLED

    @Test fun defaultsAreThreeAcceptedAndThreeDialledInSix() {
        val budgets = BleLinkBudgets()
        assertEquals(3, budgets.acceptedLimit)
        assertEquals(3, budgets.dialledLimit)
        assertEquals(3, budgets.free(accepted))
        assertEquals(3, budgets.free(dialled))
        assertEquals(0, budgets.total())
    }

    @Test fun fillingTheAcceptedBudgetLeavesTheDialledOneUsable() {
        val budgets = BleLinkBudgets()
        repeat(3) { assertNotNull(budgets.claim(accepted)) }
        assertNull("only three places stay for accepted links", budgets.claim(accepted))
        assertEquals(0, budgets.free(accepted))
        assertEquals(3, budgets.free(dialled))
        repeat(3) { assertNotNull(budgets.claim(dialled)) }
        assertNull("only three dialled links", budgets.claim(dialled))
        assertEquals(6, budgets.total())
    }

    @Test fun fillingTheDialledBudgetLeavesTheAcceptedOneUsable() {
        val budgets = BleLinkBudgets()
        repeat(3) { budgets.claim(dialled) }
        assertNull(budgets.claim(dialled))
        assertNotNull(budgets.claim(accepted))
        assertEquals(2, budgets.free(accepted))
        assertEquals(1, budgets.used(accepted))
        assertEquals(3, budgets.used(dialled))
    }

    @Test fun releasingASeatFreesOnlyItsOwnBudgetAndOnlyOnce() {
        val budgets = BleLinkBudgets()
        val first = budgets.claim(accepted)!!
        val second = budgets.claim(accepted)!!
        val dial = budgets.claim(dialled)!!
        assertTrue(budgets.release(first))
        assertFalse("a late second release frees nothing", budgets.release(first))
        assertEquals(2, budgets.free(accepted))
        assertEquals(2, budgets.free(dialled))
        val replacement = budgets.claim(accepted)!!
        assertFalse("the old ticket cannot release the replacement", budgets.release(first))
        val third = budgets.claim(accepted)!!
        assertNull("accepted places are full again", budgets.claim(accepted))
        assertTrue(budgets.release(third))
        assertTrue(budgets.release(second))
        assertTrue(budgets.release(replacement))
        assertTrue(budgets.release(dial))
        assertEquals(0, budgets.total())
    }

    private fun budgets(total: Int, keptAccepted: Int, keptDialled: Int) =
        BleLinkBudgets(BleLinkLimits(total, keptAccepted, keptDialled))

    @Test fun sharedPlacesKeepSomeForEachDirection() {
        val budgets = budgets(8, 2, 2)
        repeat(6) { assertNotNull(budgets.claim(accepted)) }
        assertNull("two places stay for dialled links", budgets.claim(accepted))
        assertEquals(2, budgets.free(dialled))
        val first = budgets.claim(dialled)!!
        assertNotNull(budgets.claim(dialled))
        assertNull("the total is full", budgets.claim(dialled))
        assertEquals(8, budgets.total())
        budgets.release(first)
        assertEquals(1, budgets.free(dialled))
        assertEquals("accepted links are at their limit", 0, budgets.free(accepted))
    }

    @Test fun eitherDirectionMayUseThePlacesThatNobodyNeedsToBeKept() {
        val budgets = budgets(8, 2, 2)
        repeat(6) { assertNotNull(budgets.claim(dialled)) }
        assertNull(budgets.claim(dialled))
        assertEquals(2, budgets.free(accepted))
    }

    @Test fun theDialCeilingHoldsBackDiallingButNeverAnIncomingLink() {
        val budgets = budgets(12, 2, 2)
        repeat(5) { budgets.claim(accepted) }
        budgets.setDialCeiling(5)
        assertEquals(0, budgets.free(dialled))
        assertNull(budgets.claim(dialled))
        assertNotNull(budgets.claim(accepted))
        budgets.setDialCeiling(null)
        assertEquals(6, budgets.free(dialled))
    }

    @Test fun limitsMustFit() {
        assertNotNull(budgets(4, 1, 3))
        assertNotNull(budgets(1, 0, 0))
        assertNotNull(budgets(BleLinkLimits.MAX_TOTAL, 8, 8))
        assertThrows(IllegalArgumentException::class.java) { budgets(0, 0, 0) }
        assertThrows(IllegalArgumentException::class.java) { budgets(4, 3, 2) }
        assertThrows(IllegalArgumentException::class.java) { budgets(4, -1, 2) }
        assertThrows(IllegalArgumentException::class.java) { budgets(BleLinkLimits.MAX_TOTAL + 1, 2, 2) }
    }

    /** E-100: the test numbers count in debug builds only. */
    @Test fun aReleaseBuildIgnoresSavedNumbers() {
        assertEquals(BleLinkLimits(8, 2, 2), BleLinkLimits.resolve(true, 8, 2, 2))
        assertEquals(BleLinkLimits.SHIPPED, BleLinkLimits.resolve(false, 8, 2, 2))
        assertEquals(BleLinkLimits.SHIPPED, BleLinkLimits.resolve(true, null, 1, 1))
        assertEquals(BleLinkLimits(8, 3, 3), BleLinkLimits.resolve(true, 8, null, null))
        assertEquals(BleLinkLimits.SHIPPED, BleLinkLimits.resolve(true, 3, 2, 2))
        assertEquals(6, BleLinkLimits.SHIPPED.total)
        assertEquals(3, BleLinkLimits.SHIPPED.maxAccepted)
        assertEquals(3, BleLinkLimits.SHIPPED.maxDialled)
    }
}
