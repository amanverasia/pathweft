package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.time.Instant
import java.time.ZoneId
import java.util.Locale

/** Replies and reactions in a one-to-one chat (0.3.23, R6): the held-message menu and its states, the
 *  quote in every state of the contract, the composer bar, the chips, the silent extras refresh, and a
 *  node answer without the new fields, which must show the chat exactly as today. */
class ChatRepliesTest {
    private val zone = ZoneId.of("UTC")
    private val now = Instant.parse("2026-12-16T12:32:00Z").toEpochMilli()
    private val times = ChatTimes(zone, Locale.ENGLISH, is24Hour = true)
    private val me = "%064x".format(9)
    private val anna = "%064x".format(1)
    private val group = "%064x".format(7)

    private fun message(
        id: String, author: String = anna, text: String? = "Bring the lamp",
        state: String? = null, reply: GroupChat.Quote? = null, reactions: GroupChat.Reactions? = null,
        gaveUp: Boolean = false,
    ) = GroupChat.Message(id, author, now - 60_000, text, false, state = state, gaveUp = gaveUp,
        reply = reply, reactions = reactions)

    private fun screen(
        vararg messages: GroupChat.Message, peerTakes: String? = "yes", groupChat: Boolean = false,
        replyTarget: ReplyTarget? = null, holdHint: Boolean = false,
    ): ChatScreen {
        val page = GroupChat.Page(messages.toList(), null, peerTakesReplies = peerTakes)
        return ChatModel.build(ChatInput(
            id = if (groupChat) group else anna, group = groupChat,
            name = if (groupChat) "Lake trip" else "Anna", me = me, names = mapOf(anna to "Anna"),
            page = page, running = true, nowMs = now, times = times, internet = InternetModel(),
            holdHint = holdHint, replyTarget = replyTarget), ChatXmlTexts)
    }

    private fun ChatScreen.say(id: String) = items.filterIsInstance<ChatItem.Say>().single { it.id == id }

    // The menu of a held message: emoji row first (in the view), then Reply, Copy, Open link, Report.

    @Test fun theMenuOrderIsReplyCopyOpenLinkReport() {
        val text = "See https://example.com/a please"
        val received = screen(message("t", text = text)).say("t")
        assertEquals(
            listOf(ChatOption.REPLY, ChatOption.COPY, ChatOption.OPEN_LINK, ChatOption.REPORT),
            received.options)
        val done = mutableListOf<String>()
        val menu = chatSayMenu(received.options, { done += "copy" }, { _, _ -> done += "links" },
            { _, _ -> done += "report" }, reply = { id, mine -> done += "reply $id $mine" }) { received }
        assertEquals(
            listOf(R.id.chat_reply to R.string.chat_screen_reply, R.id.chat_copy to R.string.chat_screen_copy,
                R.id.chat_open_link to R.string.link_menu, R.id.chat_report to R.string.chat_screen_report),
            menu.map { it.first to it.second })
        menu.first().third()
        assertEquals(listOf("reply t false"), done)
    }

    @Test fun replyIsOfferedOnOwnAndReceivedButNeverOnRetractedOrInGroups() {
        assertTrue(screen(message("m", author = me, state = "delivered")).say("m").canReply)
        assertTrue(screen(message("t")).say("t").canReply)
        val retracted = screen(message("r", text = null)).say("r")
        assertFalse(retracted.canReply)
        assertEquals(emptyList<ChatOption>(), retracted.options)
        // The row built for the message before its retraction answers nothing any more.
        var nowSay: ChatItem.Say? = screen(message("t")).say("t")
        var answered = false
        val menu = chatSayMenu(listOf(ChatOption.REPLY), {}, { _, _ -> }, { _, _ -> },
            reply = { _, _ -> answered = true }) { nowSay }
        nowSay = screen(message("r", text = null)).say("r")
        menu.single().third()
        assertFalse(answered)
        val inGroup = screen(message("t"), groupChat = true).say("t")
        assertFalse(inGroup.canReply)
        assertFalse(ChatOption.REPLY in inGroup.options)
    }

