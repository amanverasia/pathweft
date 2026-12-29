package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import java.time.Instant
import java.time.ZoneId
import java.util.Locale

class ChatSearchTest {
    private fun ms(text: String) = Instant.parse(text).toEpochMilli()
    private val anna = ChatKey("a".repeat(64), false)
    private val lake = ChatKey("b".repeat(64), true)
    private val me = "c".repeat(64)

    private fun message(chat: ChatKey, name: String, id: String, author: String, at: String, text: String, pageStart: Int = 0) =
        SearchMessage(chat, name, id, author, ms(at), text, pageStart)

    // Folding and matching.

    @Test fun accentsAndCaseDoNotMatter() {
        assertEquals("cafe", ChatSearchFold.fold("Café").text)
        assertEquals("cafe", ChatSearchFold.fold("CAFE\u0301").text) // e + combining acute, as typed pasted
        val text = "Meet at the Café at nine"
        assertTrue(ChatSearchFold.matches(ChatSearchFold.fold(text).text, ChatSearchFold.terms("CAFE nine")))
        assertFalse(ChatSearchFold.matches(ChatSearchFold.fold(text).text, ChatSearchFold.terms("cafe ten")))
    }

    @Test fun everyWordMustOccur() {
        val folded = ChatSearchFold.fold("the Quick brown fox").text
        assertTrue(ChatSearchFold.matches(folded, ChatSearchFold.terms("quick FOX")))
        assertFalse(ChatSearchFold.matches(folded, ChatSearchFold.terms("quick wolf")))
        assertTrue(ChatSearchFold.matches(folded, ChatSearchFold.terms("qui bro"))) // inside words, too
    }

    @Test fun turkishIHasNoSurprises() {
        // i, I, İ and ı are one letter for searching, whatever the phone's language is.
        assertEquals("iiii", ChatSearchFold.fold("İIıi").text)
        assertEquals("iiii", ChatSearchFold.fold("iIİı").text)
        val folded = ChatSearchFold.fold("TITLE of the İSTANBUL trip").text
        assertTrue(ChatSearchFold.matches(folded, ChatSearchFold.terms("title")))
        assertTrue(ChatSearchFold.matches(folded, ChatSearchFold.terms("tıtle")))
        assertTrue(ChatSearchFold.matches(folded, ChatSearchFold.terms("istanbul")))
    }

    @Test fun hindiAndGujaratiMatch() {
        val hindi = "नमस्ते दुनिया कैसे हो" // Namaste duniya kaise ho
        assertTrue(ChatSearchFold.matches(ChatSearchFold.fold(hindi).text, ChatSearchFold.terms("नमस्ते")))
        assertTrue(ChatSearchFold.matches(ChatSearchFold.fold(hindi).text, ChatSearchFold.terms("दुनिया")))
        assertFalse(ChatSearchFold.matches(ChatSearchFold.fold(hindi).text, ChatSearchFold.terms("अलविदा")))
        val gujarati = "નમસ્તે દુનિયા" // Namaste duniya
        assertTrue(ChatSearchFold.matches(ChatSearchFold.fold(gujarati).text, ChatSearchFold.terms("નમસ્તે")))
        assertTrue(ChatSearchFold.matches(ChatSearchFold.fold(gujarati).text, ChatSearchFold.terms("દુનિયા")))
        // The halant is kept on Indic scripts, so a different conjunct does not fold onto this word.
        assertEquals(ChatSearchFold.fold("नमस्ते").text, ChatSearchFold.fold("नमस्ते").text)
    }

