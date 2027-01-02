@file:android.annotation.SuppressLint("ViewConstructor")

package org.estudely.pathweft

import android.content.Context
import android.content.res.ColorStateList
import android.graphics.Bitmap
import android.graphics.drawable.ColorDrawable
import android.graphics.drawable.RippleDrawable
import android.os.Handler
import android.os.Looper
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.widget.Button
import android.widget.FrameLayout
import android.widget.ImageView
import android.widget.LinearLayout
import java.time.ZoneId
import java.util.Locale
import java.util.concurrent.Executors

/*
 * The drawing of one photo (design section 7, step P6): the thumbnail at the width of a text bubble, the full photo
 * once complete, one status line under it, and a tap that opens the full screen. Bitmaps are decoded on a background
 * thread (never the main thread), cached by item id and version, and every decode failure — including
 * OutOfMemoryError, caught in PhotoPrep.decodeReceived — shows "Photo cannot be shown." The photo itself has no
 * TalkBack description; the bubble speaks the line from PhotoModel.talkBackDescription.
 */

internal class PhotoBubbleRow(
    context: Context,
    private val look: Look,
    private val colors: ChatColors,
    private val node: PhotoNode,
    private val onOpen: (PhotoItem) -> Unit,
    private val onRetry: (PhotoItem) -> Unit,
    private val copy: (String) -> Unit = {},
) : ViewGroup(context), ChatRowView {
    private val bubble = LinearLayout(context)
    private val author = look.label(13.5f, look.soft, look.semibold)
    /** The picture's place: a fixed height, so that holding and releasing the picture moves nothing. */
    private val box = FrameLayout(context)
    private val image = ImageView(context)
    private val placeholder = look.label(15f, look.soft)
    private val caption = look.label(14.5f, look.ink)
    private val status = look.label(13.5f, look.soft)
    private var menu: android.widget.PopupWindow? = null
    private val members = look.label(13.5f, look.soft)
    private val retryButton = Button(context)
    private var shown: ChatItem.Photo? = null
    private var loadGeneration = 0
    private var loadKey: String? = null
    /** Inside a chat list ([windowed]) the list says when this row is near the screen; alone, it always holds. */
    private var windowed = false
    private var held = true
    /** The picture whose bytes the file check refused; it is not tried again. */
    private var failedKey: String? = null
    /** Failed loads of [loadKey] for any other reason; each is tried again after a longer pause. */
    private var failures = 0
    private val retry = Runnable { if (held) shown?.let { showPicture(it) } }

    init {
        id = R.id.photo_bubble
        bubble.orientation = LinearLayout.VERTICAL
        bubble.setPadding(look.px(10f), look.px(10f), look.px(10f), look.px(8f))
        image.id = R.id.photo_image
        image.scaleType = ImageView.ScaleType.FIT_CENTER
        image.adjustViewBounds = true
        image.setBackgroundColor(look.tint)
        placeholder.gravity = Gravity.CENTER
        placeholder.setPadding(0, look.px(8f), 0, 0)
        caption.id = R.id.photo_caption
        caption.setPadding(0, look.px(6f), 0, 0)
        caption.setLineSpacing(0f, 1.05f)
        caption.visibility = GONE
        status.id = R.id.photo_status
        status.setPadding(0, look.px(6f), 0, 0)
        status.setLineSpacing(0f, 1.05f)
        members.setPadding(0, look.px(2f), 0, 0)
        retryButton.id = R.id.photo_retry_button
        retryButton.setText(R.string.photo_retry)
        retryButton.isAllCaps = false
        retryButton.minimumHeight = look.px(48f)
        retryButton.setOnClickListener { shown?.let { onRetry(it.photo) } }
        bubble.addView(author, LayoutParams(WRAP_CONTENT, WRAP_CONTENT))
        box.addView(image, FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT))
        box.addView(placeholder, FrameLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT, Gravity.CENTER))
        bubble.addView(box, LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        bubble.addView(caption, LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        bubble.addView(status, LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        bubble.addView(members, LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        bubble.addView(retryButton, LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { topMargin = look.px(4f) })
        addView(bubble)
        bubble.isFocusable = true
        bubble.setOnClickListener { shown?.photo?.takeIf { it.complete }?.let(onOpen) }
        // Holding the photo copies its caption (E-139).
        bubble.setOnLongClickListener {
            val item = shown?.photo ?: return@setOnLongClickListener false
            val text = PhotoModel.copyCaption(item) ?: return@setOnLongClickListener false
            menu?.dismiss()
            menu = showChatMenu(
                bubble, look,
                listOf(Triple(R.id.chat_copy, R.string.chat_screen_copy) { copy(text) }),
                if (item.mine) Gravity.END else Gravity.START,
            )
            true
        }
    }

    override fun accepts(item: ChatItem) = item is ChatItem.Photo

    /** From now on the list says when to hold the picture ([setHeld]); until it does, none is loaded. */
    fun windowed() {
        windowed = true
        held = false
    }

    /**
     * A row holds its picture only near the screen: rows stay attached in the chat list, so nothing else would free
     * them. Released, the picture goes and its load is cancelled; the box keeps its size.
     */
    fun setHeld(near: Boolean) {
        if (held == near) return
        held = near
        if (near) shown?.let { showPicture(it) } else release()
    }

    private fun release() {
        loadKey?.let { PhotoBitmaps.cancel(it, loadGeneration) }
        ++loadGeneration // a picture already on its way to this row is dropped
        removeCallbacks(retry)
        image.setImageBitmap(null)
        // Why there is no picture stays said.
        if (shown?.let { keyOf(it.photo) } != failedKey) placeholder.visibility = GONE
    }

    /** The id of a received photo at least half on screen (for the unread mark), or null. */
    fun readCandidate(): String? {
        val item = shown?.photo ?: return null
        if (item.mine || item.status != PhotoStatus.RECEIVED || !isShown) return null
        val visible = android.graphics.Rect()
        if (!bubble.getLocalVisibleRect(visible)) return null
        return item.id.takeIf { visible.height() * 2 >= minOf(bubble.height, height) }
    }

    override fun bind(item: ChatItem) {
        val photo = item as ChatItem.Photo
        val before = shown
        shown = photo
        if (before?.mine != photo.mine || before?.complete != photo.complete) {
            val fill = if (photo.mine) colors.mine else colors.theirs
            val rounded = android.graphics.drawable.GradientDrawable().apply {
                cornerRadius = look.dp(14f); setColor(fill)
            }
            bubble.background = if (photo.complete)
                RippleDrawable(ColorStateList.valueOf((look.ink and 0x00FFFFFF) or 0x22000000), rounded, ColorDrawable(0xFFFFFFFF.toInt()))
            else rounded
            requestLayout()
        }
        if (photo.author.isNullOrEmpty()) author.visibility = GONE else {
            author.visibility = VISIBLE
            if (author.text.toString() != photo.author) author.text = photo.author
        }
        val texts = ResourcePhotoTexts(resources)
        val times = ChatTimes(ZoneId.systemDefault(), Locale.getDefault(), android.text.format.DateFormat.is24HourFormat(context))
        val captionText = if (photo.photo.kind == "voice") "" else photo.photo.caption
        if (captionText.isEmpty()) caption.visibility = GONE else {
            caption.visibility = VISIBLE
            if (caption.text.toString() != captionText) caption.text = captionText
        }
        bubble.isLongClickable = PhotoModel.copyCaption(photo.photo) != null
        val line = PhotoModel.bubbleLine(photo.photo, texts, times, System.currentTimeMillis(), ResourceChatTexts(resources))
        if (status.text.toString() != line) status.text = line
        status.visibility = VISIBLE
        val memberText = photo.photo.members.joinToString("\n") { PhotoModel.memberLine(it, texts, photo.photo.internetOn, photo.photo.kind) }
        if (memberText.isEmpty()) members.visibility = GONE else {
            members.visibility = VISIBLE
            if (members.text.toString() != memberText) members.text = memberText
        }
        retryButton.visibility = if (PhotoModel.canRetry(photo.photo)) VISIBLE else GONE
        bubble.isClickable = photo.complete
        val heard = PhotoModel.talkBackDescription(photo.photo, texts)
        bubble.contentDescription = heard
        // Progress announcements at most every 25% per photo (section 7, by item).
        if ((photo.photo.status == PhotoStatus.SENDING || photo.photo.status == PhotoStatus.RECEIVING) &&
            PhotoAnnouncerShared.step(photo.photo.id, photo.photo.clampedPercent) != null) {
            announceForAccessibility(heard)
        }
        release()
        prepareBox(photo)
        if (held) showPicture(photo)
    }

    private fun boxWidth(): Int {
        val share = if (resources.configuration.fontScale >= 1.3f) 0.9f else 0.8f
        return (resources.displayMetrics.widthPixels * share).toInt() - look.px(20f)
    }

    private fun keyOf(item: PhotoItem) = "${item.id}:${item.bytesVersion}:${item.complete}"

    /** The bubble keeps its final size from the row's width and height before the picture is there (point 12). */
    private fun prepareBox(photo: ChatItem.Photo) {
        val item = photo.photo
        val screenLimit = (resources.displayMetrics.heightPixels * 0.7f).toInt()
        val boxHeight = if (item.width > 0 && item.height > 0)
            (boxWidth().toDouble() * item.height / item.width).toInt().coerceIn(look.px(96f), minOf(look.px(420f), screenLimit))
        else minOf(look.px(160f), screenLimit)
        val failedIncoming = !item.mine && item.status in setOf(
            PhotoStatus.FAILED_RECEIVE, PhotoStatus.FAILED_ASK_AGAIN, PhotoStatus.FAILED_SPACE_FULL)
        // Point 9: failed incoming rows show only their line, no picture place.
        box.visibility = if (failedIncoming) GONE else VISIBLE
        image.visibility = VISIBLE
        box.layoutParams = LinearLayout.LayoutParams(MATCH_PARENT, boxHeight)
        if (failedKey == keyOf(item)) showCannotShow()
    }

    /** The words stand in the box, which keeps its size. */
    private fun showCannotShow() {
        placeholder.text = context.getString(R.string.photo_cannot_show)
        placeholder.visibility = VISIBLE
    }

    private fun showPicture(photo: ChatItem.Photo) {
        val item = photo.photo
        val key = keyOf(item)
        // A waiting row for a new item supersedes the old load: it is cancelled before it decodes (point 6).
        loadKey?.let { PhotoBitmaps.cancel(it, loadGeneration) }
        val generation = ++loadGeneration
        removeCallbacks(retry)
        if (loadKey != key) failures = 0
        loadKey = key
        if (failedKey == key) { showCannotShow(); return }
        // Point 9: load nothing before the thumbnail is ready.
        if (box.visibility == GONE || !item.thumbnailReady) return
        PhotoBitmaps.cached(key)?.let { bitmap ->
            placeholder.visibility = GONE
            image.setImageBitmap(bitmap)
            return
        }
        if (failures < QUIET_TRIES) placeholder.text = context.getString(R.string.photo_loading)
        else placeholder.text = context.getString(R.string.photo_cannot_show)
        placeholder.visibility = VISIBLE
        var refused = false // written on the decode thread before the answer is posted
        // Decode to the box, in RGB_565 like a thumbnail: a bubble never needs (or holds) a full-size ARGB copy.
        val width = boxWidth().coerceAtLeast(1)
        PhotoBitmaps.decode(key, generation, decode = {
            try {
                node.readPhotoBytes(item.id, thumbnail = !item.complete)?.let {
                    refused = HostilePhoto.check(it) == null
                    PhotoPrep.decodeReceived(it, width, thumbnail = true)
                }
            } catch (_: OutOfMemoryError) {
                null
            }
        }) { bitmap ->
            if (generation != loadGeneration) return@decode
            if (bitmap == null) {
                if (refused) {
                    failedKey = key
                    showCannotShow()
                } else {
                    // The node did not answer in time, or memory ran out: the picture may well be good.
                    if (++failures >= QUIET_TRIES) showCannotShow()
                    postDelayed(retry, minOf(FIRST_PAUSE_MS shl minOf(failures - 1, 5), LONGEST_PAUSE_MS))
                }
            } else {
                failures = 0
                placeholder.visibility = GONE
                image.setImageBitmap(bitmap)
            }
        }
    }

    private companion object {
        const val QUIET_TRIES = 3
        const val FIRST_PAUSE_MS = 2_000L
        const val LONGEST_PAUSE_MS = 60_000L
    }

    override fun onAttachedToWindow() {
        super.onAttachedToWindow()
        if (!windowed) setHeld(true)
    }

    override fun onDetachedFromWindow() {
        menu?.dismiss()
        menu = null
        // A row that left the screen for good, or is being moved: it holds no picture until it is near the screen again.
        setHeld(false)
        super.onDetachedFromWindow()
    }

    override fun onMeasure(widthSpec: Int, heightSpec: Int) {
        val width = MeasureSpec.getSize(widthSpec)
        val share = if (resources.configuration.fontScale >= 1.3f) 0.9f else 0.8f
        // The bubble takes the text bubble's share of the width exactly (section 7: "at the width of a text
        // bubble"), so the status line wraps inside it instead of shrinking it to the narrowest line.
        val bubbleWidth = (width * share).toInt().coerceAtLeast(look.px(120f))
        bubble.measure(
            MeasureSpec.makeMeasureSpec(bubbleWidth, MeasureSpec.EXACTLY),
            MeasureSpec.makeMeasureSpec(0, MeasureSpec.UNSPECIFIED),
        )
        setMeasuredDimension(width, bubble.measuredHeight)
    }

    override fun onLayout(changed: Boolean, left: Int, top: Int, right: Int, bottom: Int) {
        val atEnd = (shown?.mine == true) != (layoutDirection == LAYOUT_DIRECTION_RTL)
        val x = if (atEnd) right - left - bubble.measuredWidth else 0
        bubble.layout(x, 0, x + bubble.measuredWidth, bubble.measuredHeight)
    }
}

/** The one announcer for every bubble: progress steps are per photo id across recycled rows (point 12). */
internal val PhotoAnnouncerShared = PhotoAnnouncer()

/** The "Add photo" button left of the text field (section 7). Hidden until the node says photos can be sent. */
internal object PhotoButtons {
    fun create(context: Context, look: Look): ImageView = ImageView(context).apply {
        id = R.id.photo_add_button
        setImageResource(R.drawable.ic_plus)
        imageTintList = ColorStateList.valueOf(look.ink)
        scaleType = ImageView.ScaleType.CENTER
        background = look.press(null)
        contentDescription = context.getString(R.string.pages_add_media)
        isClickable = true
        isFocusable = true
        speaksAsButton()
        visibility = View.GONE
    }

    fun show(button: View, visible: Boolean) {
        button.visibility = if (visible) View.VISIBLE else View.GONE
    }
}

/**
 * Off-main-thread decoding with a byte-measured cache (point 6): at most about an eighth of the heap, weighted by
 * each bitmap's allocation. One worker; one load per key at a time (later asks join it); a load whose waiters have
 * all gone ([cancel]) never decodes. Evicted bitmaps only lose their cache reference — a row may still draw one,
 * and recycling it crashes the draw. Full-screen, zoom, preview and save pictures use [decodeUncached] and are
 * never cached. A failed decode (null) is not cached.
 */
internal object PhotoBitmaps {
    private val worker = Executors.newSingleThreadExecutor { task ->
        Thread(task, "photo-decode").apply { isDaemon = true }
    }
    private val main = Handler(Looper.getMainLooper())
    // About an eighth of the heap, and never more than 24 MiB: with the on-screen bubbles that keeps the
    // held bitmaps of a 100-photo chat near 40 MB instead of hundreds (review point 5).
    private val capacityBytes: Long =
        minOf(Runtime.getRuntime().maxMemory() / 8, 24L * 1024 * 1024).coerceAtLeast(4L * 1024 * 1024)
    private val lock = Any()
    private val cache = LinkedHashMap<String, Bitmap>(16, 0.75f, true)
    private var cacheBytes = 0L
    private val inFlight = mutableMapOf<String, MutableList<Pair<Any, (Bitmap?) -> Unit>>>()

    private fun weight(bitmap: Bitmap): Long =
        runCatching { bitmap.allocationByteCount.toLong() }.getOrElse { (bitmap.width * bitmap.height * 4).toLong() }

    fun cached(key: String): Bitmap? = synchronized(lock) { cache[key] }

    /** Total bytes in the cache now (tests). */
    fun cachedBytes(): Long = synchronized(lock) { cacheBytes }

    fun cacheCapacityBytes(): Long = capacityBytes

    private fun storeLocked(key: String, bitmap: Bitmap) {
        cache.remove(key)?.let { cacheBytes -= weight(it) }
        val weight = weight(bitmap)
        if (weight > capacityBytes) return
        while (cacheBytes + weight > capacityBytes && cache.isNotEmpty()) {
            val eldest = cache.entries.first()
            cache.remove(eldest.key)
            cacheBytes -= weight(eldest.value)
        }
        cache[key] = bitmap
        cacheBytes += weight
    }

    /** Drop one photo's pictures (its keys start with its id), and cancel its waiting loads. */
    fun evict(itemId: String) {
        synchronized(lock) {
            val keys = cache.keys.filter { it == itemId || it.startsWith("$itemId:") }
            for (key in keys) cache.remove(key)?.let { cacheBytes -= weight(it) }
            for (key in inFlight.keys.filter { it == itemId || it.startsWith("$itemId:") }) inFlight.remove(key)
        }
    }

    fun evictAll() {
        synchronized(lock) {
            cache.clear()
            cacheBytes = 0
            inFlight.clear()
        }
    }

    /** Cancel the waiting load for [key] made with [tag]; a decode already running still finishes but delivers to nobody. */
    fun cancel(key: String, tag: Any) {
        synchronized(lock) {
            inFlight[key]?.removeAll { it.first == tag }
            if (inFlight[key]?.isEmpty() == true) inFlight.remove(key)
        }
    }

    /** Whether a load for [key] is still waiting (tests). */
    fun waiting(key: String): Boolean = synchronized(lock) { inFlight[key]?.isNotEmpty() == true }

    /**
     * Cached decode: joins the one load per key. [tag] identifies the waiter for [cancel]; [deliver] runs on the
     * main thread with the bitmap or null.
     */
    fun decode(key: String, tag: Any, decode: () -> Bitmap?, deliver: (Bitmap?) -> Unit = {}): Boolean {
        var start = false
        synchronized(lock) {
            cache[key]?.let { hit ->
                main.post { deliver(hit) }
                return true
            }
            val list = inFlight.getOrPut(key) { mutableListOf() }
            list += tag to deliver
            start = list.size == 1
        }
        if (!start) return true
        return try {
            worker.execute { runLoad(key, decode) }
            true
        } catch (_: Exception) {
            synchronized(lock) { inFlight.remove(key) }
            main.post { deliver(null) }
            false
        }
    }

    private fun runLoad(key: String, decode: () -> Bitmap?) {
        val stillWaiting = synchronized(lock) { inFlight[key]?.isNotEmpty() == true }
        if (!stillWaiting) return // every waiter was cancelled while queued: decode nothing
        val bitmap = runDecode(decode)
        val waiters: List<Pair<Any, (Bitmap?) -> Unit>>
        synchronized(lock) {
            if (bitmap != null) storeLocked(key, bitmap)
            waiters = inFlight.remove(key).orEmpty()
        }
        for ((_, deliver) in waiters) main.post { deliver(bitmap) }
    }

    /** Uncached decode for full screen, zoom, preview and save: one worker task, never stored. */
    fun decodeUncached(decode: () -> Bitmap?, deliver: (Bitmap?) -> Unit = {}): Boolean {
        return try {
            worker.execute {
                val bitmap = runDecode(decode)
                main.post { deliver(bitmap) }
            }
            true
        } catch (_: Exception) {
            main.post { deliver(null) }
            false
        }
    }

    private fun runDecode(decode: () -> Bitmap?): Bitmap? = try {
        decode()
    } catch (_: OutOfMemoryError) {
        null
    } catch (_: Exception) {
        null
    }

    /** For tests and previews: put an already-decoded bitmap in the cache under [key], within the byte budget. */
    fun put(key: String, bitmap: Bitmap) {
        synchronized(lock) { storeLocked(key, bitmap) }
    }
}