    @Test fun theEmojiRowStandsOnlyWhereReactionsCanBeSent() {
        // The other phone takes them: on a received message, and on an own delivered one.
        assertTrue(screen(message("t")).say("t").reacts)
        assertTrue(screen(message("m", author = me, state = "delivered")).say("m").reacts)
        assertNull(screen(message("t")).say("t").reactionNote)
        // An own message without a receipt yet: no emoji row, and no older-phone note either.
        for (state in listOf("queued", "in_flight", "unconfirmed", "expired", "cancelled")) {
            val own = screen(message("m", author = me, state = state)).say("m")
            assertFalse("state $state", own.reacts)
            assertNull("state $state", own.reactionNote)
            assertTrue("replying is still offered ($state)", own.canReply)
        }
        assertFalse(screen(message("m", author = me, state = "unconfirmed", gaveUp = true)).say("m").reacts)
        // Retracted: nothing.
        val retracted = screen(message("r", text = null)).say("r")
        assertFalse(retracted.reacts)
        assertNull(retracted.reactionNote)
    }

    @Test fun anOlderOrUnknownPhoneReplacesTheEmojiRowWithOneLine() {
        for (peer in listOf("no", "unknown")) {
            val say = screen(message("t"), peerTakes = peer).say("t")
            assertFalse("$peer reacts", say.reacts)
            assertEquals("⁨Anna⁩ can’t get reactions yet. ⁨Anna⁩’s app is older or not checked yet.", say.reactionNote)
            assertTrue("$peer still offers Reply", ChatOption.REPLY in say.options)
        }
    }

    @Test fun inGroupsNothingChanges() {
        val page = JSONObject("""{"peer_takes_replies":"yes","messages":[
            {"kind":"message","message_id":"t","author":"$anna","text":"hi",
             "reply":{"to":"x","mine":false,"state":"present","author_own":false,"text":"earlier"},
             "reactions":{"own":1,"peer":2,"own_waiting":false}}]}""")
        val say = screen(GroupChat.page(page, 0).messages.single(), groupChat = true).say("t")
        assertFalse(say.canReply)
        assertFalse(say.reacts)
        assertNull(say.reactionNote)
        assertNull(say.quote)
        assertTrue(say.chips.isEmpty())
        assertEquals(0, say.ownReaction)
        assertEquals(listOf(ChatOption.COPY, ChatOption.REPORT), say.options)
    }

    // Quotes: every state of the contract.

    @Test fun aPresentQuoteNamesItsAuthorAndJumps() {
        val own = screen(message("t", reply = GroupChat.Quote("x", true, "present", true, "my lamp"))).say("t")
        assertEquals("You", own.quote!!.author)
        assertEquals("my lamp", own.quote!!.text)
        assertEquals("Go to original message", own.quote!!.tapName)
        assertEquals("x", own.quote!!.to)
        assertTrue(own.quote!!.mine)
        val theirs = screen(message("t", reply = GroupChat.Quote("y", false, "present", false, "her lamp"))).say("t")
        assertEquals("Anna", theirs.quote!!.author)
        assertTrue(theirs.description.contains("Reply to ⁨Anna⁩: ⁨her lamp⁩."))
        assertTrue(theirs.description.contains("Anna: Bring the lamp."))
    }

    /** The node's `mine` is the replier's view; a jump asks with the reader's view (`author_own`). */
    @Test fun theJumpNamesTheOriginalFromTheReadersSide() {
        // Her reply to my message: the node says mine=false there, yet the original is my own.
        val toMine = screen(message("t", reply = GroupChat.Quote("x", false, "present", true, "my lamp"))).say("t")
        assertTrue(toMine.quote!!.mine)
        // Her reply to her own message: mine=true there, and the original is not mine.
        val toHers = screen(message("t", reply = GroupChat.Quote("y", true, "present", false, "her lamp"))).say("t")
        assertTrue(!toHers.quote!!.mine)
    }

