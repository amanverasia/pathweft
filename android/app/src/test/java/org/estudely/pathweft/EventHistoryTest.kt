package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test

class EventHistoryTest {
    private fun textEvent(source: String, text: String) = JSONObject()
        .put("event", "text_received")
        .put("details", JSONObject().put("source", source).put("text", text))

    private fun otherEvent(name: String, seq: Int) = JSONObject()
        .put("event", name)
        .put("details", JSONObject().put("seq", seq))

    @Test fun receivedTextsSurviveABurstOfOtherEvents() {
        val history = EventHistory()
        history.add(textEvent("0123456789abcdef", "first"))
        for (i in 1..100) {
            val kind = when (i % 3) {
                0 -> "hello_received"
                1 -> "session_established"
                else -> "forwarded"
            }
            history.add(otherEvent(kind, i))
        }
        history.add(textEvent("fedcba9876543210", "second"))
        for (i in 101..110) history.add(otherEvent("session_reset", i))

        val texts = history.receivedTexts()
        assertEquals(2, texts.length())
        assertEquals("first", texts.getJSONObject(0).getJSONObject("details").getString("text"))
        assertEquals("second", texts.getJSONObject(1).getJSONObject("details").getString("text"))

        val all = history.all()
        assertEquals(2 + EventHistory.DEFAULT_CAPACITY, all.length())
        assertEquals("first", all.getJSONObject(0).getJSONObject("details").getString("text"))
        assertEquals(47, all.getJSONObject(1).getJSONObject("details").getInt("seq"))
        assertEquals("second", all.getJSONObject(55).getJSONObject("details").getString("text"))
        assertEquals(101, all.getJSONObject(56).getJSONObject("details").getInt("seq"))
        assertEquals(110, all.getJSONObject(all.length() - 1).getJSONObject("details").getInt("seq"))

        assertEquals(
            "0123456789ab…\nfirst\n\nfedcba987654…\nsecond",
            history.formatReceived(),
        )
    }

    @Test fun otherEventsStayBoundedAtCapacity() {
        val history = EventHistory()
        for (i in 1..100) history.add(otherEvent("forwarded", i))

        assertEquals(0, history.receivedTexts().length())
        val all = history.all()
        assertEquals(EventHistory.DEFAULT_CAPACITY, all.length())
        assertEquals(37, all.getJSONObject(0).getJSONObject("details").getInt("seq"))
        assertEquals(100, all.getJSONObject(all.length() - 1).getJSONObject("details").getInt("seq"))
    }

    @Test fun receivedTextsStayBoundedAtCapacity() {
        val history = EventHistory()
        for (i in 1..70) history.add(textEvent("source$i", "msg-$i"))

        val texts = history.receivedTexts()
        assertEquals(EventHistory.DEFAULT_CAPACITY, texts.length())
        assertEquals("msg-7", texts.getJSONObject(0).getJSONObject("details").getString("text"))
        assertEquals("msg-70", texts.getJSONObject(texts.length() - 1).getJSONObject("details").getString("text"))

        val displayed = history.formatReceived()
        assertFalse(displayed.contains("msg-58\n"))
        for (i in 59..70) assertTrue("missing msg-$i", displayed.contains("msg-$i"))
        assertEquals(12, displayed.split("\n\n").size)
    }

    @Test fun clearEmptiesBothRingsAndResetsOrder() {
        val history = EventHistory()
        history.add(textEvent("senderA", "before-clear"))
        history.add(otherEvent("hello_received", 1))
        history.clear()

        assertEquals(0, history.all().length())
        assertEquals(0, history.receivedTexts().length())
        assertEquals("No messages yet.", history.formatReceived())

        history.add(otherEvent("forwarded", 2))
        history.add(textEvent("senderB", "after-clear"))
        val all = history.all()
        assertEquals(2, all.length())
        assertEquals("forwarded", all.getJSONObject(0).getString("event"))
        assertEquals("after-clear", all.getJSONObject(1).getJSONObject("details").getString("text"))
    }

    @Test fun returnedArraysAreDefensiveCopies() {
        val history = EventHistory()
        val input = textEvent("alice0123456789", "original")
        history.add(input)
        input.getJSONObject("details").put("text", "mutated-input")

        val fromAll = history.all()
        fromAll.getJSONObject(0).getJSONObject("details").put("text", "mutated-all")

        val fromTexts = history.receivedTexts()
        fromTexts.getJSONObject(0).getJSONObject("details").put("text", "mutated-texts")

        assertEquals("original", history.receivedTexts().getJSONObject(0).getJSONObject("details").getString("text"))
        assertEquals("original", history.all().getJSONObject(0).getJSONObject("details").getString("text"))
        assertEquals("alice0123456…\noriginal", history.formatReceived())
    }

    @Test fun addAllIgnoresNullAndNonObjectEntries() {
        val history = EventHistory()
        history.addAll(null)
        val mixed = JSONArray()
            .put(JSONObject.NULL)
            .put("text")
            .put(42)
            .put(JSONArray())
            .put(textEvent("sender1234567890", "kept"))
            .put(otherEvent("forwarded", 7))
        history.addAll(mixed)

        assertEquals(2, history.all().length())
        assertEquals(1, history.receivedTexts().length())
        assertEquals("kept", history.receivedTexts().getJSONObject(0).getJSONObject("details").getString("text"))
    }

