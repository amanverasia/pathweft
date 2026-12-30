package org.estudely.pathweft

/** A largest invite plus the share sentence around it. */
internal const val MAX_PASTED_CHARS = QrFrameDecoder.MAX_INTERNET_INVITE_CHARS + 1024

/** Keep surrounding share text out of the bridge. Rust still validates the complete token. */
internal fun inviteToken(text: String): String? {
    if (text.length > MAX_PASTED_CHARS) return null
    return text.splitToSequence(' ', '\n', '\r', '\t')
        // Some apps wrap a link in quotes or brackets, or end the sentence after it.
        .map { it.trim('"', '\'', '<', '>', '(', ')', '[', ']', '.', ',', ';', '!', '?', '“', '”') }
        .firstOrNull { it.startsWith(QrFrameDecoder.INTERNET_INVITE_PREFIX) }
        ?.takeIf { it.length <= QrFrameDecoder.MAX_INTERNET_INVITE_CHARS }
}
