package org.estudely.pathweft

import org.junit.Assert.*
import org.junit.Test

class FeedTextTest {
    @Test fun controlAndDirectionCharactersAreRemoved() {
        val hostile = "pay\u0000ment\u0007 ‮evil⁩ now​﻿\r\u001B[31m"
        assertEquals("payment evil now[31m", FeedText.clean(hostile, 100))
        assertEquals("a b", FeedText.clean("a\tb", 100))
        assertEquals("lone", FeedText.clean("lo\uD800ne", 100))
    }

    @Test fun markupAndLinksStayLiteralText() {
        val text = "<b>sale</b> <a href=\"http://x\">https://example.com</a> &amp;"
        assertEquals(text, FeedText.clean(text, 100, keepLines = true))
    }

    @Test fun lineBreaksAreKeptOnlyForPostsAndBlankLinesAreLimited() {
        assertEquals("one two", FeedText.clean("one\ntwo", 100))
        assertEquals("one\ntwo", FeedText.clean("one\ntwo", 100, keepLines = true))
        assertEquals("a\n\nb", FeedText.clean("a\n \n\n \n\r\n\nb", 100, keepLines = true))
    }

    @Test fun lengthIsCappedByCharactersNotUtf16UnitsAndMarked() {
        assertEquals("abc…", FeedText.clean("abcdef", 3))
        assertEquals("abc", FeedText.clean("abc", 3))
        val emoji = "😀".repeat(5)
        assertEquals("😀😀…", FeedText.clean(emoji, 2))
        assertTrue(FeedText.clean("x".repeat(5000), FeedText.MAX_POST).length <= FeedText.MAX_POST + 1)
    }

    @Test fun aFeedWithoutAUsableNameIsShownByItsFirstEightHexCharacters() {
        val id = "0123456789abcdef".repeat(4)
        assertEquals("news", FeedText.title("news", id))
        assertEquals("01234567", FeedText.title(null, id))
        assertEquals("01234567", FeedText.title("\u0000‮ ", id))
        assertEquals("n".repeat(32) + "…", FeedText.title("n".repeat(64), id))
    }

    @Test fun rowsShowTheNameThePostCountAndAnyConflictWarning() {
        val id = "ab".repeat(32)
        assertEquals("news · 0 posts", FeedText.row(FeedText.Feed("k", "news", id, 0, null)))
        assertEquals("abababab · 1 post", FeedText.row(FeedText.Feed("k", null, id, 1, null)))
        val warned = FeedText.row(FeedText.Feed("k", "news", id, 3,
            "this feed signed two different posts with number 4; its key may be compromised"))
        assertEquals("news · 3 posts\nWarning: this feed signed two different posts with number 4; " +
            "its key may be compromised", warned)
    }

    @Test fun fillerAndWordJoinerCharactersCannotHideInNames() {
        // U+00AD soft hyphen, U+2060..U+2064 word joiner and invisibles, U+3164 and Hangul fillers,
        // U+FFA0 halfwidth hangul filler: dropped like the other hidden characters.
        val hostile = "A\u00AD tied\u2060\u2061\u2062\u2063\u2064 B\u3164C\u115FD\u1160E\uFFA0F"
        assertEquals("A tied BCDEF", FeedText.clean(hostile, 100))
        assertEquals("AB", Contacts.label("A\u00ADB"))
    }

    @Test fun aNameInASentenceIsWrappedInIsolates() {
        assertEquals("\u2068Maya\u2069", FeedText.bidiWrap("Maya"))
        assertEquals("\u2068\u05de\u05d9\u05d0\u2069", FeedText.bidiWrap("\u05de\u05d9\u05d0"))
    }

    @Test fun postsAreShownNewestFirstWithCorrectionMarkerAndExpiry() {
        val posts = listOf(FeedText.Post(2, "second", false, 2000), FeedText.Post(10, "tenth", true, 3000),
            FeedText.Post(5, "fifth", false, 4000))
        assertEquals(listOf(10L, 5L, 2L), FeedText.newestFirst(posts).map { it.number })
        val shown = FeedText.post(posts[1]) { "T$it" }
        assertEquals("Post 10 · corrected · expires T3000\ntenth", shown)
        assertEquals("Post 2 · expires T2000\nsecond", FeedText.post(posts[0]) { "T$it" })
        // Hostile text in a post is cleaned in the shown line.
        assertEquals("Post 2 · expires T1\nhi evil", FeedText.post(FeedText.Post(2, "hi‮ evil", false, 1)) { "T$it" })
    }
}
