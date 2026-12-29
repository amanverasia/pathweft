package org.estudely.pathweft

import org.json.JSONObject
import java.text.BreakIterator
import java.text.Normalizer
import java.util.Locale

/*
 * Search in the built-in chat's own messages (0.3.23, D-120/E-107). Everything here is pure: it works over the
 * texts the chat screens already read from the node (owner-only `personal_messages` and the built-in chat's
 * `group_messages`, the same reads GroupChatActivity makes). Nothing is written to disk, logged or sent anywhere,
 * and no new node surface is added, so another app cannot use this search: it has no operation to call. The caller
 * (ChatSearchViews) keeps the loaded texts and the results only while the search panel is open and clears them when
 * it closes.
 *
 * Matching: case-insensitive and accent-insensitive, every word of the query must occur. Folding uses NFD and
 * drops combining marks only on Latin, Greek and Cyrillic letters (where they are accents); on every other script
 * the marks are kept, because they carry the word (the halant and vowel signs of Indic scripts, the tones and
 * vowels of Southeast Asian ones). The joiners ZWJ/ZWNJ are dropped, Hangul syllables are not decomposed into
 * jamo, and lowercasing uses Locale.ROOT, so the result does not depend on the phone's language. The four Turkish
 * i letters (i, I, İ, ı) all fold to "i": a search cannot tell them apart, so no query misses a word because of
 * which i it was typed with. Greek final sigma (ς) equals sigma, and ß (and ẞ) equals "ss". CJK and Hangul
 * characters are words by themselves, so one such character is enough to search; other scripts need at least two
 * characters. Snippets are cut only at grapheme boundaries, so a mark is never shown half a character.
 *
 * Known limit: a long text that its sender split over two messages is searched message by message, so a phrase
 * that spans the split is not found as a whole.
 */

/** How [original] folds for matching, and where each folded character came from in the original. */
internal data class Folded(val text: String, val origStart: IntArray, val origEnd: IntArray) {
    override fun equals(other: Any?): Boolean =
        other is Folded && text == other.text && origStart.contentEquals(other.origStart) && origEnd.contentEquals(other.origEnd)

    override fun hashCode(): Int = 31 * text.hashCode() + origStart.hashCode() + 31 * origEnd.hashCode()
}

internal object ChatSearchFold {
    /** One mark of the query or the text may take this many folded characters at most; the fold never grows a text. */
    fun fold(original: String): Folded {
        val out = StringBuilder(original.length)
        val starts = ArrayList<Int>(original.length)
        val ends = ArrayList<Int>(original.length)
        var index = 0
        var lastBase = 0
        while (index < original.length) {
            val point = original.codePointAt(index)
            // A combining mark that arrives on its own (as in "E" + U+0301) takes its script from the letter before it.
            if (Character.getType(point) != Character.NON_SPACING_MARK.toInt()) lastBase = point
            val width = Character.charCount(point)
            when (point) {
                0x200C, 0x200D -> Unit // ZWNJ/ZWJ: keeping them only makes equal words differ.
                0x0130, 0x0131, 0x0049, 0x0069 -> { // İ ı I i: one letter for searching (see the file note).
                    out.append('i')
                    starts += index
                    ends += index + width
                }
                0x03C2 -> { // Greek final sigma: the same letter as σ at a word's end.
                    out.append('σ')
                    starts += index
                    ends += index + width
                }
                0x00DF, 0x1E9E -> { // ß / ẞ equals "ss"; both folded letters point at this one character.
                    out.append("ss")
                    starts += index
                    ends += index + width
                    starts += index
                    ends += index + width
                }
                in 0xAC00..0xD7A3 -> { // Hangul syllable: never split it into jamo.
                    out.appendCodePoint(point)
                    starts += index
                    ends += index + width
                }
                else -> {
                    val decomposed = Normalizer.normalize(original.substring(index, index + width), Normalizer.Form.NFD)
                    var at = 0
                    while (at < decomposed.length) {
                        val inner = decomposed.codePointAt(at)
                        val innerWidth = Character.charCount(inner)
                        if (!dropMark(inner, if (Character.getType(point) == Character.NON_SPACING_MARK.toInt()) lastBase else point)) {
                            val lowered = decomposed.substring(at, at + innerWidth).lowercase(Locale.ROOT)
                            for (ch in lowered) {
                                out.append(ch)
                                starts += index
                                ends += index + width
                            }
                        }
                        at += innerWidth
                    }
                }
            }
            index += width
        }
        return Folded(out.toString(), starts.toIntArray(), ends.toIntArray())
    }

