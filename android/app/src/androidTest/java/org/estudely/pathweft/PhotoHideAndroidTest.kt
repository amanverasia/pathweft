package org.estudely.pathweft

import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.Color
import android.graphics.Typeface
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import kotlin.math.max
import kotlin.math.min
import kotlin.math.sqrt

/**
 * The real Android rendering path for Hide: [PhotoRender.render] and [PhotoPrep.encodeBitmap], the same calls
 * PhotoSendSession makes for a sent photo. In both the sent JPEG and its thumbnail no pixel under a hidden area
 * (edge pixels included) may keep any original colour, with no transform and after every turn and a crop, with
 * the hide added before the crop and rotation; and the unhidden version must not survive in what is sent.
 */
class PhotoHideAndroidTest {
    private val sourceW = 320
    private val sourceH = 240

    /** Every source pixel is bright and clearly not black, so any surviving original pixel stands out. */
    private fun brightSource(): Bitmap {
        val bitmap = Bitmap.createBitmap(sourceW, sourceH, Bitmap.Config.ARGB_8888)
        val pixels = IntArray(sourceW * sourceH)
        for (y in 0 until sourceH) for (x in 0 until sourceW) {
            val r = 190 + (x * 50 / sourceW)
            val g = 120 + (y * 80 / sourceH)
            val b = 30 + ((x + y) % 60)
            pixels[y * sourceW + x] = Color.rgb(r, g, b)
        }
        bitmap.setPixels(pixels, 0, sourceW, 0, 0, sourceW, sourceH)
        return bitmap
    }

    private fun ops(): List<PhotoOp> = listOf(
        PhotoOp.HideBox(PhotoRect(80.3, 60.7, 170.2, 140.9)),
        PhotoOp.HidePaint(
            listOf(PhotoPoint(40.0, 205.0), PhotoPoint(120.0, 212.0), PhotoPoint(205.0, 190.0)),
            PhotoGeometry.hideBrushWidth(sourceW.toDouble(), sourceH.toDouble()),
        ),
        PhotoOp.HidePaint(listOf(PhotoPoint(250.0, 60.0)), 26.0),
    )

    private fun transformState(turns: Int, ops: List<PhotoOp>, crop: Boolean): PhotoEditState {
        // Operations exist before the crop and turns, then the photo is rotated and cropped.
        var state = PhotoEditState(PhotoTransform(), ops)
        repeat(turns) { state = PhotoGeometry.rotateClockwise(state, sourceW, sourceH) }
        if (crop) {
            val turnsNow = state.transform.normalizedTurns
            val bounds = PhotoGeometry.fullBounds(sourceW.toDouble(), sourceH.toDouble(), turnsNow)
            state = PhotoGeometry.withCrop(
                state, PhotoRect(bounds.left + 8.0, bounds.top + 8.0, bounds.right - 8.0, bounds.bottom - 8.0),
                sourceW, sourceH,
            )
        }
        return state
    }

    private fun hiddenPixels(
        state: PhotoEditState, decodedW: Int, decodedH: Int,
    ): List<Int> {
        val plan = PhotoRenderPlan.of(sourceW, sourceH, state, 1.0)
        val sx = decodedW / plan.outWidth.toDouble()
        val sy = decodedH / plan.outHeight.toDouble()
        val hit = mutableListOf<Int>()
        fun inBox(rect: PhotoRect, px: Double, py: Double): Boolean {
            val a = PhotoRenderPlan.mapPoint(plan, rect.left, rect.top)
            val b = PhotoRenderPlan.mapPoint(plan, rect.right, rect.top)
            val c = PhotoRenderPlan.mapPoint(plan, rect.right, rect.bottom)
            val d = PhotoRenderPlan.mapPoint(plan, rect.left, rect.bottom)
            val left = min(min(a.x, b.x), min(c.x, d.x)) * sx
            val right = max(max(a.x, b.x), max(c.x, d.x)) * sx
            val top = min(min(a.y, b.y), min(c.y, d.y)) * sy
            val bottom = max(max(a.y, b.y), max(c.y, d.y)) * sy
            return px >= left - 1e-9 && px <= right + 1e-9 && py >= top - 1e-9 && py <= bottom + 1e-9
        }
        fun distSeg(px: Double, py: Double, ax: Double, ay: Double, bx: Double, by: Double): Double {
            val dx = bx - ax; val dy = by - ay
            val len2 = dx * dx + dy * dy
            val t = if (len2 <= 0.0) 0.0 else (((px - ax) * dx + (py - ay) * dy) / len2).coerceIn(0.0, 1.0)
            val cx = ax + t * dx; val cy = ay + t * dy
            return sqrt((px - cx) * (px - cx) + (py - cy) * (py - cy))
        }
        val boxes = state.ops.filterIsInstance<PhotoOp.HideBox>()
        val mappedPaint = state.ops.filterIsInstance<PhotoOp.HidePaint>().map { op ->
            val pts = op.points.map { p -> PhotoRenderPlan.mapPoint(plan, p.x, p.y).let { it.x * sx to it.y * sy } }
            op.width / 2.0 * sx to pts
        }
        for (y in 0 until decodedH) for (x in 0 until decodedW) {
            val px = x + 0.5
            val py = y + 0.5
            var inside = boxes.any { inBox(it.rect, px, py) }
            if (!inside) {
                for ((radius, pts) in mappedPaint) {
                    if (pts.size == 1) {
                        if (distSeg(px, py, pts[0].first, pts[0].second, pts[0].first, pts[0].second) <= radius) {
                            inside = true
                        }
                    } else {
                        for (i in 1 until pts.size) {
                            if (distSeg(px, py, pts[i - 1].first, pts[i - 1].second, pts[i].first, pts[i].second) <= radius) {
                                inside = true
                                break
                            }
                        }
                    }
                    if (inside) break
                }
            }
            if (inside) hit += y * decodedW + x
        }
        return hit
    }

