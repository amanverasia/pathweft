package org.estudely.pathweft

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** JPEGs built in code (no downloads): GPS EXIF, XMP and a comment must never survive our scan. */
class PhotoPrepTest {
    private fun segment(marker: Int, payload: ByteArray): ByteArray {
        val length = payload.size + 2
        return byteArrayOf(0xFF.toByte(), marker.toByte(), (length shr 8).toByte(), length.toByte()) + payload
    }

    private fun sof(marker: Int, width: Int, height: Int): ByteArray = segment(
        marker,
        byteArrayOf(8, (height shr 8).toByte(), height.toByte(), (width shr 8).toByte(), width.toByte(), 1, 1, 0x11, 0),
    )

    private fun entropy(): ByteArray = byteArrayOf(
        0x11, 0x22, 0xFF.toByte(), 0x00, 0x33, 0xFF.toByte(), 0xD0.toByte(), 0x44,
    )

    private fun jpeg(
        width: Int = 1280, height: Int = 960, sofMarker: Int = 0xC0,
        extraSegments: List<ByteArray> = emptyList(), tail: ByteArray = byteArrayOf(),
        withSos: Boolean = true, entropyBytes: ByteArray = entropy(),
    ): ByteArray {
        val out = java.io.ByteArrayOutputStream()
        out.write(byteArrayOf(0xFF.toByte(), 0xD8.toByte()))
        out.write(segment(0xE0, "JFIF\u0000\u0001\u0002".toByteArray()))
        for (extra in extraSegments) out.write(extra)
        out.write(segment(0xDB, ByteArray(65) { it.toByte() }))
        out.write(sof(sofMarker, width, height))
        out.write(segment(0xC4, byteArrayOf(0x00, 0x01, 0x02)))
        if (withSos) {
            out.write(segment(0xDA, byteArrayOf(1, 1, 0x00, 0, 63, 0)))
            out.write(entropyBytes)
        }
        out.write(byteArrayOf(0xFF.toByte(), 0xD9.toByte()))
        out.write(tail)
        return out.toByteArray()
    }

    private val exifApp1 = segment(0xE1, "Exif\u0000\u0000GPS\u000037.7749,-122.4194".toByteArray())
    private val xmpApp1 = segment(0xE1, "http://ns.adobe.com/xap/1.0/\u0000<x:xmpmeta>here I was</x:xmpmeta>".toByteArray())
    private val comment = segment(0xFE, "37.7749,-122.4194 secret comment".toByteArray())
    private val iccApp2 = segment(0xE2, "ICC_PROFILE\u0000\u0001\u0001".toByteArray())

    @Test fun shortMarkerLengthsAreBrokenNotACrash() {
        // SOF0 with length 6: old check allowed it and read past the array.
        val shortSof = byteArrayOf(0xFF.toByte(), 0xD8.toByte(), 0xFF.toByte(), 0xC0.toByte(),
            0x00, 0x06, 0x08, 0x00, 0x01, 0x00)
        assertNull(HostilePhoto.check(shortSof))
        assertTrue(JpegMarkers.scan(shortSof) is JpegMarkers.Scan.Broken)
        // Length 7 is still too short for a full SOF segment.
        val seven = byteArrayOf(0xFF.toByte(), 0xD8.toByte(), 0xFF.toByte(), 0xC0.toByte(),
            0x00, 0x07, 0x08, 0x00, 0x01, 0x00, 0x00)
        assertTrue(JpegMarkers.scan(seven) is JpegMarkers.Scan.Broken)
        // SOS length 1 is refused too.
        val shortSos = byteArrayOf(0xFF.toByte(), 0xD8.toByte(), 0xFF.toByte(), 0xDA.toByte(), 0x00, 0x01)
        assertTrue(JpegMarkers.scan(shortSos) is JpegMarkers.Scan.Broken)
    }

    @Test fun cleanJpegPassesBothScans() {
        val clean = jpeg()
        assertTrue(JpegMarkers.cleanOfMetadata(clean))
        val sof = HostilePhoto.check(clean)
        assertNotNull(sof)
        assertEquals(1280, sof!!.width)
        assertEquals(960, sof.height)
    }