    /**
     * Combining marks are accents only on Latin, Greek and Cyrillic letters. On every other script — Indic,
     * Southeast Asian and the rest — they carry the word itself, so they are kept: this drops as little as
     * possible while still ignoring accents, instead of enumerating the scripts to spare.
     */
    private fun dropMark(point: Int, base: Int): Boolean =
        Character.getType(point) == Character.NON_SPACING_MARK.toInt() && ACCENTED_BLOCKS.any { base in it }

    private val ACCENTED_BLOCKS = listOf(
        0x0000..0x007F, // Basic Latin
        0x0080..0x024F, // Latin-1 Supplement, Latin Extended-A/B
        0x1E00..0x1EFF, // Latin Extended Additional
        0x0250..0x02AF, // IPA Extensions (Latin letters)
        0x0370..0x03FF, // Greek and Coptic
        0x1F00..0x1FFF, // Greek Extended
        0x0400..0x04FF, // Cyrillic
        0x0500..0x052F, // Cyrillic Supplement
        0x2DE0..0x2DFF, // Cyrillic Extended-A
        0xA640..0xA69F, // Cyrillic Extended-B
        0x1C80..0x1C8F, // Cyrillic Extended-C
    )

    /** The folded words of a query: every one of them must occur in a text for the text to match. */
    fun terms(query: String): List<String> = fold(query).text.split(WHITESPACE).filter { it.isNotEmpty() }

    private val WHITESPACE = Regex("\\s+")

    fun matches(foldedText: String, terms: List<String>): Boolean = terms.all { it in foldedText }

    /** Whether searching may start: two characters, or one where a character is a word (CJK, Hangul). */
    fun canSearch(query: String): Boolean {
        val trimmed = query.trim()
        var count = 0
        var wordChar = false
        var index = 0
        while (index < trimmed.length) {
            val point = trimmed.codePointAt(index)
            index += Character.charCount(point)
            count++
            if (CJK.any { point in it }) wordChar = true
        }
        return count >= 2 || (count == 1 && wordChar)
    }

    private val CJK: List<IntRange> = listOf(
        0x1100..0x11FF, // Hangul Jamo
        0x2E80..0x31FF, // CJK radicals, Kangxi, ideographic description; Hiragana and Katakana sit inside
        0x3040..0x30FF, // Hiragana, Katakana
        0x3400..0x4DBF, // CJK Ext A
        0x4E00..0x9FFF, // CJK Unified
        0xA960..0xA97F, // Hangul Jamo Ext A
        0xAC00..0xD7AF, // Hangul syllables
        0xF900..0xFAFF, // CJK compatibility ideographs
        0xFF66..0xFF9D, // halfwidth Katakana
        0x20000..0x2FA1F, // CJK Ext B and compatibility supplement
    )

    /** A short piece of [original] around its first match, with the matches inside it as ranges (end excluded). */
    data class Snippet(val text: String, val marks: List<IntRange>)

    const val BEFORE = 40
    const val AFTER = 80
    private const val MOST_MARKS = 40

    fun snippet(original: String, terms: List<String>): Snippet = snippet(original, fold(original), terms)

    /** As [snippet] over an already-folded text, so a loaded message is folded once, not once per query. */
    fun snippet(original: String, folded: Folded, terms: List<String>): Snippet {
        var anchor = Int.MAX_VALUE
        for (term in terms) {
            val at = folded.text.indexOf(term)
            if (at >= 0 && at < anchor) anchor = at
        }
        if (anchor == Int.MAX_VALUE || folded.origStart.isEmpty()) return Snippet(original, emptyList())
        val anchorOrig = folded.origStart[anchor]
        // Cut only between whole characters (grapheme clusters): a surrogate pair, a combining sequence or an
        // emoji joined by ZWJ is never shown in halves.
        var from = graphemeAtOrBefore(original, maxOf(0, anchorOrig - BEFORE))
        var until = graphemeAtOrAfter(original, minOf(original.length, anchorOrig + AFTER))
        // Java's character iterator does not keep ZWJ emoji sequences together, so widen a cut that still lands
        // inside one (a joiner, a mark, a variation selector or a skin tone on either side).
        while (from > 0 && unsafeCut(original, from)) from -= Character.charCount(original.codePointBefore(from))
        while (until < original.length && unsafeCut(original, until)) until += Character.charCount(original.codePointAt(until))
        if (until <= from) until = minOf(original.length, from + 1)
        val prefix = if (from > 0) "…" else ""
        val suffix = if (until < original.length) "…" else ""
        val marks = mutableListOf<IntRange>()
        for (term in terms) {
            var at = folded.text.indexOf(term)
            var seen = 0
            while (at >= 0 && seen < MOST_MARKS && marks.size < MOST_MARKS) {
                val start = folded.origStart[at]
                val end = folded.origEnd[at + term.length - 1]
                if (start >= from && end <= until) {
                    val range = (prefix.length + start - from) until (prefix.length + end - from)
                    if (range !in marks) marks += range
                }
                seen++
                at = folded.text.indexOf(term, at + 1)
            }
        }
        marks.sortBy { it.first }
        // Overlapping marks (one word inside another) read as one.
        val merged = mutableListOf<IntRange>()
        for (mark in marks) {
            val last = merged.lastOrNull()
            if (last != null && mark.first <= last.last) merged[merged.lastIndex] = last.first..maxOf(last.last, mark.last)
            else merged += mark
        }
        return Snippet(prefix + original.substring(from, until) + suffix, merged.map { it.first..it.last })
    }

