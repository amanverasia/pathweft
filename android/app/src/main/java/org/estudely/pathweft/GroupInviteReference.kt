package org.estudely.pathweft

/**
 * The text check for a group invitation reference (`PGI1…`) before it is sent to the node. It stops text that can
 * never be a reference (wrong start, too long, characters a reference never holds) and the node's strict decoder
 * still has the last word, so a reference this check lets through can still be refused with the node's message.
 */
internal object GroupInviteReference {
    private val body = Regex("[A-Za-z0-9_-]+")

    /** The text that is sent: what was pasted or scanned without the spaces and line breaks around it. */
    fun clean(raw: String): String = raw.trim()

    /** Null when [raw] may be sent to the node, otherwise a plain-English reason. */
    fun problem(raw: String): String? {
        val text = clean(raw)
        return when {
            text.isEmpty() -> "Paste or scan an invitation reference first."
            !text.startsWith(QrFrameDecoder.GROUP_INVITE_PREFIX) ->
                "An invitation reference starts with ${QrFrameDecoder.GROUP_INVITE_PREFIX}."
            text.length > QrFrameDecoder.MAX_GROUP_INVITE_CHARS ->
                "An invitation reference has at most ${QrFrameDecoder.MAX_GROUP_INVITE_CHARS} characters."
            !body.matches(text.substring(QrFrameDecoder.GROUP_INVITE_PREFIX.length)) ->
                "After ${QrFrameDecoder.GROUP_INVITE_PREFIX} an invitation reference has only letters, digits, - and _."
            else -> null
        }
    }
}
