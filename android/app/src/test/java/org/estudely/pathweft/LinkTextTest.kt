package org.estudely.pathweft

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * Every rule of the links design (B), accepted and refused: our own parser, so these JVM tests fix
 * what counts. A refused word is never shortened into a link.
 */
class LinkTextTest {
    private fun links(text: String) = LinkText.find(text)
    private fun one(text: String): LinkText.Link = links(text).single()

    @Test fun aFullAddressIsALinkAndBareNamesAreNot() {
        val link = one("See https://example.com/path?q=1#top today")
        assertEquals("https://example.com/path?q=1#top", link.url)
        assertEquals("example.com", link.host)
        assertFalse(link.http)
        assertFalse(link.encoded)
        assertFalse(link.invite)
        assertEquals("https://example.com/path?q=1#top", "See https://example.com/path?q=1#top".substring(link.start, link.end))
        assertTrue(one("http://example.com").http)
        for (plain in listOf("example.com", "www.example.com", "notes.md", "ftp://example.com", "https:/example.com",
            "https:example.com", "xhttps://example.com", "seehttps://example.com", "https://", "https:///",
            "a https:// b")) {
            assertEquals(plain, emptyList<LinkText.Link>(), links(plain))
        }
    }

    @Test fun schemeAndHostAreLoweredAndTheRestStays() {
        val link = one("HTTPS://ExAmPle.COM:8080/PaTh?Q=AbC")
        assertEquals("https://example.com:8080/PaTh?Q=AbC", link.url)
        assertEquals("example.com:8080", link.host)
    }

    @Test fun openingMarksAndEndPunctuationAreNotPartOfTheLink() {
        for ((word, url) in listOf(
            "(https://example.com/a)" to "https://example.com/a",
            "[https://example.com/a]" to "https://example.com/a",
            "<https://example.com/a>" to "https://example.com/a",
            "\"https://example.com/a\"" to "https://example.com/a",
            "'https://example.com/a'" to "https://example.com/a",
            "\u201Chttps://example.com/a\u201D" to "https://example.com/a",
            "\u2018https://example.com/a\u2019" to "https://example.com/a",
            "((https://example.com/a))" to "https://example.com/a",
            "https://example.com/a." to "https://example.com/a",
            "https://example.com/a," to "https://example.com/a",
            "https://example.com/a;" to "https://example.com/a",
            "https://example.com/a:" to "https://example.com/a",
            "https://example.com/a!" to "https://example.com/a",
            "https://example.com/a?" to "https://example.com/a",
            "https://example.com/a\u00BB" to "https://example.com/a",
            "https://example.com/a)." to "https://example.com/a",
            "https://example.com/a)." to "https://example.com/a",
        )) {
            val link = one("x $word y")
            assertEquals(word, url, link.url)
            assertEquals(word, url, "x $word y".substring(link.start, link.end))
        }
    }

    @Test fun aClosingBracketStaysOnlyWithAPartnerInside() {
        assertEquals("https://example.com/a(b)", one("(https://example.com/a(b))").url)
        assertEquals("https://example.com/a(b)", one("https://example.com/a(b).").url)
        assertEquals("https://example.com/a(b)", one("https://example.com/a(b))).").url)
        assertEquals("https://example.com/a[b]", one("https://example.com/a[b]]").url)
        assertEquals("https://example.com/a", one("https://example.com/a)").url)
        assertEquals("https://example.com/a", one("https://example.com/a]").url)
        // A bracket in a query is a partner too.
        assertEquals("https://example.com/?f(x)", one("https://example.com/?f(x)]").url)
    }

    @Test fun anEllipsisMeansNoLinkAtAll() {
        for (word in listOf("https://example.com/path\u2026", "https://example.com\u2026",
            "https://example.com/path\u2026.", "https://example.com/\u2026")) {
            assertEquals(word, emptyList<LinkText.Link>(), links(word))
        }
        // A shortened text (FeedText.clean ends it with …) keeps no link even as a prefix.
        val shortened = FeedText.clean("words https://example.com/path words words", 20, keepLines = true)
        assertTrue(shortened.endsWith("\u2026"))
        assertEquals(emptyList<LinkText.Link>(), links(shortened))
    }

