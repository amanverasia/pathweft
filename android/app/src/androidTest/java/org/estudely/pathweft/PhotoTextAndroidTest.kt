package org.estudely.pathweft

import android.content.Context
import android.graphics.Bitmap
import android.graphics.Color
import android.graphics.Typeface
import android.os.SystemClock
import android.view.MotionEvent
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.File
import java.io.FileOutputStream

/** Real rendering of text (long lines, emoji, right-to-left) and the text pinch/drag gesture on the stage. */
class PhotoTextAndroidTest {
    private fun background(w: Int, h: Int): Bitmap =
        Bitmap.createBitmap(w, h, Bitmap.Config.ARGB_8888).apply { eraseColor(Color.rgb(40, 40, 40)) }

    private fun countInk(bitmap: Bitmap, x0: Int, y0: Int, x1: Int, y1: Int): Pair<Int, Int> {
        var ink = 0
        var coloured = 0
        for (y in y0.coerceAtLeast(0) until y1.coerceAtMost(bitmap.height)) {
            for (x in x0.coerceAtLeast(0) until x1.coerceAtMost(bitmap.width)) {
                val p = bitmap.getPixel(x, y)
                val r = Color.red(p); val g = Color.green(p); val b = Color.blue(p)
                if (maxOf(r, g, b) > 70) ink++
                if (maxOf(r, g, b) - minOf(r, g, b) > 50 && maxOf(r, g, b) > 110) coloured++
            }
        }
        return ink to coloured
    }

    @Test fun textRendererDrawsLongEmojiAndRightToLeftLines() {
        val source = background(480, 320)
        val renderer = PhotoOpRenderer(Typeface.DEFAULT)
        // Emoji alone: real colour glyphs come from the system fallback font.
        val emojiState = PhotoEditState(
            ops = listOf(PhotoOp.Text("😀👍", PhotoPoint(240.0, 80.0), PhotoInk.WHITE, 56.0)),
        )
        val emoji = PhotoRender.render(source, emojiState, 1.0, renderer)!!
        val (emojiInk, emojiColoured) = countInk(emoji, 0, 20, 480, 140)
        assertTrue("emoji drawn ink=$emojiInk", emojiInk > 400)
        assertTrue("emoji colour glyphs=$emojiColoured", emojiColoured > 100)
        emoji.recycle()

        // Right-to-left (Arabic and Hebrew) and a long line shrunk to fit across the picture.
        val line = "A very long line of text that must fit across the picture 1234567890 مرحبا שלום 😀"
        val baseSize = 22.0
        val rawWidth = renderer.measureWidth(line, baseSize)
        val size = if (rawWidth > 480f * 0.92) baseSize * 480.0 * 0.92 / rawWidth else baseSize
        val state = PhotoEditState(
            ops = listOf(
                PhotoOp.Text("مرحبا بالعالم", PhotoPoint(240.0, 160.0), PhotoInk.WHITE, 40.0),
                PhotoOp.Text("שלום עולם", PhotoPoint(240.0, 220.0), PhotoInk.WHITE, 40.0),
                PhotoOp.Text(line, PhotoPoint(240.0, 280.0), PhotoInk.RED, size),
            ),
        )
        val rendered = PhotoRender.render(source, state, 1.0, renderer)!!
        val (rtlInk, _) = countInk(rendered, 0, 120, 480, 250)
        val (longInk, longColoured) = countInk(rendered, 0, 250, 480, 320)
        assertTrue("rtl ink=$rtlInk", rtlInk > 500)
        assertTrue("long ink=$longInk", longInk > 500)
        assertTrue("long has emoji colour=$longColoured", longColoured > 5)
        assertTrue("long fits width", renderer.measureWidth(line, size) <= 480.0 * 0.96)

        // Save a copy for visual inspection from the host.
        val context = InstrumentationRegistry.getInstrumentation().targetContext
        val dir = context.getExternalFilesDir(null) ?: context.filesDir
        FileOutputStream(File(dir, "text-check.png")).use { rendered.compress(Bitmap.CompressFormat.PNG, 100, it) }
        rendered.recycle()
        source.recycle()
    }

    private fun pointer(id: Int): MotionEvent.PointerProperties = MotionEvent.PointerProperties().apply {
        this.id = id
        toolType = MotionEvent.TOOL_TYPE_FINGER
    }

    private fun coord(x: Float, y: Float): MotionEvent.PointerCoords = MotionEvent.PointerCoords().apply {
        this.x = x; this.y = y; pressure = 1f; size = 1f
    }

    private fun event(
        down: Long, action: Int, ids: IntArray, xs: FloatArray, ys: FloatArray,
    ): MotionEvent {
        val props = Array(ids.size) { pointer(ids[it]) }
        val coords = Array(ids.size) { coord(xs[it], ys[it]) }
        return MotionEvent.obtain(down, SystemClock.uptimeMillis(), action, ids.size, props, coords, 0, 0, 1f, 1f, 0, 0, 0, 0)
    }

