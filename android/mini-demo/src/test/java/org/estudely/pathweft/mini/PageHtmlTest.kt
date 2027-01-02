package org.estudely.pathweft.mini

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class PageHtmlTest {
    @Test
    fun guardCspAndBootstrapComeBeforePageScripts() {
        val html = """<!doctype html><html><head><title>Chess</title><script>window.ran=true</script></head><body>hi</body></html>"""
        val out = String(PageHtml.prepare(html.toByteArray()), Charsets.UTF_8)
        val csp = out.indexOf("Content-Security-Policy")
        val bootstrap = out.indexOf("window.pathweft")
        val pageScript = out.indexOf("window.ran")
        assertTrue(csp > 0)
        assertTrue(bootstrap > csp)
        assertTrue(pageScript > bootstrap)
        assertTrue(out.contains("default-src 'none'"))
        assertTrue(out.contains("connect-src 'none'"))
        assertTrue(out.contains("post:function"))
        assertTrue(out.contains("storage:"))
        assertTrue(out.contains("onState:function"))
        assertEquals("Chess", PageHtml.title(out.toByteArray()))
    }

    @Test
    fun pagesWithoutHeadOrHtmlStillGetTheGuard() {
        val bare = "<p>Just a fragment</p>".toByteArray()
        val out = String(PageHtml.prepare(bare), Charsets.UTF_8)
        assertTrue(out.indexOf("Content-Security-Policy") < out.indexOf("Just a fragment"))
        assertTrue(out.indexOf("window.pathweft") < out.indexOf("Just a fragment"))
        val rooted = "<html lang=\"en\"><body><p>x</p></body></html>".toByteArray()
        val rootedOut = String(PageHtml.prepare(rooted), Charsets.UTF_8)
        assertTrue(rootedOut.contains("<html lang=\"en\"><head>"))
        assertTrue(rootedOut.indexOf("window.pathweft") < rootedOut.indexOf("<p>x</p>"))
    }

    @Test
    fun titleIsReadAndMissingTitleIsNull() {
        assertEquals("My page", PageHtml.title("<html><head><TITLE>  My\n page </TITLE></head></html>".toByteArray()))
        assertEquals(null, PageHtml.title("<p>no title</p>".toByteArray()))
        assertFalse(PageHtml.prepare("<p>x</p>".toByteArray()).isEmpty())
    }

    @Test
    fun rateLimiterSlidesItsWindow() {
        val limiter = SlidingRateLimiter(3, 1000L)
        assertTrue(limiter.allow(0))
        assertTrue(limiter.allow(100))
        assertTrue(limiter.allow(200))
        assertFalse(limiter.allow(999))
        assertTrue(limiter.allow(1000))
        assertFalse(limiter.allow(1001))
        assertTrue(limiter.allow(1100))
        assertTrue(limiter.allow(1200))
        assertFalse(limiter.allow(1300))
    }
}