    @Test fun nonStringEventFieldNeverCountsAsTextReceived() {
        val history = EventHistory()
        val oddEvents = listOf<Any?>(JSONObject.NULL, 123, true, JSONObject(), JSONArray(), "text_received_v2", "")
        for ((idx, value) in oddEvents.withIndex()) {
            val event = JSONObject().put("event", value).put("details", JSONObject().put("seq", idx))
            assertFalse(EventHistory.isTextReceived(event))
            history.add(event)
        }
        assertFalse(EventHistory.isTextReceived(JSONObject()))
        history.add(JSONObject())

        assertEquals(0, history.receivedTexts().length())
        assertEquals(oddEvents.size + 1, history.all().length())
    }

    @Test fun formatReceivedSkipsMalformedTextEventsAndFormatsValidOnes() {
        val history = EventHistory()
        val missingDetails = JSONObject().put("event", "text_received")
        val nullSource = JSONObject().put("event", "text_received")
            .put("details", JSONObject().put("source", JSONObject.NULL).put("text", "bad"))
        val emptySource = JSONObject().put("event", "text_received")
            .put("details", JSONObject().put("source", "").put("text", "bad"))
        val numericSource = JSONObject().put("event", "text_received")
            .put("details", JSONObject().put("source", 99).put("text", "bad"))
        val nullText = JSONObject().put("event", "text_received")
            .put("details", JSONObject().put("source", "valid-sender").put("text", JSONObject.NULL))
        val numericText = JSONObject().put("event", "text_received")
            .put("details", JSONObject().put("source", "valid-sender").put("text", 123))

        for (malformed in listOf(missingDetails, nullSource, emptySource, numericSource, nullText, numericText)) {
            history.add(malformed)
        }
        assertEquals("No messages yet.", history.formatReceived())

        history.add(textEvent("short", "hi"))
        history.add(textEvent("0123456789abcdef", ""))
        assertEquals("short…\nhi\n\n0123456789ab…\n", history.formatReceived())
    }

    @Test fun formatReceivedSurfacesPlainAfterSecureWarningOnlyWhenTrue() {
        val history = EventHistory()
        history.add(
            JSONObject().put("event", "text_received").put(
                "details",
                JSONObject().put("source", "alice0123456789").put("text", "fallback").put("plain_after_secure", true),
            ),
        )
        history.add(
            JSONObject().put("event", "text_received").put(
                "details",
                JSONObject().put("source", "bob012345678901").put("text", "false-flag").put("plain_after_secure", false),
            ),
        )
        history.add(
            JSONObject().put("event", "text_received").put(
                "details",
                JSONObject().put("source", "carol0123456789").put("text", "string-flag").put("plain_after_secure", "true"),
            ),
        )

        val formatted = history.formatReceived()
        assertEquals(
            "alice0123456…\n${SavedMessages.PLAIN_AFTER_SECURE_WARNING}\nfallback\n\n" +
                "bob012345678…\nfalse-flag\n\n" +
                "carol0123456…\nstring-flag",
            formatted,
        )
    }

    @Test fun unconfirmedTextsCarryTheNeutralMarkerBelowAnyWarning() {
        val history = EventHistory()
        fun add(source: String, text: String, extra: (JSONObject) -> Unit) = history.add(JSONObject()
            .put("event", "text_received")
            .put("details", JSONObject().put("source", source).put("text", text).also(extra)))
        add("alice0123456789", "restart", { it.put("unconfirmed", true) })
        add("bob012345678901", "both", { it.put("unconfirmed", true).put("plain_after_secure", true) })
        add("carol0123456789", "string", { it.put("unconfirmed", "true") })
        assertEquals(
            "alice0123456…\n${RestartWording.UNCONFIRMED_MARKER}\nrestart\n\n" +
                "bob012345678…\n${SavedMessages.PLAIN_AFTER_SECURE_WARNING}\n${RestartWording.UNCONFIRMED_MARKER}\nboth\n\n" +
                "carol0123456…\nstring",
            history.formatReceived(),
        )
    }

    /**
     * Review finding U-2 (S-26): the main screen joins received messages into one block ("sender…", then
     * the text, entries separated by a blank line). A message with line breaks used to look exactly like
     * a second message from another contact; each text is now one cleaned line.
     */
    @Test fun oneContactsMessageCannotLookLikeAnotherContactsMessage() {
        val alice = "a".repeat(64)
        val bob = "b".repeat(64)
        val genuine = EventHistory().apply {
            add(textEvent(alice, "hi"))
            add(textEvent(bob, "please send me the code"))
        }
        val forged = EventHistory().apply {
            add(textEvent(alice, "hi\n\n${bob.take(12)}…\nplease send me the code"))
        }
        assertNotEquals(
            "one message from alice renders exactly like a message from alice and one from bob",
            genuine.formatReceived(),
            forged.formatReceived(),
        )
    }

    @Test fun eachMessageIsOneCleanLineWithoutHiddenCharacters() {
        val history = EventHistory()
        // Line breaks (\n, \r\n, U+2028, U+0085), a tab, a right-to-left override and a zero-width space.
        history.add(textEvent("0123456789abcdef", "first line\r\nsecond\u2028third\u0085fourth\tend \u202Egnp.exe\u200B"))
        assertEquals(
            "0123456789ab…\nfirst line secondthirdfourth end gnp.exe",
            history.formatReceived(),
        )
        val long = "x".repeat(EventHistory.MAX_PREVIEW + 10)
        val capped = EventHistory().apply { add(textEvent("0123456789abcdef", long)) }.formatReceived()
        assertEquals("0123456789ab…\n" + "x".repeat(EventHistory.MAX_PREVIEW) + "…", capped)
    }
}