    @Test fun pinchChangesTextSizeAndDragKeepsItInsideThePicture() {
        val context: Context = InstrumentationRegistry.getInstrumentation().targetContext
        val bitmap = background(480, 320)
        val view = PhotoStageView(context)
        view.bitmap = bitmap
        view.photoW = 480.0; view.photoH = 320.0
        view.sourceW = 480; view.sourceH = 320
        view.opRenderer = PhotoOpRenderer(Typeface.DEFAULT)
        val text = PhotoOp.Text("Hello", PhotoPoint(240.0, 160.0), PhotoInk.WHITE, 40.0)
        view.ops = listOf(text)
        view.selectedText = 0
        view.tool = PhotoTool.TEXT
        view.measure(
            android.view.View.MeasureSpec.makeMeasureSpec(1080, android.view.View.MeasureSpec.EXACTLY),
            android.view.View.MeasureSpec.makeMeasureSpec(1600, android.view.View.MeasureSpec.EXACTLY),
        )
        view.layout(0, 0, 1080, 1600)
        val committed = mutableListOf<PhotoOp.Text>()
        view.onTextCommitted = { committed += it }
        val down = SystemClock.uptimeMillis()
        // At 480x320 in a 1080x1600 view the photo is 1080x720 centred at y=800, so (540,800) is the middle.
        view.dispatchTouchEvent(event(down, MotionEvent.ACTION_DOWN, intArrayOf(0), floatArrayOf(460f), floatArrayOf(800f)))
        view.dispatchTouchEvent(event(down, MotionEvent.ACTION_POINTER_DOWN or (1 shl MotionEvent.ACTION_POINTER_INDEX_SHIFT),
            intArrayOf(0, 1), floatArrayOf(460f, 620f), floatArrayOf(800f, 800f)))
        view.dispatchTouchEvent(event(down, MotionEvent.ACTION_MOVE, intArrayOf(0, 1),
            floatArrayOf(360f, 720f), floatArrayOf(800f, 800f)))
        view.dispatchTouchEvent(event(down, MotionEvent.ACTION_POINTER_UP or (1 shl MotionEvent.ACTION_POINTER_INDEX_SHIFT),
            intArrayOf(0, 1), floatArrayOf(360f, 720f), floatArrayOf(800f, 800f)))
        view.dispatchTouchEvent(event(down, MotionEvent.ACTION_UP, intArrayOf(0), floatArrayOf(360f), floatArrayOf(800f)))
        assertEquals("pinch commits once", 1, committed.size)
        assertTrue("pinch grows size ${committed[0].size}", committed[0].size > text.size * 1.2)

        // Drag far left: the whole text box is kept inside the picture.
        val second = committed[0]
        val down2 = SystemClock.uptimeMillis()
        view.dispatchTouchEvent(event(down2, MotionEvent.ACTION_DOWN, intArrayOf(0), floatArrayOf(540f), floatArrayOf(800f)))
        view.dispatchTouchEvent(event(down2, MotionEvent.ACTION_MOVE, intArrayOf(0), floatArrayOf(-900f), floatArrayOf(-900f)))
        view.dispatchTouchEvent(event(down2, MotionEvent.ACTION_UP, intArrayOf(0), floatArrayOf(-900f), floatArrayOf(-900f)))
        assertEquals("drag commits once", 2, committed.size)
        val dragged = committed[1]
        val renderer = PhotoOpRenderer(Typeface.DEFAULT)
        val halfW = renderer.measureWidth(dragged.text, dragged.size) / 2.0 + 2.0
        val halfH = renderer.lineHeight(dragged.size) / 2.0 + 2.0
        val clamped = PhotoGeometry.clampTextBox(dragged.at, halfW, halfH, 480, 320, PhotoTransform())
        assertEquals("anchor stays clamped", clamped.x, dragged.at.x, 1e-3)
        assertEquals("anchor stays clamped", clamped.y, dragged.at.y, 1e-3)
        assertTrue("moved left ${dragged.at.x} vs ${second.at.x}", dragged.at.x < second.at.x)
        assertTrue("still inside", dragged.at.x - halfW >= -1e-3 && dragged.at.x + halfW <= 480.0 + 1e-3)

        // Tapping another added text selects it for editing/deleting.
        view.ops = listOf(
            PhotoOp.Text("One", PhotoPoint(100.0, 100.0), PhotoInk.WHITE, 40.0),
            PhotoOp.Text("Two", PhotoPoint(380.0, 220.0), PhotoInk.WHITE, 40.0),
        )
        view.selectedText = 0
        var picked = -1
        view.onTextPicked = { picked = it }
        val down3 = SystemClock.uptimeMillis()
        // (380,220) in a 480x320 photo at scale 2.25 with top 440 is view (855,935).
        view.dispatchTouchEvent(event(down3, MotionEvent.ACTION_DOWN, intArrayOf(0), floatArrayOf(855f), floatArrayOf(935f)))
        assertEquals("tapping the second text selects it", 1, picked)
        picked = -1
        // Tapping empty space does not pick text.
        view.dispatchTouchEvent(event(down3 + 1, MotionEvent.ACTION_DOWN, intArrayOf(0), floatArrayOf(540f), floatArrayOf(500f)))
        assertEquals("empty space picks nothing", -1, picked)
        bitmap.recycle()
    }
}
