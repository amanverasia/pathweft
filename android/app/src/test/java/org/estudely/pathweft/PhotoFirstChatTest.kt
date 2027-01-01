package org.estudely.pathweft

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.File
import java.time.Instant
import java.time.ZoneId
import java.util.Locale

/** A first message that is a photo or voice note gives the chat a row on both phones, and its title has the name. */
class PhotoFirstChatTest {
    private val photoWord = PhotoXmlTexts.strings.getValue("photo_notice")
    private val voiceWord = PhotoXmlTexts.strings.getValue("photo_notice_voice")
    private val you = { word: String -> String.format(Locale.ENGLISH, PhotoXmlTexts.strings.getValue("photo_you"), word) }
    private val anna = "%064x".format(1)
    private val ravi = "%064x".format(2)
    private val me = "%064x".format(9)
    private val group = "%064x".format(7)
    private val names = mapOf(anna to "Anna", ravi to "Ravi")

    private fun store() = PhotoArrivalStore(FakePrefs())

    private fun rows(
        store: PhotoArrivalStore, base: List<ChatInbox.Row> = emptyList(), contacts: List<String> = listOf(anna, ravi),
        blocked: Set<String> = emptySet(), muted: Set<ChatKey> = emptySet(),
    ) = ChatPhotoArrivals.merge(base, contacts, blocked, muted, store, photoWord, voiceWord, you)

    private fun snapshot(
        store: PhotoArrivalStore, base: List<ChatInbox.Row> = emptyList(), contacts: List<String> = listOf(anna, ravi),
        blocked: Set<String> = emptySet(), muted: Set<ChatKey> = emptySet(),
    ): ChatInbox.Snapshot {
        val merged = rows(store, base, contacts, blocked, muted)
        return ChatInbox.Snapshot(ChatInbox.sorted(merged), contacts, 0, false)
    }

    private fun textRow(
        id: String, preview: String, at: Long, unread: Int = 0, group: Boolean = false,
        name: String? = null, mine: Boolean = false, author: String? = null,
    ) = ChatInbox.Row(ChatKey(id, group), name, preview, at, unread, mine = mine, author = author, sortMs = at)

    @Test fun sentPhotoAloneGetsADirectRowWithYouPhotoAndNoUnread() {
        val store = store()
        val key = ChatKey(anna, false)
        store.record(key, PhotoArrivalStore.Stored("p1", "photo", "", true, 100))
        val merged = snapshot(store)
        val row = merged.rows.single()
        assertEquals(key, row.key)
        assertNull(row.name)
        assertEquals("You: Photo", row.preview)
        assertEquals(100, row.timeMs)
        assertEquals(100, row.sortMs)
        assertEquals(0, row.unread)
        assertTrue(row.mine)
        assertFalse(row.muted)
        assertEquals(0, merged.unread)
        // The Chats row takes the contact's saved name and shows the photo, with no empty-state note.
        val screen = ChatsModel.build(
            ChatsInput(true, merged, names = names, nowMs = 1_000,
                times = NetworkTimes(ZoneId.of("UTC"), Locale.ENGLISH, true)),
            ChatsXmlTexts,
        )
        val chat = screen.items.filterIsInstance<ChatsItem.Chat>().single()
        assertEquals("Anna", chat.name)
        assertEquals("You: Photo", chat.preview)
        assertNull(chat.unread)
        assertTrue(screen.items.none { it is ChatsItem.Note && it.key in setOf("nobody", "empty") })
    }

    @Test fun receivedPhotoAloneGetsARowWithUnreadUntilOpened() {
        val store = store()
        val key = ChatKey(anna, false)
        store.record(key, PhotoArrivalStore.Stored("p1", "photo", anna, false, 100))
        store.record(key, PhotoArrivalStore.Stored("p2", "photo", anna, false, 200))
        val first = snapshot(store)
        val row = first.rows.single()
        assertEquals("Photo", row.preview)
        assertEquals(200, row.timeMs)
        assertEquals(2, row.unread)
        assertFalse(row.mine)
        assertEquals(2, first.unread)
        // Opening the chat clears the received count on the same row (never a second row).
        assertTrue(store.markReceivedSeen(key))
        val later = snapshot(store)
        assertEquals(1, later.rows.size)
        assertEquals(0, later.rows.single().unread)
        assertEquals(0, later.unread)
    }

    @Test fun ownAndReceivedVoiceNotesUseTheVoicePreview() {
        val store = store()
        store.record(ChatKey(anna, false), PhotoArrivalStore.Stored("v1", "voice", "", true, 100))
        store.record(ChatKey(ravi, false), PhotoArrivalStore.Stored("v2", "voice", ravi, false, 200))
        val merged = snapshot(store)
        val annaRow = merged.rows.single { it.key.id == anna }
        val raviRow = merged.rows.single { it.key.id == ravi }
        assertEquals("You: Voice message", annaRow.preview)
        assertTrue(annaRow.mine)
        assertEquals(0, annaRow.unread)
        assertEquals("Voice message", raviRow.preview)
        assertFalse(raviRow.mine)
        assertEquals(1, raviRow.unread)
        assertEquals(1, merged.unread)
    }