    private fun decode(bytes: ByteArray): Bitmap {
        val bitmap = BitmapFactory.decodeByteArray(bytes, 0, bytes.size)
        assertNotNull("decodes", bitmap)
        return bitmap!!
    }

    private fun assertHiddenBlack(label: String, bitmap: Bitmap, state: PhotoEditState) {
        val hidden = hiddenPixels(state, bitmap.width, bitmap.height)
        assertTrue("$label has hidden pixels", hidden.size > 50)
        var worst = 0
        var worstAt = ""
        for (index in hidden) {
            val pixel = bitmap.getPixel(index % bitmap.width, index / bitmap.width)
            val brightness = max(Color.red(pixel), max(Color.green(pixel), Color.blue(pixel)))
            if (brightness > worst) {
                worst = brightness
                worstAt = "${index % bitmap.width},${index / bitmap.width}"
            }
        }
        assertTrue("$label worst hidden pixel $worst at $worstAt", worst <= 64)
    }

    private fun assertUnhiddenBright(label: String, bitmap: Bitmap, state: PhotoEditState) {
        val hidden = hiddenPixels(state, bitmap.width, bitmap.height)
        assertTrue("$label unhidden hidden pixels", hidden.size > 50)
        var bright = 0
        for (index in hidden) {
            val pixel = bitmap.getPixel(index % bitmap.width, index / bitmap.width)
            val brightness = max(Color.red(pixel), max(Color.green(pixel), Color.blue(pixel)))
            if (brightness >= 120) bright++
        }
        assertTrue("$label unhidden not bright $bright/${hidden.size}", bright > hidden.size / 2)
    }

    @Test fun hideLeavesNoOriginalPixelInSentJpegOrThumbnailAcrossTurnsAndCrop() {
        val source = brightSource()
        try {
            val renderer = PhotoOpRenderer(Typeface.DEFAULT)
            for (crop in listOf(false, true)) {
                for (turns in 0..3) {
                    val state = transformState(turns, ops(), crop)
                    val hidden = PhotoRender.render(source, state, 1.0, renderer)
                    assertNotNull("render crop=$crop turns=$turns", hidden)
                    val result = PhotoPrep.encodeBitmap(hidden!!)
                    hidden.recycle()
                    assertTrue("encode $result", result is PhotoPrepResult.Ready)
                    val photo = (result as PhotoPrepResult.Ready).photo

                    val sent = decode(photo.photoBytes)
                    val thumb = decode(photo.thumbnailBytes)
                    val item = decode(photo.itemBytes)
                    assertHiddenBlack("photo crop=$crop turns=$turns", sent, state)
                    assertHiddenBlack("thumb crop=$crop turns=$turns", thumb, state)
                    assertHiddenBlack("item crop=$crop turns=$turns", item, state)
                    sent.recycle(); thumb.recycle(); item.recycle()

                    // The same transform without the hide operations keeps the original pixels, and that
                    // unhidden version is not what was handed to sending.
                    val plainState = PhotoEditState(state.transform, emptyList())
                    val plain = PhotoRender.render(source, plainState, 1.0, renderer)!!
                    val plainPhoto = (PhotoPrep.encodeBitmap(plain) as PhotoPrepResult.Ready).photo
                    plain.recycle()
                    val unhidden = decode(plainPhoto.photoBytes)
                    assertUnhiddenBright("unhidden crop=$crop turns=$turns", unhidden, state)
                    unhidden.recycle()
                    assertFalse("sent photo is hidden copy crop=$crop turns=$turns",
                        photo.photoBytes.contentEquals(plainPhoto.photoBytes))
                    assertFalse("sent thumb is hidden copy crop=$crop turns=$turns",
                        photo.thumbnailBytes.contentEquals(plainPhoto.thumbnailBytes))
                }
            }
        } finally {
            source.recycle()
        }
    }

