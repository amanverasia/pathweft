package org.estudely.pathweft

import org.junit.Assert.assertEquals
import org.junit.Test

/** The grouping of the safety code, the same on every page that shows it. */
class SafetyCodeTest {
    private val groups = listOf("97905", "54661", "04733", "67533", "76027", "88163")

    @Test fun theNodesSpacedCodeGivesSixGroupsOfFive() {
        assertEquals(groups, safetyCodeGroups("97905 54661 04733 67533 76027 88163"))
    }

    @Test fun digitsWithoutSpacesAreGroupedTheSameWay() {
        assertEquals(groups, safetyCodeGroups("979055466104733675337602788163"))
    }
}
