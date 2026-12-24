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
        // delivery check (D-94)
        val privacySentence = "Nothing, unless you are a tester and turn on “Help test delivery”: then your phone sends test messages to other testers who turned it on, by itself and when you tap Send a test message now. Once a day, or when you tap Send the results now, it sends us when each test message was due, left and arrived, a running number for each test message, which way it went, how often it was tried and why it failed, whether you sent it with the button, and the test numbers of both phones, with your phone model, Android version, app version and time zone, when Pathweft started, and when internet chat could or could not use your connection, and why, encrypted, under a random number, never your messages, names or keys; Cloudflare stores them for us and sees your IP address; kept for 90 days."
        for ((name, sentence) in mapOf("terms" to "Anything that sexualises, exploits or endangers children.", "privacy" to privacySentence)) {
            val text = File("src/main/assets/$name.html").readText()
            assertTrue(name, sentence in text && "mailto:${Terms.CONTACT}" in text)
            if (name == "privacy") assertTrue(sentence,
                "contacts you already added" in text && "by themselves inside your encrypted chat" in text &&
                    "ends internet chat for one person" in text)
            assertFalse("a gap is left in $name", "{{" in text)
        }
        val privacy = File("src/main/assets/privacy.html").readText()
        assertTrue("children exception", "unless you turn on “Help test delivery”), we cannot see how old someone is." in privacy)
        assertTrue("rights exception", "From the app we have nothing about you that we could show you, correct or delete, unless you turn on “Help test delivery”." in privacy)
    }
}
