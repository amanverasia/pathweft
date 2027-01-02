package org.estudely.pathweft

import org.junit.Assert.assertEquals
import org.junit.Test

/**
 * Paging a chat's items when photos, pages and other kinds share one `item_list`, and a filtered batch can be
 * empty in the middle. The fault: `start` used to move by the kept rows, so the next call returned the same
 * rows again (two photo rows with one key crashed ChatRows.show) or a short kept batch ended the loop too soon.
 */
class ChatItemPagingTest {
    private data class Raw(val photo: PhotoItem? = null, val page: PageItem? = null)

    private class Source(val rows: List<Raw>, val total: Int = rows.size, val hideTotal: Boolean = false) {
        fun photos(start: Int, limit: Int): ChatItemBatch<PhotoItem> {
            val slice = rows.drop(start).take(limit)
            return ChatItemBatch(slice.mapNotNull { it.photo }, slice.size, if (hideTotal) -1 else total)
        }

        fun pages(start: Int, limit: Int): ChatItemBatch<PageItem> {
            val slice = rows.drop(start).take(limit)
            return ChatItemBatch(slice.mapNotNull { it.page }, slice.size, if (hideTotal) -1 else total)
        }
    }

    private fun photo(id: String) = PhotoItem(id, mine = false, peerName = "Ali", status = PhotoStatus.RECEIVED,
        bytesVersion = 1)

    private fun page(id: String) = PageItem(id = id, pageKey = "a".repeat(64), label = id, version = 1,
        gone = false, mine = false, authorId = "ali", title = "Title $id", name = "Aman", publishMs = 1)

    private class MixedPhotoNode(val source: Source) : PhotoNode {
        override fun photoBatch(peerId: String, group: Boolean, start: Int, limit: Int) = source.photos(start, limit)
        override fun listPhotos(peerId: String, group: Boolean, start: Int, limit: Int) = source.photos(start, limit).items
        override fun canSend(peerId: String, group: Boolean, kind: String): ItemCanSend? = null
        override fun nearbyNow(peerId: String, group: Boolean) = false
        override fun sendPhoto(peerId: String, group: Boolean, kind: String, thumbnail: ByteArray, data: ByteArray,
                               width: Int, height: Int, durationMs: Long, caption: String?): String? = null
        override fun readPhotoBytes(itemId: String, thumbnail: Boolean): ByteArray? = null
        override fun deletePhoto(itemId: String) = false
        override fun deleteAllPhotos() = false
        override fun photoSpaceBytes() = 0L
        override fun retryPhoto(itemId: String) = false
    }

    private class MixedPageNode(val source: Source) : PageNode {
        override fun pageBatch(peerId: String, group: Boolean, start: Int, limit: Int) = source.pages(start, limit)
        override fun listChatPages(peerId: String, group: Boolean, start: Int, limit: Int) = source.pages(start, limit).items
        override fun supported() = true
        override fun canSend(peerId: String, group: Boolean): ItemCanSend? = null
        override fun read(pageKey: String, label: String): PageRead? = null
        override fun publish(label: String, title: String, name: String, endMs: Long, html: ByteArray,
                             peerId: String?, group: Boolean, share: Boolean?): PagePublish? = null
        override fun send(pageKey: String, label: String, peerId: String, group: Boolean) = false
        override fun takeDown(label: String): PagePublish? = null
        override fun delete(pageKey: String, label: String): PageDelete? = null
        override fun block(pageKey: String) = false
        override fun unblock(pageKey: String) = false
        override fun blocks(): List<String>? = null
        override fun space(): PageSpace? = null
        override fun revision(): String? = "1"
        override fun reportText(pageKey: String, label: String): PageReport? = null
        override fun deleteAll() = false
        override fun share(label: String, on: Boolean): PageShare? = null
        override fun shelf(contact: String): PageShelf? = null
        override fun visit(contact: String, label: String?): PageVisit? = null
        override fun ownPages(): List<PageListRow>? = null
        override fun lastError(): String? = null
    }

