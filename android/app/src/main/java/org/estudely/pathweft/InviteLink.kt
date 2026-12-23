package org.estudely.pathweft

import java.io.ByteArrayOutputStream
import java.nio.ByteBuffer
import java.nio.charset.CodingErrorAction
import java.nio.charset.StandardCharsets

/**
 * An invite link (design 3.3, job step 3): `https://pathweft.com/i#n=<name>&i=<invite body>`.
 *
 * The part after `#` never reaches the website, and the invite body is the payload of the existing
 * invite text, unchanged: no new crypto and no change of the invite format. The name is only a claim
 * by whoever sent the link; nothing here treats it as verified, and callers must not save or show it
 * as fact without the person's own tap. Pure string logic (no Android types), so the JVM tests cover
 * every refused form. Links are never logged anywhere.
 */
internal data class InviteLink(val name: String?, val inviteText: String) {
    /** The invite body alone, as it stands in the link after `i=`. */
    val body: String get() = inviteText.removePrefix(QrFrameDecoder.INTERNET_INVITE_PREFIX)

internal companion object {
    const val PREFIX = "https://pathweft.com/i#"

    private val BODY = Regex("[A-Za-z0-9_-]+")
    private val TRIM = charArrayOf('"', '\'', '<', '>', '(', ')', '[', ']', '.', ',', ';', '!', '?', '“', '”')

    /** The link for [inviteText] (the whole existing invite text), with the sender's claimed [name] when given. */
    fun build(name: String?, inviteText: String): String? {
        val link = fromInvite(name, inviteText) ?: return null
        return link.toUrl()
    }

    /** The parsed link for an existing invite text, or null when the text is not a well-formed invite. */
    fun fromInvite(name: String?, inviteText: String): InviteLink? {
        val body = inviteBody(inviteText) ?: return null
        val cleaned = name?.let { FeedText.clean(it, Contacts.MAX_NAME) }?.takeIf { it.isNotEmpty() }
        return InviteLink(cleaned, inviteText)
    }

    /**
     * Parse one whole link, refusing everything else: not exactly scheme `https`, host `pathweft.com`
     * (no user info, no port, no other spelling), path `/i`, no query, no second fragment; exactly the
     * known keys `n` (once, optional) and `i` (once, required); the invite within the pasted-invite
     * length caps; the name within the name cap and cleaned like other names from outside.
     */
    fun parse(url: String): InviteLink? {
        if (url.length > MAX_PASTED_CHARS) return null
        if (!url.startsWith(PREFIX)) return null
        val fragment = url.substring(PREFIX.length)
        if (fragment.isEmpty()) return null
        if (fragment.any { it <= ' ' || it == '\u007F' || it == '#' || it == '?' || it == '\\' }) return null
        val parts = fragment.split('&')
        if (parts.size > 2) return null
        var name: String? = null
        var seenName = false
        var body: String? = null
        for (part in parts) {
            val eq = part.indexOf('=')
            if (eq <= 0 || eq != part.lastIndexOf('=')) return null
            val value = part.substring(eq + 1)
            when (part.substring(0, eq)) {
                "n" -> {
                    if (seenName) return null
                    seenName = true
                    name = percentDecodeName(value) ?: return null
                }
                "i" -> {
                    if (body != null) return null
                    body = value
                }
                else -> return null
            }
        }
        val inviteBody = body?.takeIf(::validBody) ?: return null
        return InviteLink(name, QrFrameDecoder.INTERNET_INVITE_PREFIX + inviteBody)
    }

    /** The first well-formed link token inside a longer pasted or shared message, like [inviteToken] for the old text. */
    fun inMessage(text: String): InviteLink? {
        if (text.length > MAX_PASTED_CHARS) return null
        return text.splitToSequence(' ', '\n', '\r', '\t')
            .map { it.trim(*TRIM) }
            .firstOrNull { it.startsWith(PREFIX) }
            ?.let { parse(it) }
    }

    /** A token that tries to be one of these links, well-formed or not, so callers can refuse it by name. */
    fun looksLike(text: String): Boolean {
        if (text.length > MAX_PASTED_CHARS) return false
        return text.splitToSequence(' ', '\n', '\r', '\t').any { it.trim(*TRIM).startsWith(PREFIX) }
    }

    private fun inviteBody(inviteText: String): String? {
        if (inviteText.length > QrFrameDecoder.MAX_INTERNET_INVITE_CHARS) return null
        val body = inviteText.removePrefix(QrFrameDecoder.INTERNET_INVITE_PREFIX)
        return body.takeIf { body.length == inviteText.length - QrFrameDecoder.INTERNET_INVITE_PREFIX.length && validBody(it) }
    }

    private fun validBody(body: String): Boolean =
        body.isNotEmpty() &&
            QrFrameDecoder.INTERNET_INVITE_PREFIX.length + body.length <= QrFrameDecoder.MAX_INTERNET_INVITE_CHARS &&
            BODY.matches(body)

    internal fun encodeName(value: String): String {
        val out = StringBuilder()
        for (byte in value.toByteArray(StandardCharsets.UTF_8)) {
            val b = byte.toInt() and 0xFF
            val c = b.toChar()
            if (c in 'A'..'Z' || c in 'a'..'z' || c in '0'..'9' || c == '-' || c == '.' || c == '_' || c == '~') out.append(c)
            else out.append('%').append("0123456789ABCDEF"[b shr 4]).append("0123456789ABCDEF"[b and 0xF])
        }
        return out.toString()
    }

    /** Strict percent-decoding of the name: bad escapes and invalid UTF-8 refuse the whole link. */
    private fun percentDecodeName(value: String): String? {
        if (value.isEmpty()) return null
        val bytes = ByteArrayOutputStream()
        var index = 0
        while (index < value.length) {
            val c = value[index]
            when {
                c == '%' -> {
                    if (index + 2 >= value.length) return null
                    val hi = hex(value[index + 1]) ?: return null
                    val lo = hex(value[index + 2]) ?: return null
                    bytes.write(hi * 16 + lo)
                    index += 3
                }
                c.code < 0x80 -> {
                    bytes.write(c.code)
                    index++
                }
                else -> {
                    val codePoint = value.codePointAt(index)
                    bytes.write(String(Character.toChars(codePoint)).toByteArray(StandardCharsets.UTF_8))
                    index += Character.charCount(codePoint)
                }
            }
        }
        val decoded = runCatching {
            StandardCharsets.UTF_8.newDecoder()
                .onMalformedInput(CodingErrorAction.REPORT)
                .onUnmappableCharacter(CodingErrorAction.REPORT)
                .decode(ByteBuffer.wrap(bytes.toByteArray())).toString()
        }.getOrNull() ?: return null
        // Length cap first (over-long refuses, never a silent cut), then the outside-name cleaning.
        if (decoded.codePointCount(0, decoded.length) > Contacts.MAX_NAME) return null
        return FeedText.clean(decoded, Contacts.MAX_NAME).takeIf { it.isNotEmpty() }
    }

    private fun hex(c: Char): Int? = when (c) {
        in '0'..'9' -> c - '0'
        in 'a'..'f' -> c - 'a' + 10
        in 'A'..'F' -> c - 'A' + 10
        else -> null
    }
}
}

/**
 * This link as a URL string, canonical form: `n` first when named, then `i` last. Keeping `i` last is
 * safe for a link inside a message: the punctuation trimmed from a token's end never touches the body,
 * and the last character of a signed invite is never '-' or '_', so nothing at the end is lost or read
 * as part of the next word.
 */
internal fun InviteLink.toUrl(): String = buildString {
    append(InviteLink.PREFIX)
    name?.let { append("n=").append(InviteLink.encodeName(it)).append('&') }
    append("i=").append(body)
}