    private fun graphemeAtOrBefore(text: String, index: Int): Int {
        val cuts = BreakIterator.getCharacterInstance()
        cuts.setText(text)
        var boundary = cuts.first()
        var atOrBefore = 0
        while (boundary != BreakIterator.DONE && boundary <= index) {
            atOrBefore = boundary
            boundary = cuts.next()
        }
        return atOrBefore
    }

    /** Whether cutting the text just before [index] would split a character: a mark, joiner or modifier sits there. */
    private fun unsafeCut(text: String, index: Int): Boolean {
        if (index <= 0 || index >= text.length) return false
        if (text[index].isLowSurrogate()) return true
        val at = text.codePointAt(index)
        val before = text.codePointBefore(index)
        val type = Character.getType(at)
        return before == 0x200D || at == 0x200D ||
            type == Character.NON_SPACING_MARK.toInt() || type == Character.ENCLOSING_MARK.toInt() ||
            type == Character.COMBINING_SPACING_MARK.toInt() || at in 0x1F3FB..0x1F3FF
    }

    private fun graphemeAtOrAfter(text: String, index: Int): Int {
        if (index >= text.length) return text.length
        val cuts = BreakIterator.getCharacterInstance()
        cuts.setText(text)
        var boundary = cuts.first()
        while (boundary != BreakIterator.DONE && boundary < index) boundary = cuts.next()
        return if (boundary == BreakIterator.DONE) text.length else boundary
    }
}

/** One chat the search can open, with the name the screen shows for it. */
internal data class SearchChat(val key: ChatKey, val name: String)

/**
 * One stored message, as the chat screen reads it: enough to show a hit and to open the chat at it. [folded] is
 * worked out once, when the message is loaded, so a query never refolds the whole store.
 */
internal data class SearchMessage(
    val chat: ChatKey, val chatName: String, val id: String, val author: String,
    val timeMs: Long, val text: String,
    /** The canonical `start` of the page the chat shows this message on; the chat opens there. */
    val pageStart: Int,
    val folded: Folded = ChatSearchFold.fold(text),
)

/** One message that matches: who wrote it is [SearchMessage.author], resolved to a name by the screen. */
internal data class MessageHit(val message: SearchMessage, val snippet: String, val marks: List<IntRange>)

/** Why a search is incomplete: still reading, stopped early, some chats unreadable, or the network is off. */
internal enum class LoadStop { COMPLETE, LOADING, TIME, AMOUNT, CANCELLED, FAILED, TIMEOUT, NETWORK_OFF }

/** The load behind a search did not cover everything; [failedChats] chats could not be read at all. */
internal data class ChatSearchIncomplete(val failedChats: Int, val stop: LoadStop)

/**
 * What one search shows. [TooShort] until the query is long enough; [Nothing] is the "Nothing found" state and
 * is only for a search that read everything. [Found] also carries an [incomplete] load, and how many hits there
 * were before the caps, so the screen can say when it shows only the newest or the first of them.
 */
internal sealed interface ChatSearchState {
    object TooShort : ChatSearchState
    object Nothing : ChatSearchState
    data class Found(
        val chats: List<SearchChat>, val messages: List<MessageHit>,
        val matchedChats: Int = chats.size, val matchedMessages: Int = messages.size,
        val incomplete: ChatSearchIncomplete? = null,
    ) : ChatSearchState
}

internal object ChatSearch {
    /** Results past this count are cut: the newest ones are kept, in every section. */
    const val MOST_MESSAGES = 200
    const val MOST_CHATS = 50

