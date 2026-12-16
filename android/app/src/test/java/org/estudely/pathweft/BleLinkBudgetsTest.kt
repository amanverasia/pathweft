package org.estudely.pathweft

import org.junit.Assert.*
import org.junit.Test

class BleLinkBudgetsTest {
    private val accepted = BleLinkBudgets.Origin.ACCEPTED
    private val dialled = BleLinkBudgets.Origin.DIALLED

    @Test fun defaultsAreTwoAcceptedAndTwoDialled() {
        val budgets = BleLinkBudgets()
        assertEquals(2, budgets.acceptedLimit)
        assertEquals(2, budgets.dialledLimit)
        assertEquals(2, budgets.free(accepted))
        assertEquals(2, budgets.free(dialled))
        assertEquals(0, budgets.total())
    }

    @Test fun fillingTheAcceptedBudgetLeavesTheDialledOneUsable() {
        val budgets = BleLinkBudgets()
        assertNotNull(budgets.claim(accepted))
        assertNotNull(budgets.claim(accepted))
        assertNull("only two accepted links", budgets.claim(accepted))
        assertEquals(0, budgets.free(accepted))
        assertEquals(2, budgets.free(dialled))
        assertNotNull(budgets.claim(dialled))
        assertNotNull(budgets.claim(dialled))
        assertNull("only two dialled links", budgets.claim(dialled))
        assertEquals(4, budgets.total())
    }

    @Test fun fillingTheDialledBudgetLeavesTheAcceptedOneUsable() {
        val budgets = BleLinkBudgets()
        budgets.claim(dialled); budgets.claim(dialled)
        assertNull(budgets.claim(dialled))
        assertNotNull(budgets.claim(accepted))
        assertEquals(1, budgets.free(accepted))
        assertEquals(1, budgets.used(accepted))
        assertEquals(2, budgets.used(dialled))
    }

    @Test fun releasingASeatFreesOnlyItsOwnBudgetAndOnlyOnce() {
        val budgets = BleLinkBudgets()
        val first = budgets.claim(accepted)!!
        val second = budgets.claim(accepted)!!
        val dial = budgets.claim(dialled)!!
        assertTrue(budgets.release(first))
        assertFalse("a late second release frees nothing", budgets.release(first))
        assertEquals(1, budgets.free(accepted))
        assertEquals(1, budgets.free(dialled))
        val replacement = budgets.claim(accepted)!!
        assertFalse("the old ticket cannot release the replacement", budgets.release(first))
        assertNull(budgets.claim(accepted))
        assertTrue(budgets.release(second))
        assertTrue(budgets.release(replacement))
        assertTrue(budgets.release(dial))
        assertEquals(0, budgets.total())
    }

    @Test fun limitsMustFitTheSlotPool() {
        assertNotNull(BleLinkBudgets(1, 3))
        assertNotNull(BleLinkBudgets(0, 1))
        assertNotNull(BleLinkBudgets(4, 0))
        assertThrows(IllegalArgumentException::class.java) { BleLinkBudgets(0, 0) }
        assertThrows(IllegalArgumentException::class.java) { BleLinkBudgets(3, 2) }
        assertThrows(IllegalArgumentException::class.java) { BleLinkBudgets(-1, 2) }
    }
}
