package org.estudely.pathweft

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** D-142 local safety-code mark rules, chat line visibility and the one-notice gate (pure JVM). */
class SafetyCodeMarksTest {
    @Test fun pairingKindDecidesCheckedForInPersonAndUncheckedForLinks() {
        assertEquals(SafetyCodeMarks.State.CHECKED, SafetyCodeMarks.stateForPairingKind("local"))
        assertNull("the repair path skips the 6 digits", SafetyCodeMarks.stateForPairingKind("local_finished"))
        assertEquals(SafetyCodeMarks.State.UNCHECKED, SafetyCodeMarks.stateForPairingKind("internet_finished"))
        assertNull(SafetyCodeMarks.stateForPairingKind("other"))
    }

    @Test fun approvedContactComesOnlyFromASuccessfulReply() {
        val contact = "c".repeat(64)
        val ok = JSONObject().put("ok", true).put("result", JSONObject().put("contact", contact))
        assertEquals(contact, SafetyCodeMarks.approvedContact(ok))
        assertEquals(contact, SafetyCodeMarks.approvedContact(ok, "fallback"))
        val noContact = JSONObject().put("ok", true).put("result", JSONObject())
        assertEquals("", SafetyCodeMarks.approvedContact(noContact))
        assertEquals("fallback", SafetyCodeMarks.approvedContact(noContact, "fallback"))
        val failed = JSONObject().put("ok", false).put("error", "wrong_digits")
        assertEquals("", SafetyCodeMarks.approvedContact(failed, "fallback"))
    }

    @Test fun chatLineShowsOnlyForUncheckedDirectChatsNotClosedForGood() {
        assertTrue(SafetyCodeMarks.chatLineVisible(SafetyCodeMarks.State.UNCHECKED, dismissed = false, group = false))
        assertFalse(SafetyCodeMarks.chatLineVisible(SafetyCodeMarks.State.UNCHECKED, dismissed = true, group = false))
        assertFalse(SafetyCodeMarks.chatLineVisible(SafetyCodeMarks.State.UNCHECKED, dismissed = false, group = true))
        assertFalse(SafetyCodeMarks.chatLineVisible(SafetyCodeMarks.State.CHECKED, dismissed = false, group = false))
        assertFalse("older contacts have no mark", SafetyCodeMarks.chatLineVisible(null, dismissed = false, group = false))
    }

    @Test fun connectedNoticeIsPostedOnlyWhenNoPageForThatContactIsInFront() {
        val contact = "c".repeat(64)
        assertTrue(ChatNotifications.connectedNoticeWanted(contact, null, null, emptySet()))
        assertFalse(ChatNotifications.connectedNoticeWanted(contact, contact, null, emptySet()))
        assertFalse(ChatNotifications.connectedNoticeWanted(contact, null, contact, emptySet()))
        assertFalse(ChatNotifications.connectedNoticeWanted(contact, null, null, setOf(contact)))
        assertTrue(ChatNotifications.connectedNoticeWanted(contact, "other", "other", setOf("other")))
        assertFalse(ChatNotifications.connectedNoticeWanted("", null, null, emptySet()))
    }
}
