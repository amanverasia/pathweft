package org.estudely.pathweft

import android.content.Intent
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class InviteLinkTest {
    private val body = "AQJk9xQ2-_abcXYZ0123"
    private val invite = QrFrameDecoder.INTERNET_INVITE_PREFIX + body
    private fun url(fragment: String) = "https://pathweft.com/i#$fragment"

    @Test fun buildAndParseRoundTrip() {
        val named = InviteLink.build("Maya", invite)
        assertEquals(url("n=Maya&i=$body"), named)
        assertEquals(InviteLink("Maya", invite), InviteLink.parse(named!!))
        val unnamed = InviteLink.build(null, invite)
        assertEquals(url("i=$body"), unnamed)
        assertEquals(InviteLink(null, invite), InviteLink.parse(unnamed!!))
        // A blank name is no name.
        assertEquals(unnamed, InviteLink.build("   ", invite))
        assertEquals(unnamed, InviteLink.build("", invite))
    }

    @Test fun namesWithSpacesMarksAndUnicodeRoundTrip() {
        for (raw in listOf("Mary Jane", "Zoë", "A&B=C", "100% sure", "a+b", "José-María_2", "名字"))
            assertEquals(raw, InviteLink.parse(InviteLink.build(raw, invite)!!)?.name)
        // The link itself carries no raw space or second '=' from the name.
        val link = InviteLink.build("Mary Jane & Co.", invite)!!
        assertFalse(link, link.contains(' '))
        assertEquals(2, link.count { it == '=' })
    }

    @Test fun buildRefusesAnythingButAnInviteText() {
        assertNull(InviteLink.build("Maya", body))
        assertNull(InviteLink.build("Maya", QrFrameDecoder.CARD_PREFIX + body))
        assertNull(InviteLink.build("Maya", QrFrameDecoder.INTERNET_INVITE_PREFIX))
        assertNull(InviteLink.build("Maya", QrFrameDecoder.INTERNET_INVITE_PREFIX + "a+b/c="))
        assertNull(InviteLink.build("Maya", QrFrameDecoder.INTERNET_INVITE_PREFIX + "a b"))
        val longest = QrFrameDecoder.INTERNET_INVITE_PREFIX.padEnd(QrFrameDecoder.MAX_INTERNET_INVITE_CHARS, 'a')
        assertNotNull(InviteLink.build(null, longest))
        assertNull(InviteLink.build(null, longest + "b"))
    }

    @Test fun parseAcceptsKeysInEitherOrderAndRawUnicodeNames() {
        assertEquals(InviteLink("Maya", invite), InviteLink.parse(url("i=$body&n=Maya")))
        assertEquals("Zoë", InviteLink.parse(url("n=Zoë&i=$body"))?.name)
        assertEquals("a+b", InviteLink.parse(url("n=a+b&i=$body"))?.name)
    }

    @Test fun parseRefusesEveryOtherForm() {
        val refused = listOf(
            "http://pathweft.com/i#i=$body",
            "HTTPS://pathweft.com/i#i=$body",
            "https://PATHWEFT.COM/i#i=$body",
            "https://www.pathweft.com/i#i=$body",
            "https://pathweft.com.evil.example/i#i=$body",
            "https://user@pathweft.com/i#i=$body",
            "https://user:pass@pathweft.com/i#i=$body",
            "https://pathweft.com:443/i#i=$body",
            "https://pathweft.com./i#i=$body",
            "https://pathweft.com/i/#i=$body",
            "https://pathweft.com/invite#i=$body",
            "https://pathweft.com#i=$body",
            "https://pathweft.com/i?x=1#i=$body",
            "https://pathweft.com/i#i=$body?x=1",
            "https://pathweft.com/i#i=$body#n=Maya",
            "https://pathweft.com/i",
            "https://pathweft.com/i#",
            url(""),
            url("n=Maya"),
            url("i="),
            url("n=&i=$body"),
            url("n=Maya&n=Ravi&i=$body"),
            url("i=$body&i=$body"),
            url("x=1&i=$body"),
            url("i=$body&"),
            url("&i=$body"),
            url("i=$body&n"),
            url("i=$body=extra"),
            url("n=a=b&i=$body"),
            url("i=$body "),
            url(" i=$body"),
            url("i=$body\\"),
            url("I=$body"),
            url("n=Maya&I=$body"),
            "",
            body,
            invite
        )
        for (bad in refused) assertNull("refused: $bad", InviteLink.parse(bad))
    }

    @Test fun parseRefusesBadInviteBodiesAndOverlongForms() {
        assertNull(InviteLink.parse(url("i=abc+def")))
        assertNull(InviteLink.parse(url("i=abc/def")))
        assertNull(InviteLink.parse(url("i=abc%64ef")))
        assertNull(InviteLink.parse(url("i=abc=")))
        assertNull(InviteLink.parse(url("i=ab c")))
        val atCap = "a".repeat(QrFrameDecoder.MAX_INTERNET_INVITE_CHARS - QrFrameDecoder.INTERNET_INVITE_PREFIX.length)
        assertNotNull(InviteLink.parse(url("i=$atCap")))
        assertNull(InviteLink.parse(url("i=${atCap}b")))
        // A whole pasted message over the cap is refused, never cut into a link.
        assertNull(InviteLink.inMessage("x".repeat(MAX_PASTED_CHARS) + " " + url("i=$body")))
    }

    @Test fun namesAreCappedAndCleanedLikeOtherOutsideNames() {
        assertEquals("a".repeat(32), InviteLink.parse(url("n=${"a".repeat(32)}&i=$body"))?.name)
        assertNull(InviteLink.parse(url("n=${"a".repeat(33)}&i=$body")))
        assertNull(InviteLink.parse(url("n=${"é".repeat(33)}&i=$body")))
        // Control and direction-changing characters are cleaned out, as for feed and contact names.
        assertEquals("AB", InviteLink.parse(url("n=A%00B&i=$body"))?.name)
        assertEquals("AB", InviteLink.parse(url("n=%E2%80%AEAB&i=$body"))?.name)
        assertEquals("A B", InviteLink.parse(url("n=A%09B&i=$body"))?.name)
        // A name of nothing but such characters refuses the link.
        assertNull(InviteLink.parse(url("n=%00%01&i=$body")))
        assertNull(InviteLink.parse(url("n=%E2%80%AE&i=$body")))
        // Bad escapes and invalid UTF-8 refuse it too.
        assertNull(InviteLink.parse(url("n=%ZZ&i=$body")))
        assertNull(InviteLink.parse(url("n=%4&i=$body")))
        assertNull(InviteLink.parse(url("n=%C3%28&i=$body")))
        assertNull(InviteLink.parse(url("n=%FF&i=$body")))
    }

    @Test fun linkInsideALongerMessageIsFoundAndOldTextStillWorks() {
        val link = url("n=Maya&i=$body")
        assertEquals(InviteLink("Maya", invite),
            InviteLink.inMessage("Maya invites you to chat on Pathweft.\n$link\nIt ends in 24 hours."))
        assertEquals(InviteLink("Maya", invite), InviteLink.inMessage("see <$link>."))
        assertEquals(InviteLink("Maya", invite), InviteLink.inMessage("\"$link\""))
        assertEquals(InviteLink("Maya", invite), InviteLink.inMessage("($link),"))
        assertNull(InviteLink.inMessage("no link here, just $body"))
        assertNull(InviteLink.inMessage("embedded${link}"))
        // The old invite text path is untouched.
        assertEquals(invite, inviteToken("Paste this.\n\n$invite"))
        assertEquals(invite, inviteToken(link.replace("https://pathweft.com/i#n=Maya&i=$body", invite)))
    }

    @Test fun malformedLinkIsRecognisedAsOneForAnHonestRefusal() {
        assertTrue(InviteLink.looksLike("try this https://pathweft.com/i#i=not+valid please"))
        assertFalse(InviteLink.looksLike("try https://example.com/i#i=$body"))
        assertFalse(InviteLink.looksLike(invite))
    }

    @Test fun hostileIntentsAreRefusedBeforeParsing() {
        val good = url("n=Maya&i=$body")
        assertEquals(InviteLink("Maya", invite), inviteOpenLink(Intent.ACTION_VIEW, good))
        assertNull(inviteOpenLink(null, good))
        assertNull(inviteOpenLink(Intent.ACTION_SEND, good))
        assertNull(inviteOpenLink(Intent.ACTION_VIEW, null))
        assertNull(inviteOpenLink("", good))
        assertNull(inviteOpenLink(Intent.ACTION_VIEW, "https://pathweft.com/i#i=$body&admin=true"))
    }

    @Test fun aScannedLinkKindIsAnInvite() {
        val link = url("n=Maya&i=$body")
        assertEquals(ScannerActivity.KIND_INTERNET_INVITE, QrFrameDecoder.person().kindOf(link))
        assertEquals(ScannerActivity.KIND_INTERNET_INVITE, QrFrameDecoder.invite().kindOf(link))
        assertEquals(ScannerActivity.KIND_INTERNET_INVITE, QrFrameDecoder.invite().kindOf(invite))
        assertFalse(QrFrameDecoder.invite().accepts("https://pathweft.com/i#" + "a".repeat(MAX_PASTED_CHARS)))
    }

    @Test fun aStaleFlightsAnswerIsIgnored() {
        val stale = InviteFlight.begin()
        val current = InviteFlight.begin()
        InviteFlight.publish(stale, org.json.JSONObject().put("public_key", "a"), null)
        assertNull(InviteFlight.take(stale))
        assertNull(InviteFlight.take(current))
        InviteFlight.publish(current, org.json.JSONObject().put("public_key", "b"), null)
        assertNull(InviteFlight.take(stale))
        assertEquals("b", InviteFlight.take(current)?.result?.optString("public_key"))
        assertNull(InviteFlight.take(current))
        val failing = InviteFlight.begin()
        InviteFlight.publish(failing, null, "busy")
        assertEquals("busy", InviteFlight.take(failing)?.error)
        assertNull(InviteFlight.take(0L))
    }

    @Test fun requestIntroNamesTheInviteOnlyWhenThisPhoneNamedIt() {
        assertEquals("Someone wants to connect", requestIntroText(null, "Someone wants to connect", "for %1\$s"))
        assertEquals("Someone wants to connect", requestIntroText("", "Someone wants to connect", "for %1\$s"))
        // The name sits in isolates so a right-to-left name cannot reorder the sentence.
        assertEquals("for \u2068Ravi\u2069", requestIntroText("Ravi", "Someone wants to connect", "for %1\$s"))
    }

    @Test fun aContactNeedsASavedKeyOrAnActiveBindingNeverANameAlone() {
        val key = "b".repeat(64)
        val other = "c".repeat(64)
        assertTrue(inviteIsContact(key, setOf(key), emptySet()))
        assertTrue(inviteIsContact(key, emptySet(), setOf(key)))
        assertTrue(inviteIsContact(key, setOf(key), setOf(key)))
        assertFalse(inviteIsContact(key, setOf(other), setOf(other)))
        assertFalse(inviteIsContact("", setOf(""), setOf("")))
    }

    @Test fun aNameTooCloseToThisPhonesOwnNameIsFound() {
        assertTrue(inviteOwnNameClash("Maya", "Maya"))
        assertTrue(inviteOwnNameClash("maya", "MAYA"))
        assertTrue(inviteOwnNameClash("May\u200Da", "Maya"))
        assertFalse(inviteOwnNameClash("Ravi", "Maya"))
        assertFalse(inviteOwnNameClash(null, "Maya"))
        assertFalse(inviteOwnNameClash("Maya", null))
        assertFalse(inviteOwnNameClash("Maya", ""))
        assertFalse(inviteOwnNameClash("\u200C\u200D", "\u200C\u200D"))
    }

    @Test fun aNameTooCloseToAnotherContactsIsFoundAsAConflict() {
        val key = "b".repeat(64)
        val other = "c".repeat(64)
        val contacts = listOf(key, other)
        val names = mapOf(other to "Ravi", key to "Maya")
        assertEquals(other, inviteNameConflict(contacts, names, key, "Ravi"))
        assertEquals(other, inviteNameConflict(contacts, names, key, "ravi"))
        assertEquals(other, inviteNameConflict(contacts, names, key, "Rav1"))
        // The same key's own name is no conflict, and neither is a different name.
        assertNull(inviteNameConflict(contacts, names, key, "Maya"))
        assertNull(inviteNameConflict(contacts, names, key, "Somebody Else"))
        assertNull(inviteNameConflict(contacts, names, key, null))
        assertNull(inviteNameConflict(contacts, names, key, ""))
    }

    @Test fun onlyActiveBindingsCountAsActive() {
        val active = "a".repeat(64)
        val rows = org.json.JSONArray()
        for ((index, stateKey) in listOf(
            "active" to active, "stopped" to "b".repeat(64), "setting_up" to "c".repeat(64),
            "not_in_reach" to "d".repeat(64), "needs_relay_consent" to "e".repeat(64),
            "waiting_for_contact" to "f".repeat(64)).withIndex())
            rows.put(org.json.JSONObject().put("public_key", stateKey.second)
                .put("contact", "n$index").put("state", stateKey.first))
        val model = InternetModel(org.json.JSONObject().put("enabled", true).put("state", "on").put("contacts", rows))
        assertEquals(setOf(active), model.activeKeys())
        assertTrue(model.active(active) != null)
        assertEquals(null, model.active("b".repeat(64)))
    }

    @Test fun aPairingStillInFlightIsPendingNotConnected() {
        val key = "b".repeat(64)
        fun model(state: String, forKey: String = key): InternetModel = InternetModel(
            org.json.JSONObject().put("enabled", true).put("state", "on")
                .put("contacts", org.json.JSONArray().put(
                    org.json.JSONObject().put("public_key", forKey).put("contact", "n1").put("state", state))))
        assertTrue(model("setting_up").pending(key))
        assertFalse(model("active").pending(key))
        assertFalse(model("setting_up").pending(""))
        assertFalse(model("setting_up", "d".repeat(64)).pending(key))
    }
}
