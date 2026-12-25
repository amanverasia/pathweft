package org.estudely.pathweft

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.File

class TermsTest {
    @Test fun aReportSaysWhomItIsAboutAndWhichVersionsAreUsed() {
        assertEquals("About: person abc\nPathweft 0.2.0, Android 17", Terms.reportDetails("person abc", "0.2.0", "17"))
        assertEquals("Pathweft 0.2.0, Android 17", Terms.reportDetails(null, "0.2.0", "17"))
    }

    @Test fun termsVersionIsTwo() {
        assertEquals(2, Terms.VERSION)
    }

    /** They are read without internet. scripts/app_texts.py --check compares them with the website in a release build. */
    @Test fun bothTextsAreInTheAppAndNameTheAddressForReports() {
        // testing telemetry (D-118)
        for ((name, sentence) in mapOf(
            "terms" to "Internal test versions require sealed technical diagnostics",
            "privacy" to "In internal test versions, testing data is required and turns on after you agree",
        )) {
            val text = File("src/main/assets/$name.html").readText()
            assertTrue(name, sentence in text && "mailto:${Terms.CONTACT}" in text)
            if (name == "privacy") assertTrue(sentence,
                "contacts you already added" in text && "by themselves inside your encrypted chat" in text &&
                    "ends internet chat for one person" in text &&
                    "Test direct connections" in text &&
                    "Delete my sent results" in text)
            if (name == "terms") assertTrue("children clause",
                "Anything that sexualises, exploits or endangers children." in text)
            assertFalse("a gap is left in $name", "{{" in text)
        }
        val privacy = File("src/main/assets/privacy.html").readText()
        assertTrue("children exception", "internal test builds send only the technical testing data described above" in privacy)
        assertTrue("rights exception", "Delete my sent results" in privacy)
    }
}