    @Test fun aMissingQuoteSaysSoAndItsTapDoesNothing() {
        val say = screen(message("t", reply = GroupChat.Quote("gone", false, "missing", false))).say("t")
        assertNull(say.quote!!.text)
        assertNull(say.quote!!.tapName)
        assertTrue(say.description.contains("Original message not available."))
    }

    @Test fun quotedTextIsPlainTextWithoutLinks() {
        // A link inside the quote is shown as words only: the bubble's links come from its own text alone.
        val quote = GroupChat.Quote("x", false, "present", false, "see https://example.com/secret")
        val say = screen(message("t", text = "no link here", reply = quote)).say("t")
        assertEquals("see https://example.com/secret", say.quote!!.text)
        assertTrue(say.links.isEmpty())
    }

    @Test fun quoteAndReactionsAreReadBehindTheNodesWords() {
        val result = JSONObject("""{"peer_takes_replies":"no","messages":[
            {"kind":"message","message_id":"a","author":"$anna","text":"one",
             "reply":{"to":"x","mine":false,"state":"present","author_own":true,"text":"first\nsecond"},
             "reactions":{"own":9,"peer":2,"own_waiting":true}},
            {"kind":"message","message_id":"b","author":"$me","text":"two",
             "reply":{"to":"y","mine":true,"state":"something-new","author_own":false},
             "reactions":{"own":7,"peer":0}}]}""")
        val page = GroupChat.page(result, 0)
        assertEquals("no", page.peerTakesReplies)
        // Emoji outside 0–6 count as no reaction; the peer's 2 stands.
        assertEquals(GroupChat.Reactions(0, 2, true), page.messages[0].reactions)
        assertEquals("present", page.messages[0].reply!!.state)
        assertEquals("first\nsecond", page.messages[0].reply!!.text)
        assertTrue(page.messages[0].reply!!.authorOwn)
        // An unknown state is a missing original; only 0s means no reactions at all.
        assertEquals("missing", page.messages[1].reply!!.state)
        assertNull(page.messages[1].reply!!.text)
        assertNull(page.messages[1].reactions)
        // A word the node does not use means the node does not say.
        assertNull(GroupChat.page(JSONObject("""{"peer_takes_replies":"soon","messages":[]}"""), 0).peerTakesReplies)
    }

    // Chips and their words.

    @Test fun chipsCountBothPeopleAndMarkTheOwners() {
        val say = screen(message("t", reactions = GroupChat.Reactions(own = 1, peer = 2, ownWaiting = true))).say("t")
        assertEquals(listOf(1, 2), say.chips.map { it.emoji })
        assertEquals(listOf(1, 1), say.chips.map { it.count })
        assertTrue(say.chips[0].mine)
        assertTrue(say.chips[0].waiting)
        assertFalse(say.chips[1].mine)
        assertEquals("👍 1", say.chips[0].label)
        assertEquals("Thumbs up, 1, yours, waiting", say.chips[0].description)
        assertEquals("Heart, 1", say.chips[1].description)
        assertTrue(say.description.contains("Reactions: thumbs up 1, heart 1, yours thumbs up, waiting."))
        assertEquals(1, say.ownReaction)
        // Both chose the same emoji: one chip, count 2, the owner's marked.
        val both = screen(message("t", reactions = GroupChat.Reactions(own = 2, peer = 2))).say("t")
        assertEquals(listOf(ChatChip(2, 2, true, false, "❤️ 2", "Heart, 2, yours")), both.chips)
        assertTrue(both.description.contains("Reactions: heart 2, yours heart."))
    }