    @Test fun onlyWebAddressCharactersAreAllowed() {
        assertEquals("https://example.com/%20a%2fb", one("https://example.com/%20a%2fb").url)
        assertEquals("https://example.com/~u_ser-x.y", one("https://example.com/~u_ser-x.y").url)
        assertEquals("https://example.com/a@b?x=@y#@z", one("https://example.com/a@b?x=@y#@z").url)
        for (word in listOf(
            "https://example.com\\path", "https://example.com/a^b", "https://example.com/a{b}",
            "https://example.com/a|b", "https://example.com/a<b", "https://example.com/a>b",
            "https://example.com/%", "https://example.com/%2", "https://example.com/%GG",
            "https://example.com/%2G", "https://\u0435xample.com", "https://example.com/\u043F\u0443\u0442\u044C",
            "https://exa\u200Fmple.com", "https://example.com/a\u200Db", "https://example.com/a\u202Eb",
            "https://example.com/\uD83C\uDF89", "\uD83C\uDF89https://example.com",
        )) {
            assertEquals(word, emptyList<LinkText.Link>(), links(word))
        }
    }

    @Test fun noAtSignBeforeTheFirstSlashQuestionOrHash() {
        for (word in listOf("https://bank.com@evil.io", "https://user@example.com",
            "https://user:pass@example.com", "https://example.com@evil.io/path")) {
            assertEquals(word, emptyList<LinkText.Link>(), links(word))
        }
    }

    @Test fun theHostNeedsTwoRealParts() {
        for (good in listOf("https://a.b", "https://a-b.example.museum", "https://123.example.com",
            "https://example.xn--n3h", "https://xn--bcher-kva.example")) {
            assertEquals(good, one(good).url)
        }
        for (bad in listOf(
            "https://localhost", "https://example", "https://127.0.0.1", "https://example.123",
            "https://example.c0m", "https://example.com./x", "https://-bad.example.com",
            "https://bad-.example.com", "https://ex_ample.com", "https://ex..ample.com",
            "https://.example.com", "https://example.com-", "https://example-.com",
        )) {
            assertEquals(bad, emptyList<LinkText.Link>(), links(bad))
        }
    }

    @Test fun hostPartsAndTheWholeHostHaveLengthCaps() {
        assertNotNull(one("https://" + "a".repeat(63) + ".example.com").url)
        assertEquals(emptyList<LinkText.Link>(), links("https://" + "a".repeat(64) + ".example.com"))
        val host253 = listOf("a".repeat(63), "b".repeat(63), "c".repeat(63), "d".repeat(61)).joinToString(".")
        assertEquals(253, host253.length)
        assertEquals(host253, one("https://$host253").host)
        assertEquals(emptyList<LinkText.Link>(), links("https://" + host253 + "e"))
    }

    @Test fun aPortIsFromOneTo65535() {
        assertEquals("example.com:1", one("https://example.com:1").host)
        assertEquals("example.com:65535", one("https://example.com:65535").host)
        assertEquals("https://example.com:080/x", one("https://example.com:080/x").url)
        for (bad in listOf("https://example.com:0", "https://example.com:65536", "https://example.com:99999",
            "https://example.com:/x", "https://example.com:8o", "https://example.com:80:90",
            "https://example.com:-1")) {
            assertEquals(bad, emptyList<LinkText.Link>(), links(bad))
        }
    }

    @Test fun theWholeAddressIsAtMost2048Characters() {
        val prefix = "https://example.com/"
        val longest = prefix + "a".repeat(2048 - prefix.length)
        assertEquals(2048, one(longest).url.length)
        assertEquals(emptyList<LinkText.Link>(), links(longest + "a"))
    }

    @Test fun severalLinksKeepTheirOffsetsThroughEmojiAndLines() {
        val text = "\uD83C\uDF89 first https://a.example.com/x\nsecond (http://b.example.org:81/y)."
        val found = links(text)
        assertEquals(2, found.size)
        assertEquals(text.indexOf("https://a.example.com/x"), found[0].start)
        assertEquals("https://a.example.com/x", text.substring(found[0].start, found[0].end))
        assertEquals("http://b.example.org:81/y", found[1].url)
        assertEquals("b.example.org:81", found[1].host)
        assertTrue(found[1].http)
        assertEquals("http://b.example.org:81/y", text.substring(found[1].start, found[1].end))
        assertEquals(emptyList<LinkText.Link>(), links(""))
        assertEquals(emptyList<LinkText.Link>(), links("no links here \uD83D\uDE00 at all"))
    }

    @Test fun twoAddressesJoinedByACommaAreNotTwoLinks() {
        // One word, refused whole: never a shortened link.
        assertEquals(emptyList<LinkText.Link>(), links("https://a.example.com,https://b.example.com"))
    }