    /**
     * The hits for [query]: first the chats and people in [names] whose name matches, then the messages in
     * [messages] that match, newest first.
     */
    fun search(
        query: String, names: List<SearchChat>, messages: List<SearchMessage>,
        incomplete: ChatSearchIncomplete? = null,
    ): ChatSearchState {
        if (!ChatSearchFold.canSearch(query)) return ChatSearchState.TooShort
        val terms = ChatSearchFold.terms(query)
        if (terms.isEmpty()) return ChatSearchState.TooShort
        val matchedChats = names.filter { ChatSearchFold.matches(ChatSearchFold.fold(it.name).text, terms) }
        val allHits = messages.mapNotNull { message ->
            if (!ChatSearchFold.matches(message.folded.text, terms)) null
            else {
                val piece = ChatSearchFold.snippet(message.text, message.folded, terms)
                MessageHit(message, piece.text, piece.marks)
            }
        }.sortedWith(compareByDescending<MessageHit> { it.message.timeMs }
            .thenBy { it.message.chatName.lowercase(Locale.ROOT) }
            .thenBy { it.message.id })
        val found = ChatSearchState.Found(matchedChats.take(MOST_CHATS), allHits.take(MOST_MESSAGES),
            matchedChats.size, allHits.size, incomplete)
        // "Nothing found" only when everything was read: an incomplete search says so instead (the screen shows
        // the incomplete note over whatever was found, an empty Found included).
        return if (matchedChats.isEmpty() && allHits.isEmpty() && incomplete == null) ChatSearchState.Nothing else found
    }
}

/**
 * Reads one page of one chat, as [NodeController.readChat] answers it; null stops the load of that chat. A page
 * read that times out or is interrupted throws [SearchStopped], which stops the whole load at once.
 */
internal fun interface SearchPages {
    fun page(key: ChatKey, start: Int): JSONObject?
}

/** A page read was abandoned (a timeout, or the reading thread was interrupted): the load stops, nothing more is asked. */
internal class SearchStopped : Exception("search page read stopped")

/** What a load gathered, and whether it covered every chat: only a complete load may be kept for the next query. */
internal data class LoadResult(
    val messages: List<SearchMessage>, val complete: Boolean, val failedChats: Int, val stop: LoadStop,
)

/**
 * Loads every page of every chat in [chats], through the owner's `chat_texts` read (up to 512 rows a call,
 * the same rows the chat screens page through), so what the node keeps out
 * of a chat (a blocked person, a retracted text, another app's messages) stays out of the search too.
 *
 * Pages are read newest first and counted from the newest, so a message arriving or expiring while the load runs
 * shifts every later page by one: each next page therefore overlaps the previous one by [OVERLAP] messages, and
 * a message already seen (by chat and id) is skipped, its first reading kept. A hit's [SearchMessage.pageStart]
 * is the canonical page of the chat that shows it (a multiple of the node's page size), worked out from its
 * distance from the newest message.
 *
 * The load checks [cancel] before every page and leaves a short [pause] between pages, so closing the panel or
 * changing the query really stops the reading and the node's one worker is never flooded. It stops at
 * [maxMessages] messages, [MAX_PAGES] pages per chat, or [timeMs] on the [now] clock; a chat that cannot be read
 * is counted and skipped, and the load is then incomplete. [onProgress] runs after each chat with everything
 * loaded so far, so results can be shown chat by chat, newest chats first (the order of [chats]).
 */
internal object ChatSearchLoader {
    const val MAX_MESSAGES = 100_000
    const val MAX_PAGES = 512
    const val TIME_MS = 30_000L
    /** Messages repeated from the previous page, so a shift of a few messages during the load misses none. */
    const val OVERLAP = 4
    /** The node's page size, personal and group alike: canonical pages start at its multiples. */
    const val PAGE_SIZE = 32
    /** The pause left between two page reads, so a send never waits behind a run of search reads. */
    const val PAUSE_MS = 5L