    @Test fun reactionDetailsNameBothPeopleWithTheOwnersMarked() {
        val texts = ChatXmlTexts
        assertEquals("👍 You (waiting), ❤️ ⁨Anna⁩",
            ChatModel.reactionDetails(GroupChat.Reactions(1, 2, ownWaiting = true), "Anna", texts))
        assertEquals("❤️ You, ⁨Anna⁩",
            ChatModel.reactionDetails(GroupChat.Reactions(2, 2), "Anna", texts))
        assertEquals("👍 ⁨Anna⁩",
            ChatModel.reactionDetails(GroupChat.Reactions(0, 1), "Anna", texts))
        assertEquals("", ChatModel.reactionDetails(null, "Anna", texts))
        assertEquals("", ChatModel.reactionDetails(GroupChat.Reactions(), "Anna", texts))
    }

    @Test fun chipsEndAtTheRowsEndOnOwnMessages() {
        // Own short bubble at x=700 in a 1000-wide row, chips 400 wide: from the bubble's edge they
        // would end at 1100 (off the row); from the row's end they end exactly at 1000.
        assertEquals(600, chatChipsX(atEnd = true, rowWidth = 1000, bubbleX = 700, chipsWidth = 400))
        // Wider than the row: clamped at 0, never negative.
        assertEquals(0, chatChipsX(atEnd = true, rowWidth = 1000, bubbleX = 700, chipsWidth = 1400))
        // At the start edge the chips start at the bubble's edge, as before.
        assertEquals(0, chatChipsX(atEnd = false, rowWidth = 1000, bubbleX = 0, chipsWidth = 400))
    }

    @Test fun theQuoteIsSpokenBeforeTheMessagesOwnText() {
        val say = screen(message("t", reply = GroupChat.Quote("x", false, "present", false, "her lamp"))).say("t")
        val quoteAt = say.description.indexOf("Reply to")
        val textAt = say.description.indexOf("Anna: Bring the lamp.")
        assertTrue("quote at $quoteAt, text at $textAt", quoteAt in 0 until textAt)
    }

    @Test fun chipsWrapBesideAShortMessageInsteadOfClipping() {
        // Two 52-wide chips and a gap beside a narrow bubble: the second chip takes the next line.
        assertEquals(listOf(listOf(0, 1)), chatChipRows(listOf(52, 52), 120, 6))
        assertEquals(listOf(listOf(0), listOf(1)), chatChipRows(listOf(52, 52), 90, 6))
        assertEquals(listOf(listOf(0, 1, 2)), chatChipRows(listOf(30, 30, 30), 200, 6))
        assertEquals(listOf(listOf(0)), chatChipRows(listOf(500), 90, 6))
        assertEquals(emptyList<List<Int>>(), chatChipRows(emptyList(), 90, 6))
    }

    @Test fun reactionRefusalsAreSaidPlainly() {
        assertEquals(ChatMsg.REACTIONS_OLD_APP, ChatModel.reactionError("reaction_old_app: no"))
        assertEquals(ChatMsg.REACTION_NOT_DELIVERED, ChatModel.reactionError("reaction_not_delivered"))
        assertEquals(ChatMsg.MESSAGE_GONE, ChatModel.reactionError("message_gone"))
        assertEquals(ChatMsg.REPLY_NOT_HERE, ChatModel.reactionError("reply_bad_target"))
        assertNull(ChatModel.reactionError("Pathweft is busy. Try again."))
        // A refused reply link gets the same plain words, never the node's code.
        assertEquals("That message is not in this chat.",
            ChatModel.reactionErrorText("reply_bad_target", "Anna", ChatXmlTexts))
        assertEquals("That message is not available any more.",
            ChatModel.reactionErrorText("message_gone", "Anna", ChatXmlTexts))
        assertEquals("⁨Anna⁩ can’t get reactions yet. ⁨Anna⁩’s app is older or not checked yet.",
            ChatModel.reactionErrorText("reaction_old_app", "Anna", ChatXmlTexts))
        assertNull(ChatModel.reactionErrorText("outbox full", "Anna", ChatXmlTexts))
    }

