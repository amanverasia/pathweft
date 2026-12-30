package org.estudely.pathweft

import android.app.Activity
import android.content.Intent
import android.net.Uri
import android.os.Bundle
import android.view.GestureDetector
import android.view.MotionEvent
import android.widget.Button
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import android.widget.Toast

/*
 * One photo fitted to the screen (design section 7): double tap for twice the size, then Save to gallery, Delete
 * (this phone only; asks first) and Close. The bytes come from the node through PhotoNodeHolder; until the node
 * contract lands that holder serves the fake, so an unknown id shows "Photo cannot be shown."
 * The bitmap is decoded and sampled off the main thread; at twice the size it is decoded again for the screen
 * width times two, never held at full decoded size on the main thread.
 */
class PhotoFullActivity : Activity() {
    companion object {
        const val EXTRA_ITEM = "photo_item"
        const val EXTRA_NAME = "photo_name"
        const val EXTRA_MINE = "photo_mine"
        private const val REQUEST_CREATE = 0x5069
    }

    private lateinit var look: Look
    private lateinit var image: ImageView
    private lateinit var status: TextView
    private var itemId: String = ""
    private var zoomed = false
    private var fullBytes: ByteArray? = null
    private var generation = 0
    private val zoomMatrix = android.graphics.Matrix()
    private var bitmapWidth = 0
    private var bitmapHeight = 0
    private var panX = 0f
    private var panY = 0f
    private var lastTouchX = 0f
    private var lastTouchY = 0f

    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        NodeController.initialize(this)
        itemId = intent.getStringExtra(EXTRA_ITEM).orEmpty()
        look = Look(this)
        image = ImageView(this).apply {
            id = R.id.photo_full_image
            scaleType = ImageView.ScaleType.MATRIX
            setBackgroundColor(look.tint)
            contentDescription = getString(R.string.photo_cannot_show)
        }
        // TalkBack gets a named Zoom action for the same double-tap (point 10).
        image.accessibilityDelegate = object : android.view.View.AccessibilityDelegate() {
            override fun onInitializeAccessibilityNodeInfo(
                host: android.view.View, info: android.view.accessibility.AccessibilityNodeInfo,
            ) {
                super.onInitializeAccessibilityNodeInfo(host, info)
                info.addAction(android.view.accessibility.AccessibilityNodeInfo.AccessibilityAction(
                    android.view.accessibility.AccessibilityNodeInfo.ACTION_CLICK, getString(R.string.photo_zoom)))
            }
            override fun performAccessibilityAction(host: android.view.View, action: Int, arguments: Bundle?): Boolean =
                if (action == android.view.accessibility.AccessibilityNodeInfo.ACTION_CLICK) {
                    toggleZoom(); true
                } else super.performAccessibilityAction(host, action, arguments)
        }
        val detector = GestureDetector(this, object : GestureDetector.SimpleOnGestureListener() {
            override fun onDoubleTap(event: MotionEvent): Boolean {
                toggleZoom()
                return true
            }
        })
        image.setOnTouchListener { _, event ->
            val handled = detector.onTouchEvent(event)
            if (zoomed) when (event.actionMasked) {
                MotionEvent.ACTION_DOWN -> { lastTouchX = event.x; lastTouchY = event.y }
                MotionEvent.ACTION_MOVE -> {
                    panX += event.x - lastTouchX; panY += event.y - lastTouchY
                    lastTouchX = event.x; lastTouchY = event.y
                    applyZoomMatrix()
                }
            }
            handled || zoomed
        }
        status = look.label(14f, look.soft).apply {
            id = R.id.photo_full_status
            setPadding(0, look.px(8f), 0, 0)
        }
        val buttons = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            setPadding(look.px(12f), look.px(10f), look.px(12f), look.px(10f))
        }
        fun barButton(labelRes: Int, id: Int, action: () -> Unit) = Button(this).apply {
            this.id = id
            setText(labelRes)
            isAllCaps = false
            minimumHeight = look.px(48f) // all three stretch to the tallest (point 14)
            setOnClickListener { action() }
        }
        val save = barButton(R.string.photo_save_to_gallery, R.id.photo_save) { save() }
        val delete = barButton(R.string.photo_delete, R.id.photo_delete_button) {
            if (itemId.isEmpty()) return@barButton
            PhotoFlow.confirmDelete(this, PhotoNodeHolder.node(), itemId) { ok ->
                if (ok) finish() else Toast.makeText(this, R.string.photo_could_not_delete, Toast.LENGTH_LONG).show()
            }
        }
        val close = barButton(R.string.photo_close, R.id.photo_close_button) { finish() }
        // Buttons wrap onto two lines at 200% text instead of leaving the screen (section 7).
        val fill = LinearLayout.LayoutParams.MATCH_PARENT
        val firstRow = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL }
        firstRow.addView(save, LinearLayout.LayoutParams(0, fill, 1f))
        firstRow.addView(delete, LinearLayout.LayoutParams(0, fill, 1f).apply { marginStart = look.px(8f) })
        buttons.addView(firstRow, LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f))
        buttons.addView(close, LinearLayout.LayoutParams(0, fill, 1f).apply { marginStart = look.px(8f) })
        val column = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(look.ground)
            val pictureArea = LinearLayout(this@PhotoFullActivity).apply {
                orientation = LinearLayout.VERTICAL
                setPadding(look.px(12f), look.px(12f), look.px(12f), look.px(4f))
                addView(image, LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, 0, 1f))
                addView(status)
            }
            addView(pictureArea, LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, 0, 1f))
            addView(buttons)
        }
        setScreen(column)
        // Rotation (handled by configChanges, so zoom survives it): the matrix is refitted to the new size.
        image.addOnLayoutChangeListener { _, _, _, _, _, _, _, _, _ -> applyZoomMatrix() }
        load(false)
    }

    /** Double tap (or the TalkBack Zoom action): really twice the size, movable; a second tap returns. */
    private fun toggleZoom() {
        zoomed = !zoomed
        if (!zoomed) { panX = 0f; panY = 0f }
        if (bitmapWidth > 0) applyZoomMatrix() else load(zoomed)
    }

    private fun applyZoomMatrix() {
        val vw = image.width.toFloat(); val vh = image.height.toFloat()
        if (vw <= 0f || vh <= 0f || bitmapWidth <= 0) return
        val fit = minOf(vw / bitmapWidth, vh / bitmapHeight)
        val scale = if (zoomed) fit * 2f else fit
        val dw = bitmapWidth * scale; val dh = bitmapHeight * scale
        val baseX = (vw - dw) / 2f; val baseY = (vh - dh) / 2f
        val maxX = maxOf(0f, (dw - vw) / 2f); val maxY = maxOf(0f, (dh - vh) / 2f)
        // Pan keeps the doubled picture covering the area: at most the overflow each way.
        panX = panX.coerceIn(-maxX, maxX); panY = panY.coerceIn(-maxY, maxY)
        zoomMatrix.setScale(scale, scale)
        zoomMatrix.postTranslate(baseX + panX, baseY + panY)
        image.imageMatrix = zoomMatrix
    }

    private fun load(zoomedNow: Boolean) {
        val seq = ++generation
        val target = (resources.displayMetrics.widthPixels * if (zoomedNow) 2 else 1).coerceAtLeast(1)
        val node = PhotoNodeHolder.node()
        PhotoBitmaps.decodeUncached(decode = {
            val bytes = try { node.readPhotoBytes(itemId, thumbnail = false) } catch (_: Exception) { null }
            fullBytes = bytes
            bytes?.let { PhotoPrep.decodeReceived(it, target) }
        }) { bitmap ->
            if (seq != generation || isFinishing || isDestroyed) return@decodeUncached
            if (bitmap == null) {
                status.text = getString(R.string.photo_cannot_show)
                image.setImageBitmap(null)
                bitmapWidth = 0; bitmapHeight = 0
            } else {
                bitmapWidth = bitmap.width; bitmapHeight = bitmap.height
                image.setImageBitmap(bitmap)
                val name = intent.getStringExtra(EXTRA_NAME)
                image.contentDescription = name?.let {
                    if (intent.getBooleanExtra(EXTRA_MINE, false)) getString(R.string.photo_desc_to, it)
                    else getString(R.string.photo_desc_from, it)
                }
                status.text = ""
                image.post { applyZoomMatrix() }
            }
        }
    }

    private fun save() {
        val bytes = fullBytes
        if (bytes == null) {
            genSaveFromNode()
            return
        }
        // Only bytes that passed the received-image check may be written to the gallery (point 11).
        if (HostilePhoto.check(bytes) == null) {
            Toast.makeText(this, R.string.photo_could_not_save, Toast.LENGTH_LONG).show()
            return
        }
        if (!PhotoFlow.saveToGallery(this, bytes)) {
            try {
                startActivityForResult(PhotoFlow.createDocumentIntent(), REQUEST_CREATE)
            } catch (_: Exception) {
                Toast.makeText(this, R.string.photo_could_not_save, Toast.LENGTH_LONG).show()
            }
        }
    }

    private fun genSaveFromNode() {
        val node = PhotoNodeHolder.node()
        val seq = ++generation
        PhotoBitmaps.decodeUncached(decode = {
            val bytes = try { node.readPhotoBytes(itemId, thumbnail = false) } catch (_: Exception) { null }
            fullBytes = bytes
            bytes?.let { PhotoPrep.decodeReceived(it, 64) }
        }) { bitmap ->
            if (seq == generation && bitmap != null) save()
            else if (seq == generation) Toast.makeText(this, R.string.photo_could_not_save, Toast.LENGTH_LONG).show()
        }
    }

    override fun onActivityResult(code: Int, resultCode: Int, data: Intent?) {
        @Suppress("DEPRECATION") super.onActivityResult(code, resultCode, data)
        if (code != REQUEST_CREATE || resultCode != RESULT_OK) return
        val uri: Uri = data?.data ?: return
        val bytes = fullBytes ?: run {
            // The bytes were lost (the activity was recreated while the picker was open): read them again
            // instead of silently dropping the save (small point, Android 8-9 route).
            val node = PhotoNodeHolder.node()
            Thread {
                val fresh = try { node.readPhotoBytes(itemId, thumbnail = false) } catch (_: Exception) { null }
                fullBytes = fresh
                if (fresh != null && HostilePhoto.check(fresh) != null) writeSaved(uri, fresh)
                else runOnUiThread {
                    if (!isFinishing && !isDestroyed) Toast.makeText(this, R.string.photo_could_not_save, Toast.LENGTH_LONG).show()
                }
            }.start()
            return
        }
        if (HostilePhoto.check(bytes) == null) {
            Toast.makeText(this, R.string.photo_could_not_save, Toast.LENGTH_LONG).show()
            return
        }
        writeSaved(uri, bytes)
    }

    private fun writeSaved(uri: Uri, bytes: ByteArray) {
        Thread {
            val saved = PhotoFlow.saveTo(this, uri, bytes)
            runOnUiThread {
                if (!isFinishing && !isDestroyed) Toast.makeText(
                    this,
                    if (saved) getString(R.string.photo_saved_to_gallery) else getString(R.string.photo_could_not_save),
                    Toast.LENGTH_LONG,
                ).show()
            }
        }.start()
    }

    override fun onDestroy() {
        generation++
        super.onDestroy()
    }
}

/**
 * Which node the photo screens talk to. The bridge until the contract lands, then the same bridge with the
 * contract's operation names. Tests and the on-screen preview swap in a [FakePhotoNode] through [useForTest].
 */
internal object PhotoNodeHolder {
    @Volatile private var current: PhotoNode = PhotoNodeBridge

    fun node(): PhotoNode = current

    fun useForTest(node: PhotoNode) {
        current = node
    }

    fun reset() {
        current = PhotoNodeBridge
    }
}
