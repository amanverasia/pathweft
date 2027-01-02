package org.estudely.pathweft

/**
 * The locked-down page document. Two steps run before the WebView sees a page (docs/pages-design.md E):
 * first a look-only pass replaces whole script/frame/plugin/template/title elements and single
 * well-formed forbidden tags with one space each, so a normal page shows no markup as text; then the
 * unchanged escaping pass replaces the `<` of every forbidden tag with `&lt;`, repeating until nothing
 * changes. The escaping pass alone is the protection: whatever the first pass does, no forbidden tag
 * may remain after it. Our doctype, charset and strict CSP stand at the very front of the document,
 * before any page byte. Everything the page may load is inline or data:; the WebView also blocks every
 * network request, navigation and script, and runs behind a dead process-wide proxy.
 */
internal object PageHtml {
    const val HTML_LIMIT = 65_536
    const val ORIGIN = "https://pages.invalid/"
    const val CSP =
        "default-src 'none'; script-src 'none'; style-src 'unsafe-inline'; img-src data:; " +
            "font-src data:; media-src 'none'; connect-src 'none'; form-action 'none'; frame-src 'none'; " +
            "base-uri 'none'"
    const val DOCUMENT_PREFIX =
        "<!doctype html><html><head><meta charset=\"utf-8\">" +
            "<meta http-equiv=\"Content-Security-Policy\" content=\"$CSP\"></head><body>"
    private const val MAX_ROUNDS = 4

    /**
     * Tags whose `<` is escaped. `<link>` matters most: a `<link rel="preconnect">` opens a TCP
     * connection before CSP, interception or blockNetworkLoads see a request. Meta is escaped so
     * a meta refresh cannot navigate and no page CSP can weaken ours; script, frames, plugins,
     * media, forms, svg and math have no use in version 1 pages.
     */
    private val forbiddenTags = setOf(
        "link", "meta", "base", "script", "iframe", "frame", "frameset", "object", "applet", "embed",
        "param", "source", "track", "video", "audio", "portal", "form", "svg", "math", "bgsound",
    )

    /** Whole elements removed with their content in the look-only pass when a closing tag exists. */
    private val wholeElements = setOf("script", "noscript", "iframe", "object", "applet", "template", "title")

    private fun isSpaceOrControl(ch: Char): Boolean =
        Character.isWhitespace(ch) || Character.isSpaceChar(ch) || Character.isISOControl(ch)

    private fun isNameChar(ch: Char): Boolean =
        ch != '<' && ch != '>' && ch != '/' && !isSpaceOrControl(ch)

    private fun asciiLower(ch: Char): Char = if (ch in 'A'..'Z') (ch.code + 32).toChar() else ch

    private fun asciiLowerCase(text: String): String {
        val out = CharArray(text.length)
        for (i in text.indices) out[i] = asciiLower(text[i])
        return String(out)
    }

    /** A well-formed tag: `<name …>` or `</name>`, closed by `>`, with no other `<` inside. */
    private class Tag(val name: String, val closing: Boolean, val end: Int)

    private fun parseWellFormedTag(html: String, start: Int): Tag? {
        var i = start + 1
        if (i >= html.length) return null
        var closing = false
        if (html[i] == '/') {
            closing = true
            i++
        }
        val nameStart = i
        while (i < html.length && isNameChar(html[i])) i++
        if (i == nameStart) return null
        val name = asciiLowerCase(html.substring(nameStart, i))
        if (closing) {
            while (i < html.length && isSpaceOrControl(html[i])) i++
            if (i < html.length && html[i] == '>') return Tag(name, true, i + 1)
            return null
        }
        var k = i
        while (k < html.length) {
            val ch = html[k]
            if (ch == '>') return Tag(name, false, k + 1)
            if (ch == '<') return null
            k++
        }
        return null
    }

    private class Close(val start: Int, val end: Int)

    private fun findClosingTag(lower: String, from: Int, name: String): Close? {
        val needle = "</$name"
        var pos = lower.indexOf(needle, from)
        while (pos >= 0) {
            var j = pos + needle.length
            if (j < lower.length) {
                val next = lower[j]
                if (isSpaceOrControl(next) || next == '>' || next == '/') {
                    while (j < lower.length && isSpaceOrControl(lower[j])) j++
                    if (j < lower.length && lower[j] == '>') return Close(pos, j + 1)
                }
            }
            pos = lower.indexOf(needle, pos + 1)
        }
        return null
    }

