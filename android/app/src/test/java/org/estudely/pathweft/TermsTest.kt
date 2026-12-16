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

    /** They are read without internet. scripts/app_texts.py --check compares them with the website in a release build. */
    @Test fun bothTextsAreInTheAppAndNameTheAddressForReports() {
        for ((name, sentence) in mapOf("terms" to "Anything that sexualises, exploits or endangers children.", "privacy" to "The app does not send us anything.")) {
            val text = File("src/main/assets/$name.html").readText()
            assertTrue(name, sentence in text && "mailto:${Terms.CONTACT}" in text)
            assertFalse("a gap is left in $name", "{{" in text)
        }
    }
}
