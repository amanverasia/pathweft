package org.estudely.pathweft

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class PageHtmlTest {
    private fun text(bytes: ByteArray) = String(bytes, Charsets.UTF_8)

    /** The detector of the escaping pass: no forbidden tag may remain after the whole chain. */
    private val forbiddenRx = Regex(
        "(?i)<\\s*/?\\s*(link|meta|base|script|iframe|frame|frameset|object|applet|embed|param|source|track|video|audio|portal|form|svg|math|bgsound)\\b")

    private fun assertNoForbidden(page: String, what: String) {
        assertFalse("forbidden markup left ($what): $page", PageHtml.containsForbiddenTag(page))
        assertFalse("forbidden tag regex left ($what): $page", forbiddenRx.containsMatchIn(page))
    }

    @Test fun cspIsInsertedAtTheStartOfTheHeadBeforeContent() {
        val html = "<!doctype html><html><head><title>T</title><script>alert(1)</script></head><body>Hi</body></html>"
        val out = text(PageHtml.prepare(html.toByteArray())!!)
        assertTrue(out.startsWith("<!doctype html><html><head><meta charset=\"utf-8\"><meta http-equiv=\"Content-Security-Policy\""))
        val csp = out.indexOf("<meta http-equiv=\"Content-Security-Policy\"")
        assertTrue(csp >= 0)
        assertFalse(out.contains("<script"))
        assertFalse(out.contains("alert(1)"))
        assertFalse(out.contains("<title"))
        assertTrue(out.indexOf("<title>") < 0)
        assertTrue(out.contains(PageHtml.CSP))
        val page = out.removePrefix(PageHtml.DOCUMENT_PREFIX)
        assertNoForbidden(page, "head")
    }

    @Test fun cspIsAddedWhenThereIsNoHead() {
        val out = text(PageHtml.prepare("<html><body>Hello</body></html>".toByteArray())!!)
        assertTrue(out.startsWith("<!doctype html><html><head><meta charset=\"utf-8\"><meta http-equiv=\"Content-Security-Policy\""))
        assertTrue(out.endsWith("<body>Hello</body></html>"))
    }

    @Test fun cspIsAddedBeforeFragmentsWithNoHtmlTag() {
        val out = text(PageHtml.prepare("<p>Hello</p>".toByteArray())!!)
        assertTrue(out.startsWith("<!doctype html><html><head><meta charset=\"utf-8\"><meta http-equiv=\"Content-Security-Policy\""))
        assertTrue(out.endsWith("<p>Hello</p>"))
    }

    @Test fun nestedTagsCannotRebuildALink() {
        val html = "<li<meta a>nk rel=\"preconnect\" href=\"https://x.evil.example\">"
        val out = text(PageHtml.prepare(html.toByteArray())!!)
        val page = out.removePrefix(PageHtml.DOCUMENT_PREFIX)
        assertNoForbidden(page, "nested meta in li")
        assertFalse(page.contains("<link"))
        assertEquals(page, PageHtml.sanitize(page))
    }

    @Test fun headInsideACommentDoesNotSwallowTheCsp() {
        val html = "<!--<head>--><p>Hi</p>"
        val out = text(PageHtml.prepare(html.toByteArray())!!)
        assertTrue(out.startsWith(PageHtml.DOCUMENT_PREFIX))
        assertTrue(out.indexOf("Content-Security-Policy") < out.indexOf("<!--"))
        assertEquals(1, Regex("Content-Security-Policy").findAll(out).count())
        assertTrue(out.endsWith(html))
    }

    @Test fun unfinishedAndOddTagsWithControlsSlashesAndSvgOrMathAreRemovedOrEscaped() {
        val probes = listOf(
            "<link rel=preconnect", "<meta", "<LINK REL=stylesheet href=x>",
            "</MeTa >", "<me\u0000ta http-equiv=refresh content=0>", "< / link >",
            "<scr\u0001ipt>alert(1)</script>", "<svg><script>x</script></svg>",
            "<SVG/onload=x>", "<math><mtext><link rel=preconnect></math>",
            "<form action=http://x><input></form>", "<iframe src=x>",
        )
        for (probe in probes) {
            val out = text(PageHtml.prepare(probe.toByteArray())!!)
            val page = out.removePrefix(PageHtml.DOCUMENT_PREFIX)
            assertNoForbidden(page, probe)
            assertEquals("did not converge: $probe", page, PageHtml.sanitize(page))
        }
    }

    @Test fun removingMarkupNeverMakesANewTagOrLeavesAScriptTitleOrCommentDoor() {
        val probes = listOf(
            "<li<script></script>nk rel=preconnect href=//h>",
            "<scr<script></script>ipt>",
            "<<meta charset=x>link rel=stylesheet href=//h>",
            "<!--</script>-->",
            "<!--<script>alert(1)</script>-->",
            "<script data-x=\"</script>\">alert(1)</script>",
            "<img src=\"data:image/png;base64,AAAA\" alt=\"</script>\">",
            "<script src=x><!--</script>-->",
            "<noscript><p>no</p></noscript>",
            "<template><script>alert(1)</script><link rel=preconnect href=//h></template>",
            "<object data=x><embed src=y></object>",
            "<iframe src=x></iframe>",
            "<title>Hidden</title>",
            "<title>Hidden <p>still title</p></title><p>shown</p>",
        )
        for (probe in probes) {
            val out = text(PageHtml.prepare(probe.toByteArray())!!)
            val page = out.removePrefix(PageHtml.DOCUMENT_PREFIX)
            assertNoForbidden(page, probe)
            assertEquals("did not converge: $probe", page, PageHtml.sanitize(page))
            assertFalse("title text shown: $probe -> $page", page.contains("Hidden"))
            if (!probe.contains("data-x")) {
                assertFalse("script content shown: $probe -> $page", page.contains("alert(1)"))
            }
        }
    }

    @Test fun randomBrokenTagMixturesStayEscapedAndConverge() {
        val rng = java.util.Random(142_2027L)
        val pieces = listOf(
            "<li<meta a>nk rel=\"preconnect\" href=\"https://x.evil.example\">",
            "<scr<script>ipt>", "<!--<head>-->", "<head>", "</head>", "<body>",
            "<sVg/onload=x>", "<math><mtext>", "<link rel=preconnect>", "<link rel=dns-prefetch>",
            "<meta http-equiv=refresh content=0;url=https://x>", "<base href=https://x>",
            "<form action=https://x>", "</form>", "<iframe src=https://x>", "<video><source src=x>",
            "<me\u0000ta>", "<ME\tTA>", "< / SCRIPT >", "<portal src=x>", "<embed src=x>",
            "<div>", "</div>", "<p>text</p>", "plain", "<style>p{color:red}</style>",
            "<img src=\"data:image/png;base64,AAAA\">", "<https://x>", "<", ">", "\u0000\u0001",
            "<script>alert(1)</script>", "<SCRIPT>x</SCRIPT>", "<title>Secret</title>", "</title>",
            "<noscript>no</noscript>", "<template><script>x</script></template>",
            "<object><embed src=x></object>", "<applet>a</applet>", "<iframe>f</iframe>",
            "<!--</script>-->", "<!--<script>-->", "<script data-x=\"</script>\">",
            "<li<script></script>nk rel=preconnect href=//h>", "<scr<script></script>ipt>",
            "<<meta charset=x>link rel=stylesheet href=//h>", "<meta name=viewport>", "<meta charset=utf-8>",
            "<link rel=stylesheet href=x>", "<title>", "</title><p>ok</p>",
        )
        repeat(5000) {
            val html = buildString { repeat(1 + rng.nextInt(9)) { append(pieces[rng.nextInt(pieces.size)]) } }
            val out = text(PageHtml.prepare(html.toByteArray())!!)
            assertTrue(out.startsWith(PageHtml.DOCUMENT_PREFIX))
            val page = out.removePrefix(PageHtml.DOCUMENT_PREFIX)
            assertNoForbidden(page, "mixture: $html")
            assertEquals("mixture did not converge: $html", page, PageHtml.sanitize(page))
        }
    }

    @Test fun cspBlocksScriptsNetworkFramesFormsAndBase() {
        assertTrue(PageHtml.CSP.contains("default-src 'none'"))
        assertTrue(PageHtml.CSP.contains("script-src 'none'"))
        assertTrue(PageHtml.CSP.contains("connect-src 'none'"))
        assertTrue(PageHtml.CSP.contains("frame-src 'none'"))
        assertTrue(PageHtml.CSP.contains("form-action 'none'"))
        assertTrue(PageHtml.CSP.contains("base-uri 'none'"))
        assertTrue(PageHtml.CSP.contains("media-src 'none'"))
        assertTrue(PageHtml.CSP.contains("img-src data:"))
        assertTrue(PageHtml.CSP.contains("style-src 'unsafe-inline'"))
        assertFalse(PageHtml.CSP.contains("unsafe-inline' ;"))
        assertFalse(PageHtml.CSP.contains("script-src 'unsafe-inline'"))
    }

    @Test fun prepareRemovesScriptsAndAddsNoBridge() {
        val out = text(PageHtml.prepare("<head></head><body><script>x()</script><p>ok</p></body>".toByteArray())!!)
        assertEquals(0, Regex("(?i)<script").findAll(out).count())
        assertFalse(out.contains("x()"))
        assertTrue(out.contains("<p>ok</p>"))
        assertFalse(out.contains("pathweft"))
        assertFalse(out.contains("__pw"))
        assertFalse(out.contains("window."))
    }

    @Test fun prepareStripsPreconnectLinkAndAllOtherActiveOrSpeculativeTags() {
        val html = "<head><link rel=\"preconnect\" href=\"http://h/\"><link rel=\"dns-prefetch\" href=\"//h\">" +
            "<link rel=\"stylesheet\" href=\"http://h/a.css\"><meta http-equiv=\"refresh\" content=\"0;url=http://h/\">" +
            "<base href=\"http://h/\"></head><body><script src=\"http://h/x.js\"></script>" +
            "<iframe src=\"http://h/f\"></iframe><object data=\"http://h/o\"></object><embed src=\"http://h/e\">" +
            "<video poster=\"http://h/p\"><source src=\"http://h/v\"></video><audio src=\"http://h/au\"></audio>" +
            "<form action=\"http://h/form\"><input value=\"x\"></form>" +
            "<img src=\"data:image/png;base64,AAAA\" alt=\"A\"><p style=\"color:red\">Text</p></body>"
        val out = text(PageHtml.prepare(html.toByteArray())!!)
        val page = out.removePrefix(PageHtml.DOCUMENT_PREFIX)
        assertNoForbidden(page, "active tags")
        for (gone in listOf("preconnect", "dns-prefetch", "a.css", "http://h/x.js", "http://h/f", "http://h/o",
            "http://h/e", "http://h/p", "http://h/v", "http://h/au", "http://h/form", "refresh")) {
            assertFalse("still shows $gone: $page", page.contains(gone, ignoreCase = true))
        }
        assertTrue(out.contains("data:image/png;base64,AAAA"))
        assertTrue(out.contains("style=\"color:red\""))
        assertTrue(out.contains("Text"))
        assertTrue(out.contains("Content-Security-Policy"))
    }

    @Test fun prepareRemovesAnUnclosedScriptToTheEnd() {
        val out = text(PageHtml.prepare("<body><p>a</p><script>while(true){}</scriptx>".toByteArray())!!)
        val page = out.removePrefix(PageHtml.DOCUMENT_PREFIX)
        assertNoForbidden(page, "unclosed script")
        assertTrue(page.contains("&lt;script"))
        assertTrue(page.contains("<p>a</p>"))
        assertTrue(page.contains("while(true)"))
    }

    @Test fun madePageAndPastedPageShowNoCodeOrTitleText() {
        val made = String(PageModel.madeHtml("Shop", "Hello there", "#E7F3EF"), Charsets.UTF_8)
        val madeOut = PageHtml.prepare(made.toByteArray())!!
        val madePage = text(madeOut).removePrefix(PageHtml.DOCUMENT_PREFIX)
        assertNoForbidden(madePage, "made page")
        assertFalse(madePage.contains("<meta", ignoreCase = true))
        assertFalse(madePage.contains("<title", ignoreCase = true))
        assertFalse(madePage.contains("charset", ignoreCase = true))
        assertFalse(madePage.contains("viewport", ignoreCase = true))
        assertTrue(madePage.contains("<h1>Shop</h1>"))
        assertTrue(madePage.contains("<p>Hello there</p>"))
        assertTrue(text(madeOut).startsWith(PageHtml.DOCUMENT_PREFIX))

        val pasted = "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">" +
            "<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">" +
            "<title>Head Secret</title><link rel=\"stylesheet\" href=\"https://example.org/a.css\">" +
            "<style>body{color:#123456}</style><script>alert(1)</script></head>" +
            "<body><h1>Body Title</h1><p>Body text</p></body></html>"
        val pastedOut = PageHtml.prepare(pasted.toByteArray())!!
        val pastedPage = text(pastedOut).removePrefix(PageHtml.DOCUMENT_PREFIX)
        assertNoForbidden(pastedPage, "pasted page")
        for (gone in listOf("<meta", "<title", "<link", "<script", "charset", "viewport", "Head Secret", "alert(1)",
            "stylesheet", "example.org")) {
            assertFalse("pasted page still shows $gone: $pastedPage", pastedPage.contains(gone, ignoreCase = true))
        }
        assertTrue(pastedPage.contains("<h1>Body Title</h1>"))
        assertTrue(pastedPage.contains("<p>Body text</p>"))
        assertTrue(pastedPage.contains("body{color:#123456}"))
        assertTrue(text(pastedOut).startsWith(PageHtml.DOCUMENT_PREFIX))
    }

    @Test fun aSixtyFourKilobytePageOfUnclosedScriptsIsQuick() {
        val bytes = "<script".repeat(9000).toByteArray()
        assertTrue(bytes.size <= PageHtml.HTML_LIMIT)
        val start = System.nanoTime()
        val out = PageHtml.prepare(bytes)
        val ms = (System.nanoTime() - start) / 1_000_000
        assertNotNull(out)
        assertTrue("took $ms ms", ms < 1000)
        assertNoForbidden(text(out!!).removePrefix(PageHtml.DOCUMENT_PREFIX), "many unclosed scripts")
        val tags = "<script>".repeat(8000).toByteArray()
        assertTrue(tags.size <= PageHtml.HTML_LIMIT)
        val start2 = System.nanoTime()
        val out2 = PageHtml.prepare(tags)
        val ms2 = (System.nanoTime() - start2) / 1_000_000
        assertNotNull(out2)
        assertTrue("many open scripts took $ms2 ms", ms2 < 1000)
        assertNoForbidden(text(out2!!).removePrefix(PageHtml.DOCUMENT_PREFIX), "many open scripts")
    }

    @Test fun titleIsTakenCleanedAndLimited() {
        assertEquals("Hello", PageHtml.title("<html><head><title>  Hello \n world </title></head>".toByteArray())?.take(5))
        assertEquals("Hello world", PageHtml.title("<title>  Hello \n\t world </title>".toByteArray()))
        assertEquals("AB", PageHtml.title("<TITLE lang=\"en\">\u0000A\u202eB</TITLE>".toByteArray()))
        assertNull(PageHtml.title("<html><body>no title</body></html>".toByteArray()))
        assertNull(PageHtml.title("<title>   \n </title>".toByteArray()))
    }

    @Test fun cleanLineRemovesControlsAndFormatCharactersAndCollapsesSpaces() {
        assertEquals("Aman", PageHtml.cleanLine("Aman"))
        assertEquals("A B", PageHtml.cleanLine("  A\u0000\t\n B  "))
        assertEquals("AB", PageHtml.cleanLine("A\u202e\u2066\u200bB"))
        assertEquals("", PageHtml.cleanLine("\u0000\u0007\u000b"))
        assertEquals("a b", PageHtml.cleanLine("a\u00a0b"))
    }

    @Test fun cleanLineLimitsByCodePointsWithoutSplittingEmoji() {
        val out = PageHtml.cleanLine("ab\uD83D\uDE00cd", 3)
        assertEquals("ab\uD83D\uDE00", out)
        assertEquals(3, out.codePointCount(0, out.length))
    }

    @Test fun cleanLineNeverInterpretsHtml() {
        assertEquals("<b>Hi</b>", PageHtml.cleanLine("<b>Hi</b>"))
    }
}
