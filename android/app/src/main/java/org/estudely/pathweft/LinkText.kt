package org.estudely.pathweft

/**
 * The links in one chat message (mute-and-links design B): our own small parser, no Android types,
 * so the JVM tests fix what counts on every Android version. It runs on the text as shown, after
 * `FeedText.clean` removed direction marks and most invisible characters, so what is seen is parsed.
 *
 * One pass over the words and a constant number of passes over each word: linear even on hostile
 * text. A word that is not a clean, whole address is plain text, never a shortened link: [Link.url]
 * is the address with scheme and host in lower case and the rest unchanged, exactly as opened.
 */
internal object LinkText {
    /** At most this many characters (design rule 7); a message itself holds far fewer. */
    const val MAX_CHARS = 2048

    /**
     * One link in the message text. [start] and [end] are char offsets into that text (UTF-16, so
     * an emoji before it takes two). [host] is the host with its port when it has one, in lower
     * case, never shortened. [invite] marks a Pathweft invite address (`pathweft.com` or
     * `www.pathweft.com`, path `/i` or `/i/`, either scheme): those never reach a browser.
     */
    data class Link(
        val start: Int, val end: Int, val url: String, val host: String,
        val http: Boolean, val encoded: Boolean, val invite: Boolean,
    )

    fun find(text: String): List<Link> {
        val links = ArrayList<Link>()
        var word = 0
        val length = text.length
        while (word < length) {
            while (word < length && text[word].isWhitespace()) word++
            val start = word
            while (word < length && !text[word].isWhitespace()) word++
            if (word > start) linkAt(text, start, word)?.let { links += it }
        }
        return links
    }

    /** Opening marks a word may carry before the address (rule 1). */
    private fun prefix(c: Char): Boolean = when (c) {
        '(', '[', '<', '"', '\'', '\u2018', '\u201C', '\u00AB' -> true
        else -> false
    }

    /** Punctuation cut from the end of a word (rule 2); `…` is never cut, see below. */
    private fun trailing(c: Char): Boolean = when (c) {
        '.', ',', ';', ':', '!', '?', '>', '\'', '"', '\u2019', '\u201D', '\u00BB', '\u203A' -> true
        else -> false
    }

    private fun allowed(c: Char): Boolean = when (c) {
        in 'a'..'z', in 'A'..'Z', in '0'..'9' -> true
        '-', '.', '_', '~', ':', '/', '?', '#', '@', '!', '$', '&', '\'', '(', ')', '*', '+', ',',
        ';', '=', '%', '[', ']' -> true
        else -> false
    }

    private fun hex(c: Char): Boolean = c in '0'..'9' || c in 'a'..'f' || c in 'A'..'F'

    private fun lower(c: Char): Char = if (c in 'A'..'Z') (c.code + 32).toChar() else c

    private fun hexValue(c: Char): Int = when (c) {
        in '0'..'9' -> c - '0'
        in 'a'..'f' -> c - 'a' + 10
        in 'A'..'F' -> c - 'A' + 10
        else -> -1
    }

    /**
     * True when the path in [start, end) holds a `%` or a dot segment and its decoded, normalised
     * path is `/i` or `/i/`: percent-decode once, drop empty and `.` segments, resolve `..`.
     * Only ever called for the two Pathweft hosts, on a path already charset-checked.
     */
    private fun normalisedInvitePath(text: String, start: Int, end: Int): Boolean {
        val decoded = StringBuilder(end - start)
        var odd = false
        var index = start
        while (index < end) {
            val c = text[index]
            if (c == '%') {
                odd = true
                val hi = if (index + 1 < end) hexValue(text[index + 1]) else -1
                val lo = if (index + 2 < end) hexValue(text[index + 2]) else -1
                if (hi >= 0 && lo >= 0) {
                    decoded.append((hi * 16 + lo).toChar())
                    index += 3
                } else {
                    decoded.append(c)
                    index++
                }
            } else {
                decoded.append(c)
                index++
            }
        }
        val segments = decoded.toString().split('/')
        val parts = ArrayList<String>()
        for (segment in segments) {
            when (segment) {
                "", "." -> if (segment == ".") odd = true
                ".." -> {
                    odd = true
                    if (parts.isNotEmpty()) parts.removeAt(parts.size - 1)
                }
                else -> parts += segment
            }
        }
        if (!odd) return false
        val normalised = buildString {
            append('/')
            append(parts.joinToString("/"))
            if (parts.isNotEmpty() && segments.last().isEmpty()) append('/')
        }
        return normalised == "/i" || normalised == "/i/"
    }

