package org.estudely.pathweft

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** One long text rings once (item 5): the clock is controlled by the test. */
class RingGateTest {
    private val personal = ChatKey("contact-a", false)
    private val other = ChatKey("contact-b", false)
    private val group = ChatKey("group-a", true)

    /** Test helper: peek, and record the ring as a posted notice would. */
    private fun RingGate.ringing(key: ChatKey, nowMs: Long): Boolean {
        val yes = wouldRing(key, nowMs)
        if (yes) record(key, nowMs)
        return yes
    }

    @Test fun peekingAloneNeverSilencesTheNextMessage() {
        val gate = RingGate()
        assertTrue(gate.wouldRing(personal, 1_000))
        assertTrue("a peek without a post records nothing", gate.wouldRing(personal, 1_001))
        gate.record(personal, 2_000)
        assertFalse(gate.wouldRing(personal, 6_999))
        assertTrue(gate.wouldRing(personal, 7_000))
    }

    @Test fun theSameChatRingsOnceWithinFiveSeconds() {
        val gate = RingGate()
        assertTrue(gate.ringing(personal, 1_000))
        assertFalse(gate.ringing(personal, 1_001))
        assertFalse(gate.ringing(personal, 5_999))
        assertTrue("rings again at 5 seconds", gate.ringing(personal, 6_000))
        assertFalse(gate.ringing(personal, 10_999))
        assertTrue(gate.ringing(personal, 11_000))
    }

    @Test fun anotherChatStillRings() {
        val gate = RingGate()
        assertTrue(gate.ringing(personal, 0))
        assertTrue("a message from another chat rings", gate.ringing(other, 100))
        assertTrue("and a group rings too", gate.ringing(group, 200))
        assertFalse(gate.ringing(other, 300))
        assertFalse(gate.ringing(group, 400))
        assertEquals(5_000L, RingGate.WINDOW_MS)
    }

    @Test fun aGroupAndAPersonWithTheSameIdAreDifferentChats() {
        val gate = RingGate()
        assertTrue(gate.ringing(ChatKey("same", false), 0))
        assertTrue(gate.ringing(ChatKey("same", true), 10))
    }
}
