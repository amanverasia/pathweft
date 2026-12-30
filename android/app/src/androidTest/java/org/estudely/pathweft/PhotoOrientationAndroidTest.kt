package org.estudely.pathweft

import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.ByteArrayOutputStream

/**
 * Every EXIF orientation by the position of coloured corners, through the real [PhotoPrep.applyOrientation]
 * and through [PhotoPrep.prepare] (review point 3). The stored picture is 60x40: red TL, green TR, blue BR,
 * yellow BL corner squares on white. Expected positions are the EXIF table, written out per value:
 * TL, TR, BR, BL after the turn.
 */
class PhotoOrientationAndroidTest {
    private val red = Color.rgb(220, 30, 30)
    private val green = Color.rgb(30, 200, 30)
    private val blue = Color.rgb(30, 30, 220)
    private val yellow = Color.rgb(230, 210, 30)

    private fun cornersBitmap(): Bitmap {
        val bitmap = Bitmap.createBitmap(60, 40, Bitmap.Config.ARGB_8888)
        val canvas = Canvas(bitmap)
        val paint = Paint().apply { color = Color.WHITE }
        canvas.drawRect(0f, 0f, 60f, 40f, paint)
        fun square(x: Float, y: Float, color: Int) {
            paint.color = color
            canvas.drawRect(x, y, x + 16f, y + 16f, paint)
        }
        square(2f, 2f, red)
        square(42f, 2f, green)
        square(42f, 22f, blue)
        square(2f, 22f, yellow)
        return bitmap
    }

    private fun nearest(pixel: Int): Int {
        val palette = listOf(red, green, blue, yellow, Color.WHITE)
        return palette.minByOrNull { candidate ->
            val dr = Color.red(pixel) - Color.red(candidate)
            val dg = Color.green(pixel) - Color.green(candidate)
            val db = Color.blue(pixel) - Color.blue(candidate)
            dr * dr + dg * dg + db * db
        } ?: Color.WHITE
    }

    /** TL TR BR BL colours of [bitmap], sampled inside each corner square. */
    private fun cornerColors(bitmap: Bitmap): List<Int> {
        val x = bitmap.width / 5
        val y = bitmap.height / 5
        return listOf(
            nearest(bitmap.getPixel(x, y)),
            nearest(bitmap.getPixel(bitmap.width - 1 - x, y)),
            nearest(bitmap.getPixel(bitmap.width - 1 - x, bitmap.height - 1 - y)),
            nearest(bitmap.getPixel(x, bitmap.height - 1 - y)),
        )
    }

    // EXIF 1..8: the colours seen at TL, TR, BR, BL after the turn (the spec table).
    private val expectedColors: Map<Int, List<Int>> get() = mapOf(
        1 to listOf(red, green, blue, yellow),
        2 to listOf(green, red, yellow, blue),
        3 to listOf(blue, yellow, red, green),
        4 to listOf(yellow, blue, green, red),
        5 to listOf(red, yellow, blue, green),
        6 to listOf(yellow, red, green, blue),
        7 to listOf(blue, green, red, yellow),
        8 to listOf(green, blue, yellow, red),
    )

    @Test fun applyOrientationPutsEveryCornerRight() {
        val source = cornersBitmap()
        for (exif in 1..8) {
            val turned = PhotoPrep.applyOrientation(source, PhotoOrientation.of(exif))
            val want = expectedColors.getValue(exif)
            assertEquals("exif $exif size", PhotoOrientation.of(exif).outputSize(60, 40), turned.width to turned.height)
            assertEquals("exif $exif corners", want, cornerColors(turned))
            if (turned !== source) turned.recycle()
        }
        source.recycle()
    }

    @Test fun prepareTurnsThePixelsToo() {
        val source = cornersBitmap()
        val out = ByteArrayOutputStream()
        assertTrue(source.compress(Bitmap.CompressFormat.JPEG, 92, out))
        for (exif in listOf(5, 6, 7, 8, 2, 3)) {
            val result = PhotoPrep.prepare(out.toByteArray(), exif)
            assertTrue("exif $exif refused", result is PhotoPrepResult.Ready)
            val ready = (result as PhotoPrepResult.Ready).photo
            val decoded = PhotoPrep.decodeReceived(ready.photoBytes, 4096)
            assertTrue("exif $exif undecodable", decoded != null)
            assertEquals("exif $exif corners", expectedColors.getValue(exif), cornerColors(decoded!!))
            decoded.recycle()
        }
        source.recycle()
    }

}
