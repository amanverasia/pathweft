package org.estudely.pathweft

import org.junit.Assert.*
import org.junit.Test

class ContactsTest {
    private val alice = "a".repeat(128)
    private val bob = "b".repeat(128)
    private val impostor = "c".repeat(128)

    @Test fun newKeyIsAddedWithoutReorderingOrReplacingExistingContacts() {
        assertEquals(Contacts.Decision.New, Contacts.decide(listOf(alice), mapOf(alice to "alice"), bob, "bob"))
        assertEquals(listOf(alice, bob), Contacts.withContact(listOf(alice), bob))
        assertEquals(listOf(alice), Contacts.withContact(listOf(alice), alice))
    }

    @Test fun existingKeyIsReportedNotDuplicated() {
        assertEquals(Contacts.Decision.AlreadyContact, Contacts.decide(listOf(alice), emptyMap(), alice, "alice"))
    }

    @Test fun sameNameWithDifferentKeyIsFlaggedAndNeverReplaces() {
        val decision = Contacts.decide(listOf(alice), mapOf(alice to "alice"), impostor, "alice")
        assertEquals(Contacts.Decision.NameConflict(alice), decision)
        assertEquals(listOf(alice, impostor), Contacts.withContact(listOf(alice), impostor))
    }

    @Test fun aNameThatOnlyLooksTheSameIsFlaggedToo() {
        val names = mapOf(alice to "Alice", bob to "Tamara_5")
        for ((card, existing) in listOf("A1ice" to alice, "AL-ICE" to alice, "a_lice" to alice, "Tarnara-5" to bob, "tamaraS" to bob))
            assertEquals(card, Contacts.Decision.NameConflict(existing), Contacts.decide(listOf(alice, bob), names, impostor, card))
        for (card in listOf("Alicia", "Alice2", "Alex", "Tamara", "Tamara_6"))
            assertEquals(card, Contacts.Decision.New, Contacts.decide(listOf(alice, bob), names, impostor, card))
    }

    @Test fun accentsAreNotEnoughToTellNamesApartButSymbolsAre() {
        fun similar(existing: String, name: String) =
            Contacts.similar(listOf(alice), mapOf(alice to existing), bob, name) == alice
        assertTrue(similar("Zoë", "Zoe"))
        assertTrue(similar("😀", "😀"))
        assertTrue(similar("- -", "- -"))
        assertFalse(similar("- -", "Zoe"))
        assertFalse(similar("Anna 😀", "Anna 🎈"))
        assertFalse(similar("राम", "रमा"))
    }

    @Test fun staleNameOfARemovedContactIsNotAConflict() {
        assertEquals(Contacts.Decision.New, Contacts.decide(emptyList(), mapOf(alice to "alice"), impostor, "alice"))
    }

    @Test fun theNameOnACardFollowsTheCardRule() {
        assertEquals("Alex-V", Contacts.cardName("  Alex   V "))
        for (name in listOf("", "Alex", "a_b-9", "x".repeat(32))) assertTrue(name, Contacts.cardNameAllowed(name))
        for (name in listOf("José", "a/b", "a.b", " ", "x".repeat(33))) assertFalse(name, Contacts.cardNameAllowed(name))
    }

    @Test fun aNameForAContactIsOneReadableLine() {
        assertEquals("Alice B", Contacts.label(" Alice\nB\u202E "))
        assertEquals("Zoë", Contacts.label("Zoë"))
        assertNull(Contacts.label(" \u200B\n"))
    }

    @Test fun twoContactsCannotHaveTheSameName() {
        val names = mapOf(alice to "Alice", impostor to "Gone")
        fun taken(key: String, label: String) = Contacts.similar(listOf(alice, bob), names, key, label) != null
        assertTrue(taken(bob, "Alice"))
        assertTrue(taken(bob, "alice"))
        assertFalse("its own name", taken(alice, "Alice"))
        assertFalse("no longer a contact", taken(bob, "Gone"))
        assertTrue("it looks the same", taken(bob, "A1ice"))
        assertFalse(taken(bob, "Bob"))
    }

    @Test fun adviceSaysToCompareOutsidePathweft() {
        assertTrue(Contacts.codeAdvice().contains("never over Pathweft"))
    }
}