    private fun linkAt(text: String, wordStart: Int, wordEnd: Int): Link? {
        // Rule 1: the address starts the word, after optional opening marks. Scheme in any case.
        var start = wordStart
        while (start < wordEnd && prefix(text[start])) start++
        if (start >= wordEnd || (text[start] != 'h' && text[start] != 'H')) return null
        val https = text.regionMatches(start, "https://", 0, 8, ignoreCase = true)
        val schemeLength = when {
            https -> 8
            text.regionMatches(start, "http://", 0, 7, ignoreCase = true) -> 7
            else -> return null
        }

        // Rule 2: cut trailing punctuation; a closing bracket only without a partner inside the
        // address, counted once here so a word of brackets stays linear. `…` at the (remaining)
        // end means the text may have been shortened: no link at all.
        var openParen = 0
        var closeParen = 0
        var openBracket = 0
        var closeBracket = 0
        for (index in start until wordEnd) when (text[index]) {
            '(' -> openParen++
            ')' -> closeParen++
            '[' -> openBracket++
            ']' -> closeBracket++
        }
        var end = wordEnd
        while (end > start) {
            val c = text[end - 1]
            when {
                c == '\u2026' -> return null
                c == ')' -> if (closeParen > openParen) { end--; closeParen-- } else break
                c == ']' -> if (closeBracket > openBracket) { end--; closeBracket-- } else break
                trailing(c) -> end--
                else -> break
            }
        }
        if (end - start > MAX_CHARS || end - start <= schemeLength) return null

        // Rule 3: only the ASCII characters a web address allows, a `%` always with two hex
        // digits. Anything else (a backslash, a look-alike letter, a joiner) refuses the word.
        var index = start
        while (index < end) {
            val c = text[index]
            if (c.code > 127 || !allowed(c)) return null
            if (c == '%' && (index + 2 >= end || !hex(text[index + 1]) || !hex(text[index + 2]))) return null
            index++
        }

        // The authority runs to the first `/`, `?` or `#`; rule 4: no `@` inside it.
        val authority = start + schemeLength
        var authorityEnd = authority
        while (authorityEnd < end && text[authorityEnd] != '/' && text[authorityEnd] != '?' &&
            text[authorityEnd] != '#') {
            if (text[authorityEnd] == '@') return null
            authorityEnd++
        }
        if (authorityEnd == authority) return null

        // Rule 6: an optional port, 1 to 65535.
        var hostEnd = authorityEnd
        var colon = -1
        for (at in authority until authorityEnd) if (text[at] == ':') { colon = at; break }
        if (colon >= 0) {
            hostEnd = colon
            if (colon + 1 == authorityEnd) return null
            var port = 0
            for (at in colon + 1 until authorityEnd) {
                val c = text[at]
                if (c !in '0'..'9') return null
                port = port * 10 + (c - '0')
                if (port > 65535) return null
            }
            if (port == 0) return null
        }

        // Rule 5: the host needs at least two parts of letters, digits and inner hyphens, each at
        // most 63 characters and 253 together (dots in). The last part is letters only, or starts
        // with `xn--`. Numeric addresses, `localhost` and a trailing dot are therefore refused.
        if (hostEnd - authority > 253) return null
        var labels = 0
        var encoded = false
        var labelStart = authority
        while (labelStart <= hostEnd) {
            var labelEnd = labelStart
            while (labelEnd < hostEnd && text[labelEnd] != '.') labelEnd++
            val length = labelEnd - labelStart
            if (length !in 1..63) return null
            val xn = length >= 4 && lower(text[labelStart]) == 'x' && lower(text[labelStart + 1]) == 'n' &&
                text[labelStart + 2] == '-' && text[labelStart + 3] == '-'
            if (xn) encoded = true
            val lastLabel = labelEnd == hostEnd
            for (inside in labelStart until labelEnd) {
                val c = text[inside]
                val letter = c in 'a'..'z' || c in 'A'..'Z'
                val digit = c in '0'..'9'
                if (!letter && !digit && c != '-') return null
                if (c == '-' && (inside == labelStart || inside == labelEnd - 1)) return null
                if (lastLabel && !xn && !letter) return null
            }
            labels++
            if (labelEnd == hostEnd) break
            labelStart = labelEnd + 1
        }
        if (labels < 2) return null

        // Scheme and host in lower case; the rest stays unchanged.
        val host = StringBuilder(hostEnd - authority)
        for (inside in authority until hostEnd) host.append(lower(text[inside]))
        val url = StringBuilder(end - start)
        url.append(if (https) "https://" else "http://")
        url.append(host)
        url.append(text, hostEnd, end)
        val shownHost = if (colon >= 0) host.toString() + text.substring(colon, authorityEnd) else host.toString()

        // An invite (design B): this host with path `/i` or `/i/`, for both schemes. It is a
        // candidate only; `InviteLink.parse` still decides on the normalized address. A path with
        // a `%` or a dot segment is also a candidate when its decoded, normalised path is `/i` or
        // `/i/` (Android compares the decoded path for app links, so an encoded `/i` must never
        // reach a browser sheet); every other path on these hosts stays an ordinary link.
        var invite = false
        if ((host.toString() == "pathweft.com" || host.toString() == "www.pathweft.com") &&
            authorityEnd < end && text[authorityEnd] == '/') {
            var pathEnd = authorityEnd
            while (pathEnd < end && text[pathEnd] != '?' && text[pathEnd] != '#') pathEnd++
            val pathLength = pathEnd - authorityEnd
            invite = pathLength == 2 && text[authorityEnd + 1] == 'i' ||
                pathLength == 3 && text[authorityEnd + 1] == 'i' && text[authorityEnd + 2] == '/' ||
                normalisedInvitePath(text, authorityEnd, pathEnd)
        }
        return Link(start, end, url.toString(), shownHost, http = !https, encoded = encoded, invite = invite)
    }
}