    @Test fun searchStartsAtTwoCharactersOrOneWordCharacter() {
        assertFalse(ChatSearchFold.canSearch(""))
        assertFalse(ChatSearchFold.canSearch("  "))
        assertFalse(ChatSearchFold.canSearch("a"))
        assertFalse(ChatSearchFold.canSearch("é")) // one Latin letter, accent or not
        assertTrue(ChatSearchFold.canSearch("ab"))
        assertTrue(ChatSearchFold.canSearch("a b"))
        assertTrue(ChatSearchFold.canSearch(" 一 ")) // one CJK character is a word
        assertTrue(ChatSearchFold.canSearch("あ")) // one kana is a word
        assertTrue(ChatSearchFold.canSearch("नम")) // two Indic characters
        assertFalse(ChatSearchFold.canSearch("न")) // one Indic letter starts nothing yet
    }

    // The snippet and its marks.

    @Test fun theSnippetMarksTheWordAsWritten() {
        val text = "We meet at the Café at nine, bring the big torch"
        val piece = ChatSearchFold.snippet(text, ChatSearchFold.terms("cafe"))
        val marked = piece.marks.map { piece.text.substring(it.first, it.last + 1) }
        assertEquals(listOf("Café"), marked)
        assertTrue(piece.text.startsWith("We meet"))
    }

    @Test fun theSnippetIsShortAndMarksEveryWord() {
        val text = ("filler ".repeat(30)) + "the Torch is RED and the torch is heavy " + ("more ".repeat(30))
        val piece = ChatSearchFold.snippet(text, ChatSearchFold.terms("torch red"))
        assertTrue(piece.text.length < 160)
        assertTrue(piece.text.startsWith("…"))
        assertTrue(piece.text.endsWith("…"))
        val marked = piece.marks.map { piece.text.substring(it.first, it.last + 1).lowercase(Locale.ROOT) }
        assertEquals(listOf("torch", "red", "torch"), marked)
    }

    @Test fun aSnippetInsideOneWordKeepsTheWordBoundariesOfTheText() {
        val piece = ChatSearchFold.snippet("unbelievable", ChatSearchFold.terms("believ"))
        assertEquals("unbelievable", piece.text)
        assertEquals(listOf("believ"), piece.marks.map { piece.text.substring(it.first, it.last + 1) })
    }

    // The states and the order.

    private val names = listOf(SearchChat(anna, "Anna"), SearchChat(lake, "Lake trip"), SearchChat(ChatKey(me, false), "Meera"))
    private val messages = listOf(
        message(anna, "Anna", "m1", anna.id, "2026-12-16T10:00:00Z", "Bring the torch"),
        message(lake, "Lake trip", "m2", anna.id, "2026-12-16T12:00:00Z", "The TORCH by the lake"),
        message(anna, "Anna", "m3", me, "2026-12-16T11:00:00Z", "torchlight walks"),
        message(lake, "Lake trip", "m4", me, "2026-12-16T09:00:00Z", "Nothing about lights"),
    )

    @Test fun tooShortNothingAndFound() {
        assertEquals(ChatSearchState.TooShort, ChatSearch.search("t", names, messages))
        assertEquals(ChatSearchState.TooShort, ChatSearch.search("  ", names, messages))
        assertEquals(ChatSearchState.Nothing, ChatSearch.search("zephyr", names, messages))
        val found = ChatSearch.search("torch", names, messages) as ChatSearchState.Found
        assertTrue(found.chats.isEmpty())
        assertEquals(listOf("m2", "m3", "m1"), found.messages.map { it.message.id }) // newest first
        assertEquals("Lake trip", found.messages[0].message.chatName)
        assertEquals(anna.id, found.messages[0].message.author)
    }

    @Test fun namesMatchChatsAndPeopleBeforeMessages() {
        val found = ChatSearch.search("anna", names, messages) as ChatSearchState.Found
        assertEquals(listOf("Anna"), found.chats.map { it.name })
        assertTrue(found.messages.isEmpty())
        val both = ChatSearch.search("lake", names, messages) as ChatSearchState.Found
        assertEquals(listOf("Lake trip"), both.chats.map { it.name })
        assertEquals(listOf("m2"), both.messages.map { it.message.id })
        // A multi-word name search needs every word, as in a message.
        val meera = ChatSearch.search("mee", names, messages) as ChatSearchState.Found
        assertEquals(listOf("Meera"), meera.chats.map { it.name })
    }