    @Test fun hostileWordsStayWholeAndFast() {
        assertEquals(emptyList<LinkText.Link>(), links("(".repeat(512)))
        assertEquals(emptyList<LinkText.Link>(), links("(".repeat(512) + "x"))
        val afterParens = one("(".repeat(512) + "https://example.com")
        assertEquals(512, afterParens.start)
        assertEquals("https://example.com/", one("https://example.com/" + ")".repeat(512)).url)
        assertEquals("https://example.com/" + "(" , one("https://example.com/(").url)
        assertEquals(emptyList<LinkText.Link>(), links(")https://example.com"))
        // Long plain text: every word is looked at once.
        val long = ("word ".repeat(20_000)) + "https://example.com" + (" word".repeat(20_000))
        val found = links(long)
        assertEquals(1, found.size)
        assertEquals(long.indexOf("https://example.com"), found.single().start)
    }

    @Test fun anEncodedNameIsFlaggedWhereverItStands() {
        assertTrue(one("https://xn--e1afmkfd.example.com").encoded)
        assertTrue(one("https://example.xn--p1ai").encoded)
        assertTrue(one("https://EXAMPLE.XN--P1AI").encoded)
        assertFalse(one("https://example.com/xn--p1ai").encoded)
        assertFalse(one("https://axn--example.com").encoded)
    }

    // Invites: `pathweft.com` or `www.pathweft.com` with path `/i` or `/i/`, for both schemes, is
    // an invite candidate; `InviteLink.parse` (unchanged, strict) still decides on the normalized
    // address, so a damaged or http or www one is handed over as null and never reaches a browser.

    private val body = "AQJk9xQ2-_abcXYZ0123"

    @Test fun invitesAreCandidatesAndTheStrictParserDecides() {
        fun invite(word: String): LinkText.Link = one(word).also { assertTrue(word, it.invite) }
        val valid = invite("https://pathweft.com/i#n=Maya&i=$body")
        assertNotNull(InviteLink.parse(valid.url))
        val caps = invite("HTTPS://PATHWEFT.COM/i#i=$body")
        assertEquals("https://pathweft.com/i#i=$body", caps.url)
        assertNotNull(InviteLink.parse(caps.url))
        // Damaged, http, www and `/i/`: candidates whose parse refuses, so the invite page says bad.
        assertNull(InviteLink.parse(invite("https://pathweft.com/i#i=!!!").url))
        assertNull(InviteLink.parse(invite("http://pathweft.com/i#i=$body").url))
        assertNull(InviteLink.parse(invite("https://www.pathweft.com/i#i=$body").url))
        assertNull(InviteLink.parse(invite("https://pathweft.com/i/#i=$body").url))
        assertNull(InviteLink.parse(invite("https://pathweft.com/i?x#i=$body").url))
        assertNull(InviteLink.parse(invite("https://pathweft.com:443/i#i=$body").url))
        // An encoded or dotted path whose decoded, normalised path is `/i` (or `/i/`) is an
        // invite candidate too: Android compares the decoded path for app links, so it must never
        // reach a browser sheet. The strict parser still refuses every one of these.
        for (odd in listOf(
            "https://pathweft.com/%69#i=$body", "https://www.pathweft.com/%69#i=$body",
            "http://pathweft.com/%69#i=$body", "https://pathweft.com/%69/#i=$body",
            "https://pathweft.com/%2e/i#i=$body", "https://pathweft.com/./i#i=$body",
            "https://pathweft.com/x/../i#i=$body", "https://pathweft.com/foo/%2e%2e/i#i=$body",
            "https://pathweft.com/%2e%2e/i#i=$body", "https://pathweft.com/i%2f#i=$body",
        )) {
            val link = one(odd)
            assertTrue(odd, link.invite)
            assertNull(odd, InviteLink.parse(link.url))
        }
        // Encoded or dotted paths that do not normalise to `/i` stay ordinary links.
        for (plain in listOf(
            "https://pathweft.com/%69ndex", "https://pathweft.com/%2569#i=$body",
            "https://pathweft.com/foo/../privacy", "https://pathweft.com/x/%69",
            "https://example.com/%69#i=$body",
        )) {
            assertFalse(plain, one(plain).invite)
        }
        // Not invites: other pages and near-miss paths stay ordinary links.
        for (plain in listOf("https://pathweft.com/ideas", "https://pathweft.com/ix", "https://pathweft.com/I",
            "https://pathweft.com/privacy", "https://pathweft.com.evil.example/i#i=$body",
            "https://wwwpathweft.com/i#i=$body", "https://pathweft.com#i=$body")) {
            val link = one(plain)
            assertFalse(plain, link.invite)
        }
    }
}
