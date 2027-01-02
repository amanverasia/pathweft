package org.estudely.pathweft

/**
 * One `item_list` answer after filtering: [items] are the wanted kind (photos or pages), [rawRows] every row
 * the node returned in this batch (photos, pages, voice notes and so on), [total] all rows the chat holds or
 * -1 when the node did not say.
 */
internal data class ChatItemBatch<T>(val items: List<T>, val rawRows: Int, val total: Int = -1)

/**
 * Reads every page of one chat's items. `start` moves on by the RAW rows the node returned, never by the
 * kept [ChatItemBatch.items] size: a batch of 100 photos holds zero pages and older pages still follow,
 * and a batch of pages holds zero photos. Stops at [total] when known, after a short raw batch when the
 * total is unknown, and at [maxPages]. Rows with the same [key] are kept once (newest first wins).
 * Null when the node refused or failed a page.
 */
internal fun <T> loadChatItemPages(
    fetch: (start: Int, limit: Int) -> ChatItemBatch<T>?,
    key: (T) -> String,
    limit: Int = 100,
    maxPages: Int = 20,
): List<T>? {
    val out = LinkedHashMap<String, T>()
    var start = 0
    var page = 0
    while (page++ < maxPages) {
        val batch = fetch(start, limit) ?: return null
        for (item in batch.items) out.putIfAbsent(key(item), item)
        val raw = batch.rawRows.coerceAtLeast(0)
        if (raw == 0) break
        start += raw
        if (batch.total >= 0) {
            if (start >= batch.total) break
        } else if (raw < limit) break
    }
    return out.values.toList()
}

/** Every item row of one chat that is a photo (newest first, duplicate ids once). */
internal fun loadAllPhotos(node: PhotoNode, peerId: String, group: Boolean): List<PhotoItem>? =
    loadChatItemPages({ start, limit -> node.photoBatch(peerId, group, start, limit) }, { it.id })

/** Every item row of one chat that is a page (newest first, duplicate keys once). */
internal fun loadAllPages(node: PageNode, peerId: String, group: Boolean): List<PageItem>? =
    loadChatItemPages({ start, limit -> node.pageBatch(peerId, group, start, limit) }, { it.key }, maxPages = 10)