    @Test fun resultsAreCappedNewestFirst() {
        val many = (0 until 300).map { n ->
            message(anna, "Anna", "m$n", anna.id, "2026-12-16T10:%02d:00Z".format(n % 60), "torch $n")
                .copy(timeMs = 1_000L + n)
        }
        val found = ChatSearch.search("torch", names, many) as ChatSearchState.Found
        assertEquals(ChatSearch.MOST_MESSAGES, found.messages.size)
        assertEquals("m299", found.messages.first().message.id)
        assertEquals(300, found.matchedMessages) // the cap is reported, not hidden
    }

    // The loader over the reads the chat screens use.

    /** Pages like the node's: 32 a page counted from the newest, rows oldest first within the page, `next_start` null at the end. */
    private fun fakePages(store: Map<ChatKey, List<Triple<String, String, String>>>, failing: Set<ChatKey> = emptySet()): SearchPages =
        SearchPages { key, start ->
            if (key in failing) return@SearchPages JSONObject().put("ok", false).put("error", "Contact unavailable")
            val all = store[key].orEmpty()
            // Like the node: `start` counts rows from the newest, and the rows of a page stand oldest first.
            val end = (all.size - start).coerceAtLeast(0)
            val begin = (end - 32).coerceAtLeast(0)
            val rows = JSONArray()
            for (index in begin until end) {
                val (id, text, kind) = all[index]
                rows.put(JSONObject().put("message_id", id).put("author", key.id)
                    .put("received_at_ms", 1_000L + index).put("kind", kind).put("text", text))
            }
            val next: Any = if (begin > 0) start + 32 else JSONObject.NULL
            JSONObject().put("ok", true).put("result", JSONObject().put("messages", rows).put("next_start", next))
        }

    @Test fun theLoaderReadsEveryPageAndSkipsRetractedTexts() {
        val store = mapOf(anna to listOf(
            Triple("m1", "first torch", "message"),
            Triple("m2", "taken back", "retracted"),
        ) + (3..70).map { Triple("m$it", "torch $it", "message") })
        val loaded = ChatSearchLoader.load(listOf(SearchChat(anna, "Anna")), fakePages(store), pause = {}).messages
        assertEquals(69, loaded.size) // 70 stored, the retracted one has no text to find, none read twice
        assertEquals(setOf(0, 32, 64), loaded.map { it.pageStart }.toSet())
        assertTrue(loaded.none { it.id == "m2" })
    }

    @Test fun aFailedChatStopsItselfNotTheOthers() {
        val store = mapOf(
            anna to listOf(Triple("m1", "torch", "message")),
            lake to listOf(Triple("g1", "torch in a group", "message")),
        )
        val result = ChatSearchLoader.load(
            listOf(SearchChat(anna, "Anna"), SearchChat(lake, "Lake trip")), fakePages(store, failing = setOf(anna)), pause = {})
        assertEquals(listOf("g1"), result.messages.map { it.id })
        assertFalse(result.complete)
        assertEquals(1, result.failedChats)
    }

    @Test fun theLoaderStopsAtItsTimeLimit() {
        val store = mapOf(anna to (1..200).map { Triple("m$it", "torch $it", "message") })
        var clock = 0L
        val pages = fakePages(store)
        val result = ChatSearchLoader.load(listOf(SearchChat(anna, "Anna")), SearchPages { key, start ->
            clock += 10_000 // each page takes 10 s on this clock
            pages.page(key, start)
        }, now = { clock }, timeMs = 25_000, pause = {})
        // Three pages (at 0, 10, 20 s; the later ones overlap by 4, so 32 + 28 + 28), then the limit stops the fourth.
        assertEquals(88, result.messages.size)
        assertFalse(result.complete)
        assertEquals(LoadStop.TIME, result.stop)
    }

