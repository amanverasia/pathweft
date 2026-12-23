package org.estudely.pathweft

/**
 * Display rules for feeds. Feed names and post text come from other people, so they are shown as plain
 * text only: control and direction-changing characters are removed and the length is capped. Nothing here
 * ever builds HTML or links.
 */
object FeedText {
    const val MAX_NAME = 32
    /** The protocol limit is 2048 bytes of text, so no valid post is cut; this only bounds a faulty native answer. */
    const val MAX_POST = 2048
    const val MAX_WARNING = 300
    private const val ELLIPSIS = "…"

    /** Invisible characters that can hide text or reorder what is shown; not covered by ISO control. */
    private val hidden = setOf(0x00AD, 0x061C, 0x115F, 0x1160, 0x200B, 0x200E, 0x200F, 0x2028, 0x2029,
        0x3164, 0xFEFF, 0xFFA0) +
        (0x202A..0x202E) + (0x2060..0x2064) + (0x2066..0x2069)

    /**
     * Strip control characters and cap the length. A tab becomes a space. A line break becomes a space, unless
     * [keepLines] is set, and then at most one blank line is kept in a row.
     */
    fun clean(value: String, max: Int, keepLines: Boolean = false): String {
        val out = StringBuilder()
        var index = 0
        while (index < value.length) {
            val code = value.codePointAt(index)
            index += Character.charCount(code)
            when {
                code == '\n'.code -> out.append(if (keepLines) '\n' else ' ')
                code == '\t'.code -> out.append(' ')
                Character.isISOControl(code) || code in hidden ||
                    Character.getType(code) == Character.SURROGATE.toInt() -> {}
                else -> out.appendCodePoint(code)
            }
        }
        val lines = ArrayList<String>()
        for (line in out.toString().split('\n')) {
            val trimmed = line.trimEnd()
            if (trimmed.isEmpty() && (lines.isEmpty() || lines.last().isEmpty())) continue
            lines.add(trimmed)
        }
        val text = lines.joinToString("\n").trim()
        if (text.codePointCount(0, text.length) <= max) return text
        return text.substring(0, text.offsetByCodePoints(0, max)).trimEnd() + ELLIPSIS
    }

    /**
     * Wrap a name from outside in first-strong isolates (U+2068/U+2069) before putting it in a sentence,
     * so a right-to-left name cannot reorder the words around it. The marks are invisible and are not
     * part of the name itself.
     */
    fun bidiWrap(name: String): String = "\u2068$name\u2069"

    /** The label for a feed: its card name, or the first 8 hex characters of its id when it has none. */
    fun title(name: String?, feedId: String): String =
        name?.let { clean(it, MAX_NAME) }?.takeIf { it.isNotEmpty() }
            ?: clean(feedId, 64).take(8).ifEmpty { "unknown feed" }

    fun postCount(count: Int): String = if (count == 1) "1 post" else "$count posts"

    data class Feed(val key: String, val name: String?, val feedId: String, val posts: Int, val warning: String?)

    data class Post(val number: Long, val text: String, val corrected: Boolean, val expiresMs: Long)

    fun row(feed: Feed): String {
        val first = "${title(feed.name, feed.feedId)} · ${postCount(feed.posts)}"
        val warning = feed.warning?.let { clean(it, MAX_WARNING) }?.takeIf { it.isNotEmpty() }
        return if (warning == null) first else "$first\nWarning: $warning"
    }

    /** The node lists posts oldest first; people read newest first. */
    fun newestFirst(posts: List<Post>): List<Post> = posts.sortedByDescending { it.number }

    fun post(post: Post, expiry: (Long) -> String): String {
        val header = "Post ${post.number}" + (if (post.corrected) " · corrected" else "") +
            " · expires ${expiry(post.expiresMs)}"
        return header + "\n" + clean(post.text, MAX_POST, keepLines = true)
    }
}
