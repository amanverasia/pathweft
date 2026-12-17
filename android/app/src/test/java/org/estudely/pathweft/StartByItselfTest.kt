package org.estudely.pathweft

import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** "Start by itself": whether the phone restarted since the last look. */
class StartByItselfTest {
    private fun boot(count: Int, startedMs: Long) = StartByItself.Boot(count, startedMs)

    @Test fun androidsCountOfBootsDecides() {
        assertFalse(StartByItself.isNewBoot(boot(7, 1_000_000), boot(7, 9_000_000)))
        assertTrue(StartByItself.isNewBoot(boot(7, 1_000_000), boot(8, 1_000_000)))
    }

    /** Without a count on either side, the clock decides, and a clock that was set again a little does not count. */
    @Test fun withoutACountTheClockDecides() {
        val slack = StartByItself.SLACK_MS
        assertFalse(StartByItself.isNewBoot(boot(-1, 1_000_000), boot(-1, 1_000_000 + slack)))
        assertTrue(StartByItself.isNewBoot(boot(-1, 1_000_000), boot(-1, 1_000_001 + slack)))
        assertTrue(StartByItself.isNewBoot(boot(7, 1_000_000), boot(-1, 1_000_001 + slack)))
        assertFalse(StartByItself.isNewBoot(boot(-1, 1_000_000), boot(7, 1_000_000 - slack)))
    }
}