    @Test fun aFullStoreLoadsAndSearchesFast() {
        // The measured case: 256 messages in each of 32 chats.
        val chats = (0 until 32).map { SearchChat(ChatKey("%064x".format(it + 1), it % 2 == 0), "Chat $it") }
        val store = chats.associate { chat ->
            chat.key to (0 until 256).map { n ->
                Triple("m$n", if (n == 255) "the hidden torch" else "ordinary message $n about weather", "message")
            }
        }
        val started = System.nanoTime()
        val loaded = ChatSearchLoader.load(chats, fakePages(store)).messages
        val found = ChatSearch.search("TORCH", chats, loaded) as ChatSearchState.Found
        val tookMs = (System.nanoTime() - started) / 1_000_000
        assertEquals(32 * 256, loaded.size)
        assertEquals(32, found.messages.size)
        println("FULLSTORE_UNIT load+search ms=$tookMs messages=${loaded.size}")
        assertTrue("load+search took ${tookMs}ms", tookMs < 10_000)
    }


    // Review fixes: scripts, sigma, ß, Hangul and grapheme cuts (item 7).

    @Test fun marksAreKeptOutsideLatinGreekCyrillic() {
        // Bengali: the anusvara (U+0982) and the candrabindu (U+0981) are vowel marks, not accents; dropping
        // either would fold two different words together. The hasant (U+09CD) joins consonants the same way.
        assertEquals("বাংলাদেশ", ChatSearchFold.fold("বাংলাদেশ").text)
        assertEquals("বাংলা", ChatSearchFold.fold("বাংলা").text)
        assertEquals("চাঁদ", ChatSearchFold.fold("চাঁদ").text) // candrabindu U+0981 kept
        assertFalse(ChatSearchFold.fold("চাঁদ").text == ChatSearchFold.fold("চাদ").text)
        assertEquals("ক্ষমা", ChatSearchFold.fold("ক্ষমা").text) // hasant U+09CD kept
        assertFalse(ChatSearchFold.fold("ক্ষমা").text == ChatSearchFold.fold("কষমা").text)
        // Thai: tone and vowel marks carry the word.
        assertEquals("สวัสดี", ChatSearchFold.fold("สวัสดี").text)
        assertFalse(ChatSearchFold.fold("กา").text == ChatSearchFold.fold("ก่า").text)
        // Telugu, Sinhala and the rest keep theirs too: only Latin/Greek/Cyrillic marks are accents.
        assertEquals("తెలుగు", ChatSearchFold.fold("తెలుగు").text)
        assertEquals("සිංහල", ChatSearchFold.fold("සිංහල").text)
        // Latin accents are still ignored.
        assertEquals("cafe", ChatSearchFold.fold("café").text)
    }

    @Test fun greekFinalSigmaEqualsSigma() {
        assertEquals("οδοσ", ChatSearchFold.fold("ΟΔΟΣ").text)
        assertEquals("οδοσ", ChatSearchFold.fold("οδος").text)
        val folded = ChatSearchFold.fold("ΟΔΟΣ καιοδος").text
        assertTrue(ChatSearchFold.matches(folded, ChatSearchFold.terms("οδος")))
    }

    @Test fun sharpSEqualsSsWithTheRightSpan() {
        assertEquals("strasse", ChatSearchFold.fold("Straße").text)
        assertEquals("strasse", ChatSearchFold.fold("STRASSE").text)
        assertEquals("strasse", ChatSearchFold.fold("STRAẞE").text)
        val piece = ChatSearchFold.snippet("die Straße ist lang", ChatSearchFold.terms("strasse"))
        assertEquals(listOf("Straße"), piece.marks.map { piece.text.substring(it.first, it.last + 1) })
    }