    fun load(
        chats: List<SearchChat>, pages: SearchPages, now: () -> Long = System::currentTimeMillis,
        timeMs: Long = TIME_MS, maxMessages: Int = MAX_MESSAGES,
        cancel: () -> Boolean = { false },
        pause: () -> Unit = { try { Thread.sleep(PAUSE_MS) } catch (_: InterruptedException) { throw SearchStopped() } },
        onProgress: ((List<SearchMessage>) -> Unit)? = null,
    ): LoadResult {
        val started = now()
        val loaded = mutableListOf<SearchMessage>()
        val seen = HashSet<Pair<ChatKey, String>>()
        var failedChats = 0
        fun result(stop: LoadStop) = LoadResult(loaded.toList(), stop == LoadStop.COMPLETE, failedChats, stop)
        for (chat in chats) {
            var start = 0
            var read = 0
            var chatFailed = false
            var chatDone = false
            while (!chatDone) {
                if (cancel()) return result(LoadStop.CANCELLED)
                if (now() - started > timeMs) return result(LoadStop.TIME)
                val reply = try {
                    pages.page(chat.key, start)
                } catch (_: SearchStopped) {
                    return result(if (cancel()) LoadStop.CANCELLED else LoadStop.TIMEOUT)
                }
                read++
                if (reply == null || !reply.optBoolean("ok")) { chatFailed = true; break }
                val node = reply.optJSONObject("result")
                val page = node?.let { runCatching { GroupChat.page(it, start) }.getOrNull() }
                if (node == null || page == null) { chatFailed = true; break }
                // Positions count raw node rows, not the messages the chat screen keeps: a group page also holds
                // system rows GroupChat.page drops, and counting only kept rows would put a hit a page too new.
                val rawRows = node.optJSONArray("messages")
                val rawCount = rawRows?.length() ?: page.messages.size
                val rawIndex = HashMap<String, Int>()
                if (rawRows != null) {
                    for (raw in 0 until rawRows.length()) {
                        val id = rawRows.getJSONObject(raw).optString("message_id")
                        if (id.isNotEmpty()) rawIndex.putIfAbsent(id, raw)
                    }
                }
                for ((index, message) in page.messages.withIndex()) {
                    val text = message.text ?: continue
                    if (!seen.add(chat.key to message.id)) continue
                    val fromNewest = start + (rawCount - 1 - (rawIndex[message.id] ?: index))
                    val canonical = (fromNewest / PAGE_SIZE) * PAGE_SIZE
                    loaded += SearchMessage(chat.key, chat.name, message.id, message.author, message.timeMs, text, canonical)
                }
                val next = if (node.has("next_start") && !node.isNull("next_start")) node.optInt("next_start", -1) else -1
                if (next <= start) { chatDone = true; break }
                if (loaded.size >= maxMessages) return result(LoadStop.AMOUNT)
                if (read >= MAX_PAGES) { chatDone = true; break }
                val overlapped = next - OVERLAP
                if (overlapped <= start) { chatDone = true; break }
                start = overlapped
                try {
                    pause()
                } catch (_: SearchStopped) {
                    return result(if (cancel()) LoadStop.CANCELLED else LoadStop.TIMEOUT)
                }
            }
            if (chatFailed) failedChats++
            onProgress?.invoke(loaded.toList())
            if (cancel()) return result(LoadStop.CANCELLED)
            if (now() - started > timeMs) return result(LoadStop.TIME)
        }
        return result(if (failedChats == 0) LoadStop.COMPLETE else LoadStop.FAILED) // no chats at all is complete: nothing failed
    }
}

/** Where opening a hit goes next when its message is (or is not) on the page that was opened. */
internal enum class HighlightMove { FOUND_HERE, TRY_NEWER, TRY_OLDER, GONE }

/**
 * The next step after opening a hit: the move and the start to read next, always worked out from the hit's own
 * [hitStart], never from the page currently shown, so a step can never land back on a page already read. The
 * older neighbouring page is tried first, then the newer one; the hit is gone only after both (or when there
 * is no older page, or the hit already stands on the newest page).
 */
internal fun highlightNextStart(
    hitStart: Int, foundHere: Boolean, triedOlder: Boolean, triedNewer: Boolean,
    hasOlder: Boolean, pageSize: Int = ChatSearchLoader.PAGE_SIZE, foundEarlier: Boolean = false,
): Pair<HighlightMove, Int?> = when {
    // Once found, nothing more is searched for: a page turned to by hand (or reached by a new text arriving)
    // during the mark must not start the neighbour search again, and never calls the hit gone.
    foundHere || foundEarlier -> HighlightMove.FOUND_HERE to null
    !triedOlder && hasOlder -> HighlightMove.TRY_OLDER to (hitStart + pageSize)
    !triedNewer && hitStart >= pageSize -> HighlightMove.TRY_NEWER to (hitStart - pageSize)
    else -> HighlightMove.GONE to null
}

/**
 * Drops the answers of older queries: every new query (and closing the panel) moves the generation on, and an
 * answer is shown only while its generation is still the current one.
 */
internal class SearchGate {
    @Volatile var generation = 0
        private set

    @Synchronized fun next(): Int = ++generation
    @Synchronized fun close() { generation++ }
    fun current(answer: Int): Boolean = answer == generation
}