    @Test fun mixedRowsInBothOrdersKeepEachItemOnce() {
        // Newest first, page then photo (the order that made two photo rows with the same key).
        val pageFirst = Source(listOf(Raw(page = page("p1")), Raw(photo = photo("f1"))))
        assertEquals(listOf("f1"), loadAllPhotos(MixedPhotoNode(pageFirst), "ali", false)!!.map { it.id })
        assertEquals(listOf("p1"), loadAllPages(MixedPageNode(pageFirst), "ali", false)!!.map { it.id })
        // Photo then page.
        val photoFirst = Source(listOf(Raw(photo = photo("f1")), Raw(page = page("p1"))))
        assertEquals(listOf("f1"), loadAllPhotos(MixedPhotoNode(photoFirst), "ali", false)!!.map { it.id })
        assertEquals(listOf("p1"), loadAllPages(MixedPageNode(photoFirst), "ali", false)!!.map { it.id })
    }

    @Test fun hundredAndFiftyMixedRowsGiveEveryPhotoAndPageInEachOrder() {
        val rows = (0 until 150).map { i ->
            if (i % 2 == 0) Raw(photo = photo("f$i")) else Raw(page = page("p$i"))
        }
        val node = Source(rows)
        val photos = loadAllPhotos(MixedPhotoNode(node), "ali", false)!!
        val pages = loadAllPages(MixedPageNode(node), "ali", false)!!
        assertEquals((0 until 150 step 2).map { "f$it" }, photos.map { it.id })
        assertEquals((1 until 150 step 2).map { "p$it" }, pages.map { it.id })
        // Same set with the rows in the other order.
        val reversed = Source(rows.reversed())
        assertEquals(photos.map { it.id }.toSet(),
            loadAllPhotos(MixedPhotoNode(reversed), "ali", false)!!.map { it.id }.toSet())
        assertEquals(pages.map { it.id }.toSet(),
            loadAllPages(MixedPageNode(reversed), "ali", false)!!.map { it.id }.toSet())
    }

    @Test fun emptyFilteredBatchInTheMiddleDoesNotEndPaging() {
        // 250 raw rows, limit 100: rows 0..9 and 200..209 pages+photos, rows 10..199 photos only (pages empty in
        // the middle batch), rows 210..249 photos+pages. Total known and unknown both reach the older pages.
        val rows = mutableListOf<Raw>()
        for (i in 0 until 250) {
            rows += when {
                i < 10 || i in 200 until 210 -> if (i % 2 == 0) Raw(page = page("p$i")) else Raw(photo = photo("f$i"))
                i in 10 until 200 -> Raw(photo = photo("f$i"))
                else -> if (i % 2 == 0) Raw(page = page("p$i")) else Raw(photo = photo("f$i"))
            }
        }
        for (hideTotal in listOf(false, true)) {
            val source = Source(rows, hideTotal = hideTotal)
            val pages = loadAllPages(MixedPageNode(source), "ali", false)!!
            assertEquals("pages (hideTotal=$hideTotal)", 30, pages.size)
            assertEquals("p0", pages.first().id)
            assertEquals("p248", pages.last().id)
            val photos = loadAllPhotos(MixedPhotoNode(source), "ali", false)!!
            assertEquals("photos (hideTotal=$hideTotal)", 220, photos.size)
            assertEquals("f1", photos.first().id)
            assertEquals("f249", photos.last().id)
        }
    }

    @Test fun duplicateKeysFromTheNodeAreKeptOnce() {
        val rows = listOf(Raw(photo = photo("f1")), Raw(photo = photo("f1")), Raw(page = page("p1")),
            Raw(page = page("p1")), Raw(photo = photo("f2")))
        assertEquals(listOf("f1", "f2"), loadAllPhotos(MixedPhotoNode(Source(rows)), "ali", false)!!.map { it.id })
        assertEquals(listOf("p1"), loadAllPages(MixedPageNode(Source(rows)), "ali", false)!!.map { it.id })
    }

    @Test fun failedPageReturnsNullAndShortLastBatchStops() {
        var calls = 0
        val failing = loadChatItemPages<PhotoItem>({ _, _ -> calls++; if (calls == 2) null else ChatItemBatch(emptyList(), 100, 250) },
            { it.id })
        assertEquals(null, failing)
        // Total unknown: a short raw batch is the last one.
        val short = Source((0 until 7).map { Raw(photo = photo("f$it")) }, hideTotal = true)
        assertEquals(7, loadAllPhotos(MixedPhotoNode(short), "ali", false)!!.size)
    }
}