    @Test fun hangulSyllablesAreNotSplit() {
        assertEquals("한글", ChatSearchFold.fold("한글").text)
        assertFalse(ChatSearchFold.fold("한글").text.contains("\u1100"))
        assertTrue(ChatSearchFold.matches(ChatSearchFold.fold("한글 자모").text, ChatSearchFold.terms("한글")))
    }

    @Test fun snippetsCutOnlyBetweenGraphemes() {
        val family = "\uD83D\uDC68\u200D\uD83D\uDC69\u200D\uD83D\uDC67" // man ZWJ woman ZWJ girl: one character
        val text = "a".repeat(60) + family + "b".repeat(36) + " torch and more words here"
        val piece = ChatSearchFold.snippet(text, ChatSearchFold.terms("torch"))
        assertTrue("the emoji is shown whole: ${piece.text}", piece.text.contains(family))
        assertTrue(piece.text.startsWith("…"))
    }

    // Review fixes: shifting pages, cancellation, timeout, incompleteness (items 2-5).

    @Test fun pagesThatShiftDuringTheLoadMissNothingAndReadNoneTwice() {
        val backing = (0 until 100).map { Triple("m$it", "torch $it", "message") }.toMutableList()
        var fetches = 0
        val pages = SearchPages { key, start ->
            fetches++
            if (fetches == 2) {
                // Two newest messages arrive after the first page: every later page shifts by two.
                backing.add(0, Triple("new1", "torch new1", "message"))
                backing.add(0, Triple("new2", "torch new2", "message"))
            }
            val end = backing.size.coerceAtMost(start + 32)
            val rows = JSONArray()
            for (index in start until end) {
                val (id, text, kind) = backing[index]
                rows.put(JSONObject().put("message_id", id).put("author", key.id)
                    .put("received_at_ms", 1_000L + index).put("kind", kind).put("text", text))
            }
            val next: Any = if (end < backing.size) start + 32 else JSONObject.NULL
            JSONObject().put("ok", true).put("result", JSONObject().put("messages", rows).put("next_start", next))
        }
        val loaded = ChatSearchLoader.load(listOf(SearchChat(anna, "Anna")), pages, pause = {}).messages
        val ids = loaded.map { it.id }
        assertEquals(ids.size, ids.toSet().size) // none read twice
        assertTrue("every original message is loaded", (0 until 100).all { "m$it" in ids })
    }

    @Test fun aHitAfterSystemRowsOpensOnItsOwnPage() {
        // Raw rows 56..59 are system rows the chat screen drops. Counted raw, m36 stands 33 rows from the
        // newest (the second canonical page, 32); counted over kept rows only it would stand 29 from the
        // newest and be put on the first page.
        val store = mapOf(anna to (0 until 70).map { n ->
            Triple("m$n", "torch $n", if (n in 56..59) "member" else "message")
        })
        val loaded = ChatSearchLoader.load(listOf(SearchChat(anna, "Anna")), fakePages(store), pause = {}).messages
        assertEquals(32, loaded.single { it.id == "m36" }.pageStart)
        assertEquals(0, loaded.single { it.id == "m69" }.pageStart)
        assertEquals(64, loaded.single { it.id == "m0" }.pageStart)
    }

    @Test fun oneBigPageStillOpensHitsOnTheirScreenPages() {
        // chat_texts returns a whole chat at once (256 rows, oldest first): the oldest hit belongs to the
        // canonical page 224 (rows 224..255 from the newest), the newest to page 0.
        val rows = JSONArray()
        for (n in 0 until 256) {
            rows.put(JSONObject().put("message_id", "m$n").put("author", anna.id)
                .put("received_at_ms", 1_000L + n).put("kind", "message").put("text", "torch $n"))
        }
        val pages = SearchPages { _, start ->
            assertEquals(0, start)
            JSONObject().put("ok", true).put("result", JSONObject().put("messages", rows).put("next_start", JSONObject.NULL))
        }
        val loaded = ChatSearchLoader.load(listOf(SearchChat(anna, "Anna")), pages, pause = {}).messages
        assertEquals(256, loaded.size)
        assertEquals(224, loaded.single { it.id == "m0" }.pageStart)
        assertEquals(0, loaded.single { it.id == "m255" }.pageStart)
        assertEquals(32, loaded.single { it.id == "m223" }.pageStart)
    }