    @Test fun sessionHandsOverOnlyTheHiddenPreparedPhoto() {
        val source = brightSource()
        val initial = (PhotoPrep.encodeBitmap(source) as PhotoPrepResult.Ready).photo
        val session = PhotoSendSession(
            "hide-test", source, initial, "Ali", false, Typeface.DEFAULT,
        )
        try {
            val state = transformState(2, ops(), crop = true)
            val done = CountDownLatch(1)
            session.listener = {
                if (!session.preparing && session.state == state) done.countDown()
            }
            session.commit(state)
            assertTrue("session encodes", done.await(20, TimeUnit.SECONDS))
            assertTrue("prepared matches state", session.preparedState == state)
            assertTrue("base differs from final", session.prepared !== session.basePrepared)
            val sent = decode(session.prepared.photoBytes)
            val thumb = decode(session.prepared.thumbnailBytes)
            assertHiddenBlack("session photo", sent, state)
            assertHiddenBlack("session thumb", thumb, state)
            sent.recycle(); thumb.recycle()
            // The base copy kept only for the screen overlay is not what Send takes.
            val base = decode(session.basePrepared.photoBytes)
            assertUnhiddenBright("session base", base, state)
            base.recycle()
            session.resetEdits()
            val reset = CountDownLatch(1)
            val resetState = PhotoEditState()
            session.listener = { if (!session.preparing && session.state == resetState) reset.countDown() }
            assertTrue("reset encodes", reset.await(20, TimeUnit.SECONDS))
            assertTrue("reset restores original bytes", session.prepared.photoBytes.contentEquals(initial.photoBytes))
            // Reset itself can be undone back to the hidden edit.
            session.undo()
            assertTrue("undo reset returns hidden state", session.state == state)
        } finally {
            session.release()
        }
    }

    @Test fun failedEncodeGoesBackToTheLastGoodStateWithAFailure() {
        val source = brightSource()
        val initial = (PhotoPrep.encodeBitmap(source) as PhotoPrepResult.Ready).photo
        val session = PhotoSendSession("fail-test", source, initial, "Ali", false, Typeface.DEFAULT)
        try {
            val rotated = PhotoGeometry.rotateClockwise(PhotoEditState(), sourceW, sourceH)
            val rotatedDone = CountDownLatch(1)
            session.listener = { if (!session.preparing && session.preparedState == rotated) rotatedDone.countDown() }
            session.commit(rotated)
            assertTrue("rotate encodes", rotatedDone.await(20, TimeUnit.SECONDS))
            // Break the source so the next render fails; the failed step must be dropped.
            source.recycle()
            val failed = CountDownLatch(1)
            session.listener = { if (session.lastFailure != null) failed.countDown() }
            val bad = rotated.withOp(PhotoOp.Draw(listOf(PhotoPoint(10.0, 10.0)), PhotoInk.RED, PhotoStrokeWidth.THICK))
            session.commit(bad)
            assertTrue("failure arrives", failed.await(20, TimeUnit.SECONDS))
            assertEquals(PhotoPrepFailure.TOO_LARGE, session.lastFailure)
            assertEquals("state reverted", rotated, session.state)
            assertEquals("last good prepared kept", rotated, session.preparedState)
            assertFalse("not preparing after failure", session.preparing)
            // Releasing the page frees the source bitmap on the edit thread.
            val recyclable = brightSource()
            val recyclablePhoto = (PhotoPrep.encodeBitmap(recyclable) as PhotoPrepResult.Ready).photo
            val second = PhotoSendSession("release-test", recyclable, recyclablePhoto, "Ali", false, Typeface.DEFAULT)
            second.release()
            val deadline = System.currentTimeMillis() + 5_000
            while (!recyclable.isRecycled && System.currentTimeMillis() < deadline) Thread.sleep(20)
            assertTrue("source bitmap recycled on release", recyclable.isRecycled)
        } finally {
            session.release()
        }
    }
}