    @Test fun aRefusalWithoutPlainWordsGetsAGeneralSentence() {
        assertEquals("Your reaction was not sent. Try again.",
            ChatModel.reactionRefused("database is locked", "Anna", ChatXmlTexts))
        assertEquals("That message is not available any more.",
            ChatModel.reactionRefused("message_gone", "Anna", ChatXmlTexts))
    }

    @Test fun aRowActsOnItsOwnMessageWhenBothSidesShareAnId() {
        val page = GroupChat.Page(listOf(message("m", author = anna, text = "hers"),
            message("m", author = me, text = "mine")), null)
        assertEquals("mine", ChatModel.rowMessage(page, "m", true, me)!!.text)
        assertEquals("hers", ChatModel.rowMessage(page, "m", false, me)!!.text)
    }

    @Test fun aQuoteOfOnesOwnMessageIsSpokenAsSuch() {
        val own = screen(message("t", reply = GroupChat.Quote("x", true, "present", true, "my lamp"))).say("t")
        assertTrue(own.description!!, "Reply to your message: ⁨my lamp⁩" in own.description!!)
    }

    @Test fun aDroppedReactionIsToldApartFromAnyOtherChange() {
        val dropped = """{"event":"chat_extras_changed","details":{"contact":"$anna","reaction_dropped":true}}"""
        assertEquals(setOf(ChatKey(anna, false)), ChatInbox.arrivals(JSONArray("[$dropped]")).dropped)
    }

    // The composer bar.

    @Test fun theComposerBarNamesTheAuthorAndTheFirstLine() {
        val target = ReplyTarget("x", false, "Anna", "first line\nsecond line")
        val bar = screen(peerTakes = "yes", replyTarget = target).replyBar!!
        assertEquals("Replying to ⁨Anna⁩", bar.title)
        assertEquals("⁨first line⁩", bar.preview)
        assertNull(bar.note)
    }

    @Test fun theComposerBarTellsAboutAnOlderOrUnknownPhone() {
        val target = ReplyTarget("x", false, "Anna", "first line")
        for (peer in listOf("no", "unknown")) {
            val bar = screen(peerTakes = peer, replyTarget = target).replyBar!!
            assertEquals("⁨Anna⁩ sees your answer without the quote. ⁨Anna⁩’s app is older or not checked yet.", bar.note)
        }
        // An older node says nothing about the other phone: no note, as today.
        // Answering an own text: the note is still about Anna's phone, not the author's.
        val ownTarget = ReplyTarget("x", true, "You", "mine")
        assertEquals("⁨Anna⁩ sees your answer without the quote. ⁨Anna⁩’s app is older or not checked yet.",
            screen(peerTakes = "no", replyTarget = ownTarget).replyBar!!.note)
        assertNull(screen(peerTakes = null, replyTarget = target).replyBar!!.note)
        // Replying is a one-to-one thing.
        assertNull(screen(groupChat = true, peerTakes = "yes", replyTarget = target).replyBar)
        assertNull(screen(peerTakes = "yes").replyBar)
    }

    @Test fun namesAndQuotedStartsAreDirectionIsolatedWhereTheyStand() {
        val rtlName = "אבי"
        val target = ReplyTarget("x", false, rtlName, "שלום\nnext")
        val bar = screen(replyTarget = target).replyBar!!
        assertTrue(bar.title.contains("⁨$rtlName⁩"))
        assertTrue(bar.preview.contains("⁨שלום⁩"))
        assertFalse(bar.preview.contains("\n"))
    }

    // The request that carries a reply, long text included.

    @Test fun aReplyRidesOnTheTextRequestAndLongTextStaysOneRequest() {
        val target = ReplyTarget("x", true, "You", "earlier")
        val long = "word ".repeat(300).trim()
        val request = GroupChat.personalRequest(anna, long, target)
        assertEquals(anna, request.getString("to"))
        assertEquals(long, request.getString("message"))
        assertEquals("x", request.getJSONObject("reply").getString("to"))
        assertTrue(request.getJSONObject("reply").getBoolean("mine"))
        // Without a reply the request is exactly as today.
        val plain = GroupChat.personalRequest(anna, "hi", null)
        assertFalse(plain.has("reply"))
    }