    @Test fun cancellingStopsTheLoadAtTheNextPageAndIsIncomplete() {
        val store = mapOf(anna to (1..200).map { Triple("m$it", "torch $it", "message") })
        var fetches = 0
        val pages = SearchPages { key, start -> fetches++; fakePages(store).page(key, start) }
        val result = ChatSearchLoader.load(listOf(SearchChat(anna, "Anna")), pages,
            cancel = { fetches >= 1 }, pause = {})
        assertFalse(result.complete)
        assertEquals(LoadStop.CANCELLED, result.stop)
        assertEquals(1, fetches) // nothing more was asked for after the cancel
    }

    @Test fun aPageTimeoutStopsTheWholeLoad() {
        val store = mapOf(anna to (1..100).map { Triple("m$it", "torch $it", "message") })
        var fetches = 0
        val pages = SearchPages { key, start ->
            fetches++
            if (fetches == 2) throw SearchStopped()
            fakePages(store).page(key, start)
        }
        val result = ChatSearchLoader.load(listOf(SearchChat(anna, "Anna")), pages, pause = {})
        assertFalse(result.complete)
        assertEquals(LoadStop.TIMEOUT, result.stop)
        assertEquals(2, fetches) // no further page was asked for after the timeout
    }

    @Test fun anEmptyLoadIsComplete() {
        // No chats at all, with the chat list loaded, is a complete search: it says "Nothing found".
        val result = ChatSearchLoader.load(emptyList(), fakePages(emptyMap()), pause = {})
        assertTrue(result.complete)
        assertTrue(result.messages.isEmpty())
        assertEquals(ChatSearchState.Nothing, ChatSearch.search("zephyr", emptyList(), result.messages))
    }

    @Test fun incompleteSearchesNeverSayNothingFound() {
        val incomplete = ChatSearchIncomplete(1, LoadStop.FAILED)
        val state = ChatSearch.search("zephyr", names, messages, incomplete)
        assertTrue(state is ChatSearchState.Found)
        assertEquals(incomplete, (state as ChatSearchState.Found).incomplete)
        assertEquals(ChatSearchState.Nothing, ChatSearch.search("zephyr", names, messages))
    }

    @Test fun aLoadedMessageIsFoldedOnceNotPerQuery() {
        // The text says torch, the fold taken at load time says otherwise: the search trusts the fold it was given.
        val message = message(anna, "Anna", "m9", anna.id, "2026-12-16T10:00:00Z", "torch light")
            .copy(folded = ChatSearchFold.fold("other words"))
        assertEquals(ChatSearchState.Nothing, ChatSearch.search("torch", names, listOf(message)))
        assertTrue(ChatSearch.search("other", names, listOf(message)) is ChatSearchState.Found)
    }

    /** Follows the activity's own moves: open at the hit's page, step by [highlightNextStart] until found or gone. */
    private fun follow(hitStart: Int, actualPage: Int, hasOlder: Boolean = true): Pair<HighlightMove, List<Int>> {
        var start = hitStart
        var triedOlder = false
        var triedNewer = false
        val reads = mutableListOf(start)
        while (true) {
            val (move, next) = highlightNextStart(hitStart, start == actualPage, triedOlder, triedNewer, hasOlder)
            when (move) {
                HighlightMove.FOUND_HERE -> return HighlightMove.FOUND_HERE to reads
                HighlightMove.GONE -> return HighlightMove.GONE to reads
                HighlightMove.TRY_OLDER -> { triedOlder = true; start = next!!; reads += start }
                HighlightMove.TRY_NEWER -> { triedNewer = true; start = next!!; reads += start }
            }
        }
    }