    @Test fun strippingRemovesEncoderMetadataSegments() {
        // The platform encoder adds an APP2 segment of its own; the sender strips APP1-APP15/COM, then scans.
        val dirty = jpeg(extraSegments = listOf(iccApp2, exifApp1, xmpApp1, comment))
        assertFalse(JpegMarkers.cleanOfMetadata(dirty))
        val stripped = JpegMarkers.stripForbiddenSegments(dirty)
        assertNotNull(stripped)
        assertTrue(JpegMarkers.cleanOfMetadata(stripped!!))
        assertNotNull(HostilePhoto.check(stripped))
        // The entropy data and EOI are untouched: the tail from SOS on is byte-identical.
        fun fromSos(bytes: ByteArray): ByteArray {
            val sos = bytes.indices.first { bytes[it] == 0xFF.toByte() && bytes[it + 1] == 0xDA.toByte() }
            return bytes.copyOfRange(sos, bytes.size)
        }
        assertTrue(fromSos(dirty).contentEquals(fromSos(stripped)))
        assertEquals(1280, HostilePhoto.check(stripped)!!.width)
        // A clean file strips to itself, and broken bytes strip to nothing.
        assertTrue(jpeg().contentEquals(JpegMarkers.stripForbiddenSegments(jpeg())!!))
        assertNull(JpegMarkers.stripForbiddenSegments(byteArrayOf(1, 2, 3)))
    }

    @Test fun sof2FrameAcceptedButEncoderScanRefusesIt() {
        // A received progressive picture shows (one SOF is sound), but our own encoder output must be SOF0 only.
        assertNotNull(HostilePhoto.check(jpeg(sofMarker = 0xC2)))
        assertFalse(JpegMarkers.cleanOfMetadata(jpeg(sofMarker = 0xC2)))
    }

    /**
     * Every orientation by where the stored corners land (EXIF), written out as literals for a 4x2 picture:
     * TL, TR, BR, BL in continuous corners. This is the spec table, not the production mapping recomputed.
     */
    @Test fun everyOrientationPutsTheCornersWhereExifSays() {
        val stored = listOf(0.0 to 0.0, 4.0 to 0.0, 4.0 to 2.0, 0.0 to 2.0) // TL TR BR BL
        val expected = mapOf(
            1 to listOf(0.0 to 0.0, 4.0 to 0.0, 4.0 to 2.0, 0.0 to 2.0),
            2 to listOf(4.0 to 0.0, 0.0 to 0.0, 0.0 to 2.0, 4.0 to 2.0),
            3 to listOf(4.0 to 2.0, 0.0 to 2.0, 0.0 to 0.0, 4.0 to 0.0),
            4 to listOf(0.0 to 2.0, 4.0 to 2.0, 4.0 to 0.0, 0.0 to 0.0),
            5 to listOf(0.0 to 0.0, 0.0 to 4.0, 2.0 to 4.0, 2.0 to 0.0),
            6 to listOf(2.0 to 0.0, 2.0 to 4.0, 0.0 to 4.0, 0.0 to 0.0),
            7 to listOf(2.0 to 4.0, 2.0 to 0.0, 0.0 to 0.0, 0.0 to 4.0),
            8 to listOf(0.0 to 4.0, 0.0 to 0.0, 2.0 to 0.0, 2.0 to 4.0),
        )
        for ((exif, want) in expected) {
            val m = PhotoOrientation.of(exif).affine(4, 2)
            val got = stored.map { (x, y) -> (m[0] * x + m[1] * y + m[2]) to (m[3] * x + m[4] * y + m[5]) }
            for ((g, w) in got.zip(want)) {
                assertEquals("exif $exif x", w.first, g.first, 0.0001)
                assertEquals("exif $exif y", w.second, g.second, 0.0001)
            }
            val swapped = exif in setOf(5, 6, 7, 8)
            assertEquals(if (swapped) 2 to 4 else 4 to 2, PhotoOrientation.of(exif).outputSize(4, 2))
        }
    }

    @Test fun exifXmpCommentAndIccAreRefused() {
        for (extra in listOf(exifApp1, xmpApp1, comment, iccApp2)) {
            val dirty = jpeg(extraSegments = listOf(extra))
            assertFalse("metadata segment survived", JpegMarkers.cleanOfMetadata(dirty))
            assertNull("hostile check accepted metadata", HostilePhoto.check(dirty))
        }
        // All three together, as a real phone photo may carry them.
        val all = jpeg(extraSegments = listOf(exifApp1, xmpApp1, comment))
        assertFalse(JpegMarkers.cleanOfMetadata(all))
        assertNull(HostilePhoto.check(all))
    }