    // The silent refresh.

    @Test fun chatExtrasChangedRefreshesWithoutANoticeOrAcount() {
        val event = """{"event":"chat_extras_changed","details":{"contact":"$anna"}}"""
        val arrivals = ChatInbox.arrivals(JSONArray("[$event]"))
        assertTrue(arrivals.messages.isEmpty())
        assertTrue(arrivals.offers.isEmpty())
        assertFalse("no revision change for Chats: no new place, no count", arrivals.changed)
        assertEquals(setOf(ChatKey(anna, false)), arrivals.extras)
        // Beside a real arrival, the arrival still counts and the extras are still only extras.
        val mixed = ChatInbox.arrivals(JSONArray(
            """[$event,{"event":"text_received","details":{"source":"$anna","message_id":"m1"}}]"""))
        assertEquals(setOf("m1"), mixed.messages[ChatKey(anna, false)])
        assertEquals(setOf(ChatKey(anna, false)), mixed.extras)
        assertTrue(mixed.changed)
    }

    // An answer without the new fields: the chat exactly as today.

    @Test fun anAnswerWithoutTheNewFieldsShowsTheChatExactlyAsToday() {
        val result = JSONObject("""{"messages":[
            {"kind":"message","message_id":"t","author":"$anna","text":"Bring the lamp"},
            {"kind":"message","message_id":"m","author":"$me","text":"On my way","state":"delivered"}]}""")
        val page = GroupChat.page(result, 0)
        assertNull(page.peerTakesReplies)
        val built = screen(page.messages[0], page.messages[1], peerTakes = null)
        val received = built.say("t")
        assertEquals(listOf(ChatOption.COPY, ChatOption.REPORT), received.options)
        assertFalse(received.reacts)
        assertFalse(received.canReply)
        assertNull(received.reactionNote)
        assertNull(received.quote)
        assertTrue(received.chips.isEmpty())
        val ownSay = built.say("m")
        assertTrue(ownSay.reacts == false)
        assertEquals(listOf(ChatOption.COPY), ownSay.options)
        assertFalse(received.description.contains("Reactions"))
        assertFalse(received.description.contains("Reply to"))
    }

    @Test fun theHoldHintNamesReplyAndReactOnlyWhereTheyAreOffered() {
        fun hint(built: ChatScreen) = built.items.filterIsInstance<ChatItem.Note>()
            .singleOrNull { it.key == "hold" }?.text
        assertEquals("Hold a message to reply, react, copy or report.",
            hint(screen(message("t"), holdHint = true)))
        // The other phone takes no reactions: Reply is offered, so it is named, and "react" is not.
        for (peer in listOf("no", "unknown")) assertEquals("Hold a message to reply, copy or report.",
            hint(screen(message("t"), peerTakes = peer, holdHint = true)))
        // An older node offers neither: the old words stay.
        assertEquals("Hold a message to copy it or to report it.",
            hint(screen(message("t"), peerTakes = null, holdHint = true)))
        // And in a group, as today.
        assertEquals("Hold a message to copy it or to report it.",
            hint(screen(message("t"), groupChat = true, holdHint = true)))
    }

    // The emoji row's shape at large text and on a narrow screen.

    @Test fun theEmojiRowWrapsAt200PercentAndFits320dp() {
        assertEquals(6, chatEmojiPerRow(1f, 288))
        assertEquals(6, chatEmojiPerRow(1f, 360))
        assertEquals(3, chatEmojiPerRow(2f, 288))
        assertEquals(3, chatEmojiPerRow(2f, 360))
        assertEquals(4, chatEmojiPerRow(1f, 200))
        assertEquals(1, chatEmojiPerRow(1f, 40))
    }
}