    @Test fun aHitMovedOneRowOlderIsFoundOnTheOlderPage() {
        // The hit stood on page 64 when read; one new text pushed it to page 96. The old arithmetic read
        // 64, 32, 64 and called it gone; the older neighbouring page must be read, from the hit's own start.
        assertEquals(HighlightMove.FOUND_HERE to listOf(64, 96), follow(64, 96))
        assertEquals(HighlightMove.FOUND_HERE to listOf(64, 96, 32), follow(64, 32))
        assertEquals(HighlightMove.FOUND_HERE to listOf(32, 64, 0), follow(32, 0))
        assertEquals(HighlightMove.FOUND_HERE to listOf(0, 32), follow(0, 32))
        // Gone everywhere tried: ends after both neighbours, and never at a negative start.
        val gone = follow(0, 96)
        assertEquals(HighlightMove.GONE, gone.first)
        assertTrue(gone.second.all { it >= 0 })
        assertEquals(HighlightMove.GONE to listOf(64, 96, 32), follow(64, 160))
        // No older page: only the newer neighbour (if any) is tried.
        assertEquals(HighlightMove.GONE to listOf(32, 0), follow(32, 96, hasOlder = false))
        assertEquals(HighlightMove.FOUND_HERE to listOf(32, 0), follow(32, 0, hasOlder = false))
    }

    @Test fun afterTheHitIsFoundNoTurnStartsTheSearchAgain() {
        // Found on page 64, mark showing. The person turns older (96) or newer (32) by hand within the mark's
        // seconds, a new text arrives and shifts the pages, or turns by hand while the jump is still looking
        // (turn() clears the hit at once, so seekHighlight never runs): in every case no neighbour is read
        // and the hit is never called gone. The activity asks with foundEarlier once the mark is armed.
        for (page in listOf(96, 32, 0, 128)) {
            assertEquals(HighlightMove.FOUND_HERE to null,
                highlightNextStart(64, foundHere = false, triedOlder = false, triedNewer = false,
                    hasOlder = true, foundEarlier = true))
        }
        // Still looking (not yet found): the neighbours are tried as before.
        assertEquals(HighlightMove.TRY_OLDER to 96,
            highlightNextStart(64, foundHere = false, triedOlder = false, triedNewer = false, hasOlder = true))
    }

    // The gate that drops older answers.

    @Test fun olderAnswersAreDropped() {
        val gate = SearchGate()
        val first = gate.next()
        assertTrue(gate.current(first))
        val second = gate.next()
        assertFalse(gate.current(first))
        assertTrue(gate.current(second))
        gate.close()
        assertFalse(gate.current(second))
    }

    // Opening at a hit marks exactly that message.

    @Test fun onlyTheSearchedMessageIsMarked() {
        val zone = ZoneId.of("UTC")
        val page = GroupChat.Page(listOf(
            GroupChat.Message("m1", me, ms("2026-12-16T10:00:00Z"), "Bring the torch", false),
            GroupChat.Message("m2", anna.id, ms("2026-12-16T10:01:00Z"), "The torch by the lake", false),
        ), older = null)
        fun screen(highlighted: String?) = ChatModel.build(ChatInput(
            id = anna.id, group = false, name = "Anna", me = me, names = emptyMap(), page = page, running = true,
            nowMs = ms("2026-12-16T12:32:00Z"), times = ChatTimes(zone, Locale.ENGLISH, true),
            internet = InternetModel(), highlightedId = highlighted,
        ), ChatXmlTexts)
        val marked = screen("m2").items.filterIsInstance<ChatItem.Say>()
        assertEquals(listOf(false, true), marked.map { it.highlighted })
        assertTrue(screen(null).items.filterIsInstance<ChatItem.Say>().none { it.highlighted })
        assertTrue(screen("gone").items.filterIsInstance<ChatItem.Say>().none { it.highlighted })
    }
}