    @Test fun groupStoreEntryNeverCreatesARowAndMergesIntoAnExistingOne() {
        val store = store()
        val groupKey = ChatKey(group, true)
        store.record(groupKey, PhotoArrivalStore.Stored("gp", "photo", anna, false, 300))
        // No group_status row: a group photo must not invent a row, even if the same id string is a contact.
        assertTrue(rows(store, contacts = listOf(anna, group)).isEmpty())
        // An existing group row with no text yet gets the photo preview and its author.
        val base = listOf(textRow(group, "No messages yet", 0, group = true, name = "Lake trip"))
        val merged = snapshot(store, base = base, contacts = listOf(anna, group))
        val row = merged.rows.single()
        assertEquals(groupKey, row.key)
        assertEquals("Photo", row.preview)
        assertEquals(300, row.timeMs)
        assertEquals(300, row.sortMs)
        assertEquals(1, row.unread)
        assertEquals(anna, row.author)
    }

    @Test fun blockedAndDeletedContactsGetNoPhotoOnlyRow() {
        val store = store()
        store.record(ChatKey(anna, false), PhotoArrivalStore.Stored("p1", "photo", anna, false, 100))
        store.record(ChatKey(ravi, false), PhotoArrivalStore.Stored("p2", "photo", ravi, false, 100))
        // Anna is blocked: no row, no unread in the badge.
        val blocked = snapshot(store, blocked = setOf(anna))
        assertEquals(listOf(ravi), blocked.rows.map { it.key.id })
        assertEquals(1, blocked.unread)
        // Anna was deleted (no longer in the node's contacts): no row either.
        val deleted = snapshot(store, contacts = listOf(ravi))
        assertEquals(listOf(ravi), deleted.rows.map { it.key.id })
        // Neither contacts at all: no photo-only rows.
        assertTrue(snapshot(store, contacts = emptyList()).rows.isEmpty())
    }

    @Test fun deletingPhotosChatOrAllClearsPhotoOnlyRows() {
        val store = store()
        val key = ChatKey(anna, false)
        store.record(key, PhotoArrivalStore.Stored("p1", "photo", anna, false, 100))
        store.record(key, PhotoArrivalStore.Stored("p2", "photo", anna, false, 200))
        // Deleting the last photo falls back to the earlier one, never a row for the deleted item.
        store.forgetItem("p2")
        assertEquals("Photo", snapshot(store).rows.single().preview)
        assertEquals(100, snapshot(store).rows.single().timeMs)
        // Deleting the only photo removes the row (no ghost).
        store.forgetItem("p1")
        assertTrue(snapshot(store).rows.isEmpty())
        // Deleting the chat forgets its stored items too.
        store.record(key, PhotoArrivalStore.Stored("p3", "photo", anna, false, 300))
        store.forget(key)
        assertTrue(snapshot(store).rows.isEmpty())
        // Delete all photos clears everything.
        store.record(key, PhotoArrivalStore.Stored("p4", "photo", anna, false, 400))
        store.clear()
        assertTrue(snapshot(store).rows.isEmpty())
    }

    @Test fun deletionPathsInTheAppClearTheArrivalStore() {
        val center = File("src/main/java/org/estudely/pathweft/ChatCenter.kt").readText().filterNot { it.isWhitespace() }
        assertTrue(center.contains("funforget(key:ChatKey){photoArrivals?.forget(key)"))
        assertTrue(center.contains("funphotoDeleted(itemId:String){photoArrivals?.forgetItem(itemId)"))
        assertTrue(center.contains("funphotosDeleted(){photoArrivals?.clear()"))
        val bridge = File("src/main/java/org/estudely/pathweft/PhotoNodeBridge.kt").readText()
        assertTrue(bridge.contains("NodeController.photoDeleted(itemId)"))
        assertTrue(bridge.contains("NodeController.photosDeleted()"))
        val controller = File("src/main/java/org/estudely/pathweft/NodeController.kt").readText()
        assertTrue(controller.contains("runCatching { chats.forget(ChatKey(id, false)) }"))
        assertTrue(controller.contains("runCatching { chats.forget(ChatKey(payload.getString(\"contact\"), false)) }"))
    }

    @Test fun laterFirstTextMakesOneRowWithTheTextLast() {
        val store = store()
        val key = ChatKey(anna, false)
        store.record(key, PhotoArrivalStore.Stored("p1", "photo", anna, false, 100))
        val before = snapshot(store)
        assertEquals(listOf("Photo"), before.rows.map { it.preview })
        // The first text arrives later: the node now returns a direct conversation row for the same contact.
        val text = textRow(anna, "hello", 200, unread = 1)
        val after = snapshot(store, base = listOf(text))
        assertEquals(1, after.rows.size)
        val row = after.rows.single()
        assertEquals(key, row.key)
        assertEquals("hello", row.preview)
        assertEquals(200, row.timeMs)
        assertEquals(200, row.sortMs)
        assertEquals(2, row.unread) // one text plus the still-unseen photo
        // Opening the chat clears the photo part; the text part stays until its own read mark.
        store.markReceivedSeen(key)
        assertEquals(1, snapshot(store, base = listOf(text)).rows.single().unread)
    }