    @Test fun hugeAndImpossibleSizesAreRefused() {
        assertNull(HostilePhoto.check(jpeg(width = 10000, height = 10000)))
        assertNull(HostilePhoto.check(jpeg(width = 2049, height = 100)))
        assertNull(HostilePhoto.check(jpeg(width = 100, height = 2049)))
        assertNull(HostilePhoto.check(jpeg(width = 2048, height = 2048))) // over 4 megapixels
        assertNull(HostilePhoto.check(jpeg(width = 0, height = 100)))
        assertNull(HostilePhoto.check(jpeg(width = 100, height = 0)))
        assertNotNull(HostilePhoto.check(jpeg(width = 2000, height = 2000))) // exactly 4 megapixels
        assertNotNull(HostilePhoto.check(jpeg(width = 2048, height = 1953)))
    }

    @Test fun oversizedFileIsRefused() {
        val big = jpeg(entropyBytes = ByteArray(PhotoLimits.RECEIVE_MAX_BYTES) { 0x11 })
        assertTrue(big.size > PhotoLimits.RECEIVE_MAX_BYTES)
        assertNull(HostilePhoto.check(big))
        assertFalse(JpegMarkers.cleanOfMetadata(big.copyOfRange(0, big.size - 2)))
    }

    @Test fun brokenHeadersAreRefused() {
        // Truncated segment: the length says more than the file holds.
        val truncated = jpeg().copyOf(jpeg().size - 12)
        assertNull(HostilePhoto.check(truncated))
        // Cut off in the entropy data: no EOI.
        assertNull(HostilePhoto.check(jpeg(withSos = true, entropyBytes = entropy()).let {
            it.copyOf(it.size - 3)
        }))
        // EOI before any SOS: no picture.
        assertNull(HostilePhoto.check(jpeg(withSos = false)))
        // A segment whose length runs past the end.
        val liar = byteArrayOf(0xFF.toByte(), 0xD8.toByte(), 0xFF.toByte(), 0xE0.toByte(), 0x7F, 0xFF.toByte(), 1, 2)
        assertNull(HostilePhoto.check(liar))
        // Not a JPEG at all.
        assertNull(HostilePhoto.check(byteArrayOf(1, 2, 3, 4, 5)))
        assertNull(HostilePhoto.check(ByteArray(0)))
        assertNull(HostilePhoto.check(byteArrayOf(0xFF.toByte(), 0xD8.toByte())))
    }

    @Test fun twoFrameHeadersAreRefused() {
        val twoSofs = run {
            val out = java.io.ByteArrayOutputStream()
            out.write(byteArrayOf(0xFF.toByte(), 0xD8.toByte()))
            out.write(segment(0xE0, "JFIF\u0000".toByteArray()))
            out.write(sof(0xC0, 100, 100))
            out.write(sof(0xC0, 100, 100))
            out.write(segment(0xDA, byteArrayOf(1, 1, 0, 0, 63, 0)))
            out.write(entropy())
            out.write(byteArrayOf(0xFF.toByte(), 0xD9.toByte()))
            out.toByteArray()
        }
        assertNull(HostilePhoto.check(twoSofs))
        // A second SOI in the header.
        val secondSoi = jpeg(extraSegments = listOf(byteArrayOf(0xFF.toByte(), 0xD8.toByte())))
        assertNull(HostilePhoto.check(secondSoi))
    }

    @Test fun polyglotsAreRefused() {
        // A whole second file glued after EOI.
        assertNull(HostilePhoto.check(jpeg(tail = jpeg())))
        // Text glued after EOI.
        assertNull(HostilePhoto.check(jpeg(tail = "not a jpeg".toByteArray())))
        // A second SOI inside the entropy data.
        val glued = jpeg(entropyBytes = entropy() + byteArrayOf(0xFF.toByte(), 0xD8.toByte(), 0x11))
        assertNull(HostilePhoto.check(glued))
    }

