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

    @Test fun everybodyWhoAgreedBeforeIsAskedOnceMore() {
        assertEquals(3, Terms.VERSION)
        for (old in 0..2) assertFalse("agreed $old", Terms.covers(old))
        assertTrue(Terms.covers(3))
    }

    /** Saved 0 (never agreed, or withdrawn) is not an older agreement; the current one is not older. */
    @Test fun onlyAnOlderAgreementCountsAsTermsChanged() {
        assertFalse("never agreed or withdrawn", Terms.agreedToOlder(0))
        assertTrue(Terms.agreedToOlder(1))
        assertTrue(Terms.agreedToOlder(2))
        assertFalse("current version", Terms.agreedToOlder(3))
        assertFalse("newer version", Terms.agreedToOlder(4))
    }

    /**
     * D-122: a service start without agreement to the current terms sends neither
     * `internet_default_on` nor `direct_default_on`. The service start itself
     * cannot run in a JVM test (no Robolectric in this project), so this reads
     * the send sites, as [everybodyWhoAgreedBeforeIsAskedOnceMore] reads the
     * version rule: in `PathweftService.onStartCommand` the stop for no
     * agreement comes before every start-of-service send, and in
     * `DeliveryCheck.serviceStarted` the direct-tests send sits behind its own
     * agreement check.
     */
    @Test fun aServiceStartWithoutAgreementNeverTurnsAnythingOnByItself() {
        val service = File("src/main/java/org/estudely/pathweft/PathweftService.kt").readText()
        val gate = service.indexOf("!Terms.agreed(this) ->")
        assertTrue("the service stops without agreement", gate >= 0)
        for (send in listOf(
            "DeliveryCheck.serviceStarted(this)",
            "DirectCheck.serviceStarted()",
            "NodeController.internetAsk(\"internet_default_on\")",
        )) {
            val at = service.indexOf(send)
            assertTrue(send, at > gate)
        }
        val delivery = File("src/main/java/org/estudely/pathweft/DeliveryCheck.kt").readText()
        val started = delivery.indexOf("fun serviceStarted(context: Context? = null)")
        assertTrue("serviceStarted found", started >= 0)
        val check = delivery.indexOf("!Terms.agreed(context)", started)
        val send = delivery.indexOf("DirectCheck.defaultOn()", started)
        assertTrue("agreement checked before the direct-tests send", check >= 0 && send > check)
    }

    /** D-122: what is on from the start is said before the person agrees. */
    @Test fun theFirstQuestionSaysWhatIsOn() {
        val text = File("src/main/res/values/terms.xml").readText()
        for (words in listOf(
            "internet chat through free public relays, which see your IP address",
            "test messages to your contacts’ phones",
            "Direct connection tests are on too: your contacts’ phones and a relay server of the company number 0 see your phone’s IP addresses.",
            "You can turn internet chat and these tests off in Settings.",
        )) assertTrue(words, words in text)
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