    @Test fun photoOnlyRowsSortByTimeAndMutedCountsStayOffTheBadge() {
        val store = store()
        store.record(ChatKey(anna, false), PhotoArrivalStore.Stored("p1", "photo", anna, false, 100))
        store.record(ChatKey(ravi, false), PhotoArrivalStore.Stored("p2", "photo", ravi, false, 300))
        val base = listOf(textRow(me, "middle", 200))
        val muted = setOf(ChatKey(ravi, false))
        val merged = snapshot(store, base = base, contacts = listOf(anna, ravi), muted = muted)
        assertEquals(listOf(ravi, me, anna), merged.rows.map { it.key.id })
        assertEquals(1, merged.rows.single { it.key.id == anna }.unread)
        val raviRow = merged.rows.single { it.key.id == ravi }
        assertEquals(1, raviRow.unread)
        assertTrue(raviRow.muted)
        // Badge total counts Anna's one unread chat; the muted Ravi row keeps its own count on the row.
        assertEquals(1, merged.unread)
    }

    @Test fun photoOnlyRowIsNotDuplicatedWithRepeatedContactsOrExistingRows() {
        val store = store()
        val key = ChatKey(anna, false)
        store.record(key, PhotoArrivalStore.Stored("p1", "photo", anna, false, 100))
        assertTrue(rows(store, contacts = listOf(anna, anna)).count { it.key == key } == 1)
        val base = listOf(textRow(anna, "No messages yet", 50))
        assertEquals(1, rows(store, base = base, contacts = listOf(anna, anna)).count { it.key == key })
    }

    @Test fun directTitleUsesTheSavedNameAndPhotoPageGetsTheSameTitle() {
        val short = SavedMessages.shortId(anna)
        // A saved name wins over a stale short ID passed by an older Chats or Network row.
        assertEquals("Anna", ChatTitles.direct(names, anna, short))
        // Before the names are read, the name passed when opening fills the title.
        assertEquals("Anna", ChatTitles.direct(emptyMap(), anna, "Anna"))
        assertEquals("Anna", ChatTitles.direct(mapOf(anna to " "), anna, "Anna"))
        assertNull(ChatTitles.direct(emptyMap(), anna, null))
        assertNull(ChatTitles.direct(emptyMap(), anna, "  "))
        // The header and the photo page ("To <name>") share this title.
        val title = ChatTitles.direct(names, anna, short)
        assertEquals("Anna", ChatModel.name(anna, title))
        val chat = File("src/main/java/org/estudely/pathweft/GroupChatActivity.kt").readText()
        assertTrue(chat.contains("ChatTitles.direct(names, key.id, intent.getStringExtra(\"name\"))"))
        assertTrue(chat.contains("peerName = title() ?: ChatModel.name(key.id, null)"))
    }

    @Test fun chatListShowsTheCaptionMarkedAsAPhotoForOwnAndReceivedRows() {
        val store = store()
        val key = ChatKey(anna, false)
        store.record(key, PhotoArrivalStore.Stored("p1", "photo", anna, false, 100, "a sunny day"))
        val received = snapshot(store).rows.single()
        assertEquals("Photo: a sunny day", received.preview)
        store.record(key, PhotoArrivalStore.Stored("p2", "photo", "", true, 200, "my caption"))
        val own = snapshot(store).rows.single()
        assertEquals("You: Photo: my caption", own.preview)
        assertTrue(own.mine)
        // Long or multiline captions become one short preview line.
        val longCaption = "line one\n" + "word ".repeat(80)
        store.record(ChatKey(ravi, false), PhotoArrivalStore.Stored("p3", "photo", ravi, false, 300, longCaption))
        val preview = snapshot(store).rows.first { it.key == ChatKey(ravi, false) }.preview
        assertTrue(preview.startsWith("Photo: line one word word"))
        assertFalse(preview.contains('\n'))
        assertTrue(preview.length <= "Photo: ".length + PhotoModel.PREVIEW_CAPTION_CHARS + 1)
    }

    @Test fun captionSurvivesOnlyInMemoryAndClearDropsIt() {
        val prefs = FakePrefs()
        val store = PhotoArrivalStore(prefs)
        val key = ChatKey(anna, false)
        store.record(key, PhotoArrivalStore.Stored("p1", "photo", anna, false, 100, "hello"))
        assertEquals("Photo: hello", rows(store).single().preview)
        // Saved file has no caption text, and a fresh store needs the cold item_list lookup.
        val cold = PhotoArrivalStore(prefs)
        assertNull(cold.last(key)!!.caption)
        assertEquals("Photo", rows(cold).single().preview)
        cold.rememberCaption("p1", "hello")
        assertEquals("Photo: hello", rows(cold).single().preview)
        cold.clear()
        assertTrue(rows(cold).isEmpty())
    }
}