    @Test fun orientationMappingCoversEveryExifValue() {
        // android.media.ExifInterface.ORIENTATION_* values, as integers.
        assertEquals(PhotoOrientation(0, false), PhotoOrientation.of(1))
        assertEquals(PhotoOrientation(0, true), PhotoOrientation.of(2))
        assertEquals(PhotoOrientation(180, false), PhotoOrientation.of(3))
        assertEquals(PhotoOrientation(180, true), PhotoOrientation.of(4))
        assertEquals(PhotoOrientation(270, true), PhotoOrientation.of(5))
        assertEquals(PhotoOrientation(90, false), PhotoOrientation.of(6))
        assertEquals(PhotoOrientation(90, true), PhotoOrientation.of(7))
        assertEquals(PhotoOrientation(270, false), PhotoOrientation.of(8))
        assertEquals(PhotoOrientation(0, false), PhotoOrientation.of(0))
        assertEquals(PhotoOrientation(0, false), PhotoOrientation.of(99))
        assertTrue(PhotoOrientation.of(6).swapsSides)
        assertTrue(PhotoOrientation.of(8).swapsSides)
        assertFalse(PhotoOrientation.of(3).swapsSides)
    }

    @Test fun orientationSwapsTheSidesBeforeScaling() {
        // A portrait photo stored sideways (EXIF 6): the shown photo is 3000 wide, 4000 tall.
        val stored = 4000 to 3000
        val shown = if (PhotoOrientation.of(6).swapsSides) stored.second to stored.first else stored
        assertEquals(3000 to 4000, shown)
        assertEquals(960 to 1280, PhotoSizes.scaled(shown.first, shown.second, 1280))
    }

    @Test fun pickedPictureDecodingLimitsRefuseHugeDimensionsBeforeDecoding() {
        assertTrue(PhotoSizes.pickBoundsAllowed(4000, 3000))
        assertTrue(PhotoSizes.pickBoundsAllowed(16384, 12288))
        assertFalse(PhotoSizes.pickBoundsAllowed(32769, 1))
        assertFalse(PhotoSizes.pickBoundsAllowed(1, 32769))
        assertFalse(PhotoSizes.pickBoundsAllowed(20000, 20000))
        assertFalse(PhotoSizes.pickBoundsAllowed(0, 100))
        assertFalse(PhotoSizes.pickBoundsAllowed(100, 0))
        assertFalse(PhotoSizes.pickBoundsAllowed(-1, 100))
        // The decode sample cap keeps the decoded bitmap bounded for a large allowed picture.
        assertTrue(PhotoSizes.inSampleSize(16384, 12288) >= 4)
        assertTrue(16384 / PhotoSizes.inSampleSize(16384, 12288) <= PhotoLimits.MEM_CAP_PX)
    }

    @Test fun scalingStepsAndSizes() {
        assertEquals(listOf(1280 to 75, 1024 to 70, 800 to 65), PhotoLimits.STEPS)
        assertEquals(1280 to 960, PhotoSizes.scaled(4000, 3000, 1280))
        assertEquals(960 to 1280, PhotoSizes.scaled(3000, 4000, 1280))
        assertEquals(401 to 300, PhotoSizes.scaled(401, 300, 800)) // never scaled up
        assertEquals(401 to 300, PhotoSizes.scaled(401, 300, 1280))
        assertEquals(1280 to 1, PhotoSizes.scaled(4000, 1, 1280))
        assertEquals(128 to 96, PhotoSizes.scaled(4000, 3000, 128))
    }

    @Test fun sampleSizesKeepTheCapAndTheTarget() {
        assertEquals(1, PhotoSizes.inSampleSize(2560, 1920))
        assertEquals(2, PhotoSizes.inSampleSize(2561, 1920))
        assertEquals(2, PhotoSizes.inSampleSize(4000, 3000))
        assertEquals(4, PhotoSizes.inSampleSize(8000, 6000))
        assertEquals(1, PhotoSizes.inSampleSize(100, 100))
        // No decoded side over the 2,560 cap for a spread of phone sizes.
        for (side in listOf(2569, 3000, 4032, 5312, 8000, 12000)) {
            val sample = PhotoSizes.inSampleSize(side, side / 2)
            assertTrue("side $side sample $sample", (side + sample - 1) / sample <= 2560)
        }
        assertEquals(2, PhotoSizes.inSampleSizeFor(4000, 3000, 1280))
        assertEquals(8, PhotoSizes.inSampleSizeFor(8000, 6000, 800))
        assertEquals(1, PhotoSizes.inSampleSizeFor(1200, 900, 1280))
    }
}
