package org.estudely.pathweft

import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test

class InviteLifetimeTest {
    private val invite = JSONObject("""{"id":"one","expires":100}""")
    private val active = JSONObject("""{"invites":[{"id":"one","expires":100}]}""")

    @Test fun expiresAtTheExactDeadlineEvenWithCachedStatus() {
        assertTrue(invite.inviteActive(active, 99))
        assertFalse(invite.inviteActive(active, 100))
        assertFalse(invite.inviteActive(active, 101))
    }

    @Test fun restoredInviteNeedsItsOwnActiveRecord() {
        assertFalse(invite.inviteActive(JSONObject(), 99))
        assertFalse(invite.inviteActive(JSONObject("""{"invites":[]}"""), 99))
        assertFalse(invite.inviteActive(JSONObject("""{"invites":[{"id":"two","expires":100}]}"""), 99))
        assertFalse(invite.inviteActive(JSONObject("""{"invites":[{"id":"one","expires":101}]}"""), 99))
    }

    @Test fun cleanupRequiresBothOriginalCopyAndExactText() {
        val copy = InviteCopy("one", 100, "example")
        val later = InviteCopy("one", 100, "example")
        assertTrue(copy.matches(copy.marker, "example"))
        assertFalse(copy.matches(null, "example"))
        assertFalse(copy.matches(later.marker, "example"))
        assertFalse(copy.matches(copy.marker, null))
        assertFalse(copy.matches(copy.marker, "example "))
    }
}
