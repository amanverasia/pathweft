package org.estudely.pathweft

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.w3c.dom.Element
import java.io.File
import java.time.ZoneId
import java.util.Locale
import javax.xml.parsers.DocumentBuilderFactory

class OneSidedMarksTest {
    private val key = "a".repeat(128)
    private val otherKey = "b".repeat(128)
    private val contact = "c".repeat(64)
    private val otherContact = "d".repeat(64)

    @Test fun nativeOneSidedRowsGiveTheBadge() {
        val native = listOf(OneSidedContact(contact = contact, publicKey = key, name = "Ravi", since = 10))
        assertTrue(OneSidedMarks.isOneSided(key, contact, native))
        assertTrue(OneSidedMarks.isOneSided(null, contact, native))
        assertTrue(OneSidedMarks.isOneSided(key, null, native))
        assertFalse(OneSidedMarks.isOneSided(otherKey, otherContact, native))
        assertFalse(OneSidedMarks.isOneSided(null, null, native))
        // The badge text is exactly the same in pair.xml and person.xml.
        assertEquals(oneString("pair.xml", "pair_one_sided_badge"), oneString("person.xml", "person_one_sided_badge"))
        assertEquals("One-sided until they scan you", oneString("person.xml", "person_one_sided_badge"))
    }

    private fun oneString(file: String, name: String): String {
        val root = DocumentBuilderFactory.newInstance().newDocumentBuilder()
            .parse(File("src/main/res/values/$file")).documentElement
        for (i in 0 until root.childNodes.length) {
            val node = root.childNodes.item(i) as? Element ?: continue
            if (node.tagName == "string" && node.getAttribute("name") == name) return node.textContent
        }
        error("Datasource missing $file $name")
    }

    @Test fun personPageAndContactListShowTheSameBadge() {
        val times = NetworkTimes(ZoneId.of("UTC"), Locale.ENGLISH, is24Hour = true)
        val id = "1".repeat(64)
        val input = PersonInput(
            id = id, known = PersonInput.Known(key, "Ravi", blocked = false), running = false,
            nowMs = 0L, times = times, oneSided = true,
        )
        val screen = PersonModel.build(input, PersonXmlTexts, PageXmlTexts)
        val note = screen.items.filterIsInstance<PersonItem.Note>().single { it.key == "one_sided" }
        assertEquals("One-sided until they scan you", note.text)
        assertEquals(PersonTone.ATTENTION, note.tone)
        val sections = ContactBlocks.Sections(listOf(ContactBlocks.Entry(id, key, "Ravi", false, false)), emptyList())
        val items = PersonModel.people(sections, null, PersonXmlTexts, flow = { k, c ->
            ContactFlow.status(k, c, PairStatus(null, false, null, null, emptyList(), emptyList(),
                listOf(OneSidedContact(contact, key, "Ravi", 1)), emptyList()))
        })
        val person = items.filterIsInstance<PersonModel.PeopleItem.Person>().single()
        assertEquals("One-sided until they scan you", person.text)
        assertTrue(person.attention)
        assertTrue(person.description.contains("One-sided until they scan you"))
        val plain = PersonModel.people(sections, null, PersonXmlTexts).filterIsInstance<PersonModel.PeopleItem.Person>().single()
        assertEquals(null, plain.text)
        assertFalse(plain.attention)
    }
}