    /**
     * Look-only first pass: whole script, noscript, iframe, object, applet, template and title
     * elements with their content, and single well-formed tags of every forbidden name (and
     * closing title tags), become one space each. Case-insensitive and linear in the input; an
     * unclosed script-like element is left for [sanitize] to escape.
     */
    private fun stripForLooks(html: String): String {
        val len = html.length
        val lower = asciiLowerCase(html)
        val noClose = HashSet<String>()
        val out = StringBuilder(len)
        var i = 0
        while (i < len) {
            val ch = html[i]
            if (ch != '<') {
                out.append(ch)
                i++
                continue
            }
            val tag = parseWellFormedTag(html, i)
            if (tag == null) {
                out.append('<')
                i++
                continue
            }
            if (tag.name in wholeElements && !tag.closing) {
                if (!noClose.contains(tag.name)) {
                    val close = findClosingTag(lower, tag.end, tag.name)
                    if (close != null) {
                        out.append(' ')
                        i = close.end
                        continue
                    }
                    noClose.add(tag.name)
                }
                // An unclosed element is never removed here: it stays for the escaping pass.
                out.append('<')
                i++
                continue
            }
            if (tag.name in forbiddenTags || tag.name == "title") {
                out.append(' ')
                i = tag.end
                continue
            }
            out.append('<')
            i++
        }
        return out.toString()
    }

    /** True when the `<` at [start] starts a forbidden start or end tag, including broken spellings. */
    private fun forbiddenAt(html: String, start: Int): Boolean {
        var i = start + 1
        if (i >= html.length) return false
        if (html[i] == '!') return false
        // Conservative: skip spaces/control characters before and after a slash, so odd
        // spellings are escaped too; the HTML parser is stricter, never looser, than this.
        while (i < html.length && isSpaceOrControl(html[i])) i++
        if (i < html.length && html[i] == '/') i++
        while (i < html.length && isSpaceOrControl(html[i])) i++
        if (i >= html.length) return false
        val name = StringBuilder()
        while (i < html.length) {
            val ch = html[i]
            if (isSpaceOrControl(ch) || ch == '/' || ch == '>' || ch == '<') break
            if (!Character.isISOControl(ch)) name.append(ch.lowercaseChar())
            i++
        }
        return name.toString() in forbiddenTags
    }

    /** True when the page itself contains any forbidden tag markup (used when PROXY_OVERRIDE is missing). */
    fun containsForbiddenTag(html: String): Boolean {
        for (i in html.indices) if (html[i] == '<' && forbiddenAt(html, i)) return true
        return false
    }

    /**
     * Escapes the `<` of every forbidden tag, repeating over the changed text until nothing changes.
     * Returns null when it still cannot settle after [MAX_ROUNDS] rounds.
     */
    fun sanitize(html: String): String? {
        var current = html
        repeat(MAX_ROUNDS) {
            val out = StringBuilder(current.length + 16)
            var changed = false
            for (i in current.indices) {
                val ch = current[i]
                if (ch == '<' && forbiddenAt(current, i)) {
                    out.append("&lt;")
                    changed = true
                } else {
                    out.append(ch)
                }
            }
            if (!changed) return current
            current = out.toString()
        }
        return if (containsForbiddenTag(current)) null else current
    }

    /** Strips markup for looks, then escapes every forbidden tag; puts our doctype, charset and CSP at the front. */
    fun prepare(html: ByteArray): ByteArray? {
        val visible = stripForLooks(String(html, Charsets.UTF_8))
        val cleaned = sanitize(visible) ?: return null
        return (DOCUMENT_PREFIX + cleaned).toByteArray(Charsets.UTF_8)
    }

    private val titleRe = Regex("(?is)<title[^>]*>(.*?)</title>")

    /** Extracts the text of <title>…</title>, cleaned to one line; null when absent or empty. */
    fun title(html: ByteArray): String? {
        val text = String(html, Charsets.UTF_8)
        val m = titleRe.find(text) ?: return null
        return cleanLine(m.groupValues[1], 80).takeIf { it.isNotEmpty() }
    }

    /**
     * Plain one-line text for a native label: control and format characters removed, runs of
     * whitespace collapsed to one space, trimmed and cut to [max] code points. Never HTML.
     */
    fun cleanLine(raw: String, max: Int = 80): String {
        val out = StringBuilder()
        var pendingSpace = false
        var i = 0
        var count = 0
        while (i < raw.length && count < max) {
            val cp = raw.codePointAt(i)
            i += Character.charCount(cp)
            val type = Character.getType(cp)
            when {
                Character.isWhitespace(cp) || Character.isSpaceChar(cp) -> if (out.isNotEmpty()) pendingSpace = true
                type == Character.CONTROL.toInt() || type == Character.FORMAT.toInt() || cp == 0x2028 || cp == 0x2029 -> {}
                else -> {
                    if (pendingSpace) {
                        out.append(' ')
                        pendingSpace = false
                        count++
                        if (count >= max) break
                    }
                    out.appendCodePoint(cp)
                    count++
                }
            }
        }
        return out.toString().trim()
    }
}
