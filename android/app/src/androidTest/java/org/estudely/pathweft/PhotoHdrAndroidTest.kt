package org.estudely.pathweft

import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Gainmap
import android.os.Build
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Assume.assumeTrue
import org.junit.Test
import java.io.ByteArrayOutputStream

/**
 * An Ultra HDR camera photo (Android 14+, API 34) decodes with a gain map. Our encoder writes a plain JPEG,
 * so a gain map left on the bitmap glues a second JPEG after the end marker and our own scan refuses it.
 * [PhotoPrep.prepare] must drop the gain map and accept the photo as one clean image.
 */
class PhotoHdrAndroidTest {
    private fun solid(width: Int, height: Int, color: Int): Bitmap {
        val bitmap = Bitmap.createBitmap(width, height, Bitmap.Config.ARGB_8888)
        Canvas(bitmap).drawColor(color)
        return bitmap
    }

    private fun assertOneCleanImage(label: String, bytes: ByteArray) {
        val scan = JpegMarkers.scan(bytes) as? JpegMarkers.Scan.Ok
            ?: error("$label is not one clean JPEG")
        assertEquals("$label SOF count", 1, scan.sofMarkers.size)
        assertEquals("$label SOI count", 1, scan.markers.count { it == 0xD8 })
        assertTrue("$label metadata survived", JpegMarkers.cleanOfMetadata(bytes))
        assertTrue("$label hostile check", HostilePhoto.check(bytes) != null)
    }

    @Test fun ultraHdrPhotoIsAcceptedAsOneImage() {
        assumeTrue("needs Android 14 for gain maps", Build.VERSION.SDK_INT >= 34)
        val base = solid(320, 240, Color.rgb(120, 150, 180))
        val gainmapContents = solid(160, 120, Color.rgb(128, 128, 128))
        base.setGainmap(Gainmap(gainmapContents))
        assertTrue("the test bitmap has no gain map", base.hasGainmap())
        val encoded = ByteArrayOutputStream()
        assertTrue(base.compress(Bitmap.CompressFormat.JPEG, 90, encoded))
        val hdrBytes = encoded.toByteArray()
        // The compressed file really carries a second image (the gain map JPEG after the main one).
        val secondSoi = (2 until hdrBytes.size - 1).any {
            hdrBytes[it] == 0xFF.toByte() && hdrBytes[it + 1] == 0xD8.toByte()
        }
        assertTrue("the compressed gain-map photo holds no second image", secondSoi)
        val result = PhotoPrep.prepare(hdrBytes, 1)
        assertTrue("the HDR photo was refused: $result", result is PhotoPrepResult.Ready)
        val ready = (result as PhotoPrepResult.Ready).photo
        assertOneCleanImage("photo", ready.photoBytes)
        assertOneCleanImage("thumbnail", ready.thumbnailBytes)
        base.recycle()
        gainmapContents.recycle()
    }
}
