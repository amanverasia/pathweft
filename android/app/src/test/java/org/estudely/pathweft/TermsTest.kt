package org.estudely.pathweft

import android.content.Intent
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
        assertEquals(6, Terms.VERSION)
        for (old in 0..5) assertFalse("agreed $old", Terms.covers(old))
        assertTrue(Terms.covers(6))
    }

    /** Saved 0 (never agreed, or withdrawn) is not an older agreement; the current one is not older. */
    @Test fun onlyAnOlderAgreementCountsAsTermsChanged() {
        assertFalse("never agreed or withdrawn", Terms.agreedToOlder(0))
        assertTrue(Terms.agreedToOlder(1))
        assertTrue(Terms.agreedToOlder(2))
        assertTrue("0.3.24 and 0.3.25 (D-128)", Terms.agreedToOlder(3))
        assertTrue("0.3.26 to 0.3.32 (photo store)", Terms.agreedToOlder(4))
        assertTrue("0.3.33 to 0.3.36 (pages)", Terms.agreedToOlder(5))
        assertFalse("current version", Terms.agreedToOlder(6))
        assertFalse("newer version", Terms.agreedToOlder(7))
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
            "Internet through free public relays, which see your IP address",
            "test messages to your contacts’ phones",
            "Direct connection tests are on too: your contacts’ phones and a relay server of the company number 0 see your phone’s IP addresses.",
            "You can turn Internet and these tests off in Settings.",
            "Nearby is on too: your phone receives, keeps for up to 6 hours and passes on public notes over Bluetooth and local Wi-Fi.",
            "Anyone nearby with Pathweft can read what you post there, and notes cannot be deleted from other phones.",
        )) assertTrue(words, words in text)
    }

    /** They are read without internet. scripts/app_texts.py --check compares them with the website in a release build. */
    @Test fun bothTextsAreInTheAppAndNameTheAddressForReports() {
        // testing telemetry (D-118)
        for ((name, sentence) in mapOf(
            "terms" to "Test versions (internal and closed testing, and the app file on GitHub) require sealed technical diagnostics",
            "privacy" to "In test versions (internal and closed testing, and the app file on GitHub), testing data is required and turns on after you agree",
        )) {
            val text = File("src/main/assets/$name.html").readText()
            assertTrue(name, sentence in text && "mailto:${Terms.CONTACT}" in text)
            if (name == "privacy") assertTrue(sentence,
                "contacts you already added" in text && "by themselves inside your encrypted chat" in text &&
                    "ends internet chat for one person" in text &&
                    "Test direct connections" in text &&
                    "Delete my sent results" in text &&
                    "Nearby (public channel)" in text &&
                    "cannot be deleted from other people’s phones" in text)
            if (name == "terms") assertTrue("children clause",
                "Anything that sexualises, exploits or endangers children." in text &&
                    "Notes in Nearby are different: they are public" in text &&
                    "keeps up to the latest 200 for up to 6 hours" in text)
            assertFalse("a gap is left in $name", "{{" in text)
        }
        val privacy = File("src/main/assets/privacy.html").readText()
        assertTrue("children exception", "test versions send only the technical testing data described above" in privacy)
        assertTrue("rights exception", "Delete my sent results" in privacy)
    }

    /** What a mail app reads: the query of the address, every value percent-decoded as UTF-8. */
    private fun read(address: String): Map<String, String> {
        assertTrue(address, address.startsWith("mailto:${Terms.CONTACT}?"))
        // Only characters that need no reading rules of any app's own: no space, "+", quote or letter beyond ASCII.
        assertTrue(address, Regex("[A-Za-z0-9%=&?:@._-]*").matches(address))
        return address.substringAfter('?').split('&').associate { part ->
            val (name, value) = part.split('=')
            val bytes = java.io.ByteArrayOutputStream()
            var at = 0
            while (at < value.length) {
                if (value[at] == '%') { bytes.write(value.substring(at + 1, at + 3).toInt(16)); at += 3 }
                else { bytes.write(value[at].code); at++ }
            }
            name to bytes.toString("UTF-8")
        }
    }

    @Test fun reportStandsWholeInTheMailAddress() {
        val texts = listOf(
            "Grüße aus Köln, ä ö ü ß Ä Ö Ü", "नमस्ते, यह एक परीक्षा है", "Free 🎟️ here 👩‍👩‍👧 😀",
            "100 % off & more = #1? a+b *c* ~d \"e\" 'f' <g> [h] /i\\ %20 %zz &body=x", "one\ntwo\n\nfour", "")
        for (text in texts + texts.joinToString("\n")) {
            val parts = read(Terms.mailAddress("Pathweft: report", text))
            assertEquals(setOf("subject", "body"), parts.keys)
            assertEquals("Pathweft: report", parts["subject"])
            assertEquals(text, parts["body"]!!.replace("\r\n", "\n"))
        }
        // Line breaks are CR LF in a mail address (RFC 6068), however they came.
        assertTrue(Terms.mailAddress("s", "a\nb\r\nc\rd").endsWith("&body=a%0D%0Ab%0D%0Ac%0D%0Ad"))
    }

    @Test fun aLongReportIsNeverCutInTheMailAddress() {
        // The longest Nearby note and all that fits in the field beside it, in letters that take the most room.
        val long = "क".repeat(170) + "\n" + "क".repeat(4_000)
        assertEquals(long, read(Terms.mailAddress("s", long))["body"]!!.replace("\r\n", "\n"))
        // Beyond that the address holds no text at all rather than a part; the extras still hold all of it.
        val address = Terms.mailAddress("s", "क".repeat(50_000))
        assertEquals(mapOf("subject" to "s"), read(address))
        // Half of an emoji must not stop the report.
        assertEquals("a?", read(Terms.mailAddress("s", "a\uD83D"))["body"])
    }

    @Test fun mailIntentUsesActionSendtoNewTaskAndAgreesBetweenUriAndExtras() {
        val subject = "Pathweft: report"
        val body = "What happened, and when?\n\nThe Nearby message:\nKite (K7QD) at 19:15\nHello\n\nPathweft 0.3.26, Android 15"
        val spec = Terms.mailIntentSpec(subject, body)
        assertEquals(Intent.ACTION_SENDTO, spec.action)
        assertEquals(Terms.CONTACT, spec.email)
        assertEquals(subject, spec.subject)
        assertEquals(body, spec.body)
        assertTrue(
            "mail intent must launch external mail app in its own task (E-125)",
            (spec.flags and Intent.FLAG_ACTIVITY_NEW_TASK) != 0,
        )
        val parsed = read(spec.dataUri)
        assertEquals(subject, parsed["subject"])
        assertEquals(body, parsed["body"]!!.replace("\r\n", "\n"))
        // Verify TermsDialogs.mail actually applies spec.flags.
        val source = File("src/main/java/org/estudely/pathweft/Terms.kt").readText()
        assertTrue("TermsDialogs.mail uses Terms.mailIntentSpec", "Terms.mailIntentSpec(subject, body)" in source)
        assertTrue("TermsDialogs.mail applies spec.flags", ".addFlags(spec.flags)" in source)
    }
}
