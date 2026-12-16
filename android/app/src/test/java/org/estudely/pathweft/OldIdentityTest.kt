package org.estudely.pathweft

import org.junit.Assert.*
import org.junit.Test

class OldIdentityTest {
    @Test fun recognisesTheBridgeErrorForAnOldSingleKeyIdentity() {
        val bridge = "old single-key identity: create a new one with `pathweft identity new` (set the old files aside first)"
        assertTrue(OldIdentity.isOldIdentityError(bridge))
        // Errors reach the app with context in front of the message.
        assertTrue(OldIdentity.isOldIdentityError("open identity: $bridge"))
    }

    @Test fun otherErrorsAreNotAnOldIdentity() {
        assertFalse(OldIdentity.isOldIdentityError(null))
        assertFalse(OldIdentity.isOldIdentityError(""))
        assertFalse(OldIdentity.isOldIdentityError("identity file must be private (mode 0600)"))
        assertFalse(OldIdentity.isOldIdentityError("public keys are now 128 hex characters (two keys); re-add this contact from a new card"))
    }

    @Test fun onlyTheFolderNameOfTheArchiveIsShown() {
        assertEquals("old-identity-2026-11-19",
            OldIdentity.folderName("/data/user/0/com.pathweft.app/files/pathweft/old-identity-2026-11-19"))
        assertEquals("old-identity-2026-11-19-2", OldIdentity.folderName("/files/pathweft/old-identity-2026-11-19-2/"))
        assertEquals("old-identity-2026-11-19", OldIdentity.folderName("old-identity-2026-11-19"))
    }

    @Test fun contactsTheBridgeCannotResolveKeepTheRustMessage() {
        val message = "public keys are now 128 hex characters (two keys); re-add this contact from a new card"
        val good = ContactChoices.Entry("k".repeat(128), "i".repeat(64), null)
        val old = ContactChoices.Entry("o".repeat(64), null, message)
        val split = ContactChoices.split(listOf(old, good))
        assertEquals(listOf(good), split.usable)
        assertEquals(message, split.problem)
        assertNull(ContactChoices.split(listOf(good)).problem)
        assertEquals(emptyList<ContactChoices.Entry>(), ContactChoices.split(listOf(old)).usable)
        assertEquals("Unusable contact", ContactChoices.split(listOf(ContactChoices.Entry("x", null, null))).problem)
    }
}
