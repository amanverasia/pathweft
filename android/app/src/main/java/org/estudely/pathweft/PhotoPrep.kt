package org.estudely.pathweft

import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.Matrix
import android.os.Build
import java.io.ByteArrayOutputStream

/*
 * Preparing a picked photo for sending, and checking a received one (design sections 4.2 and 4.9, steps P5/P6).
 * The pure parts (the JPEG marker scan, the hostile-image parser, sizes and orientation) run in JVM tests; only
 * [PhotoPrep.prepare] and [PhotoPrep.decodeReceived] touch BitmapFactory. Nothing here writes to shared storage,
 * and no file name or image content is logged.
 */

internal object PhotoLimits {
    const val LONG_SIDE_PX = 1_280
    const val MEM_CAP_PX = 2_560
    const val MAX_PHOTO_BYTES = 200 * 1024
    const val THUMB_SIDE_PX = 128
    const val THUMB_MAX_BYTES = 6 * 1024
    const val THUMB_QUALITY_FIRST = 50
    /** Long side and JPEG quality tried in order until the photo fits [MAX_PHOTO_BYTES]. */
    val STEPS: List<Pair<Int, Int>> = listOf(1_280 to 75, 1_024 to 70, 800 to 65)
    const val RECEIVE_MAX_BYTES = MAX_PHOTO_BYTES + THUMB_MAX_BYTES
    const val RECEIVE_MAX_SIDE_PX = 2_048
    const val RECEIVE_MAX_PIXELS = 4_000_000
    /** A picked file larger than this is refused before it is read into memory. */
    const val PICK_MAX_BYTES = 32 * 1024 * 1024
    /** Bounds for a picked picture: absurd dimensions are refused before any decoder allocates pixels. */
    const val PICK_MAX_SIDE_PX = 32_768
    const val PICK_MAX_PIXELS = 268_435_456L
}

/** What the EXIF orientation asks for: a rotation and maybe a mirror. Pure, so every case is tested. */
internal data class PhotoOrientation(val rotateDegrees: Int, val flipHorizontal: Boolean) {
    val swapsSides: Boolean get() = rotateDegrees == 90 || rotateDegrees == 270

    /** The size of a [width] by [height] picture after this orientation. */
    fun outputSize(width: Int, height: Int): Pair<Int, Int> =
        if (swapsSides) height to width else width to height

    /**
     * The affine map `[a b tx; d e ty]` (continuous coordinates, y down, clockwise positive) that
     * [PhotoPrep.applyOrientation] applies: flip first, then rotate, then shift so nothing is negative.
     * Pure, so JVM tests can check every corner against the EXIF tables; the instrumented test checks the
     * same through the real `applyOrientation`.
     */
    fun affine(width: Int, height: Int): DoubleArray {
        var a = 1.0; var b = 0.0; var d = 0.0; var e = 1.0
        if (flipHorizontal) { a = -a; b = -b } // mirror in x: (x, y) -> (-x, y), applied before the rotation
        val radians = Math.toRadians(rotateDegrees.toDouble())
        val cos = Math.cos(radians); val sin = Math.sin(radians)
        // Clockwise in y-down coordinates: (x, y) -> (cos*x - sin*y, sin*x + cos*y).
        val na = cos * a - sin * d; val nb = cos * b - sin * e
        val nd = sin * a + cos * d; val ne = sin * b + cos * e
        a = na; b = nb; d = nd; e = ne
        val corners = listOf(0.0 to 0.0, width.toDouble() to 0.0, 0.0 to height.toDouble(), width.toDouble() to height.toDouble())
            .map { (x, y) -> (a * x + b * y) to (d * x + e * y) }
        val tx = -corners.minOf { it.first }; val ty = -corners.minOf { it.second }
        return doubleArrayOf(a, b, tx, d, e, ty)
    }

    companion object {
        fun of(exifOrientation: Int): PhotoOrientation = when (exifOrientation) {
            2 -> PhotoOrientation(0, true)       // ORIENTATION_FLIP_HORIZONTAL
            3 -> PhotoOrientation(180, false)    // ORIENTATION_ROTATE_180
            4 -> PhotoOrientation(180, true)     // ORIENTATION_FLIP_VERTICAL
            5 -> PhotoOrientation(270, true)     // ORIENTATION_TRANSPOSE (main diagonal)
            6 -> PhotoOrientation(90, false)     // ORIENTATION_ROTATE_90
            7 -> PhotoOrientation(90, true)      // ORIENTATION_TRANSVERSE (anti-diagonal)
            8 -> PhotoOrientation(270, false)    // ORIENTATION_ROTATE_270
            else -> PhotoOrientation(0, false)   // NORMAL, UNDEFINED, anything else
        }
    }
}

internal object PhotoSizes {
    /** [width] and [height] scaled so the long side is at most [maxSide]; never scaled up. */
    fun scaled(width: Int, height: Int, maxSide: Int): Pair<Int, Int> {
        if (width <= 0 || height <= 0 || maxSide <= 0) return width to height
        val longSide = maxOf(width, height)
        if (longSide <= maxSide) return width to height
        val scale = maxSide.toDouble() / longSide.toDouble()
        return maxOf(1, (width * scale).toInt()) to maxOf(1, (height * scale).toInt())
    }

    /** The largest power of two that keeps both sides above [capPx], so no side exceeds the cap in memory. */
    fun inSampleSize(width: Int, height: Int, capPx: Int = PhotoLimits.MEM_CAP_PX): Int {
        var sample = 1
        val longSide = maxOf(width, height)
        while (longSide > 0 && (longSide + sample - 1) / sample > capPx) sample *= 2
        return sample
    }

    /** True when the header's dimensions are sane enough to decode with a bounded sample size. */
    fun pickBoundsAllowed(width: Int, height: Int): Boolean =
        width > 0 && height > 0 && width <= PhotoLimits.PICK_MAX_SIDE_PX && height <= PhotoLimits.PICK_MAX_SIDE_PX &&
            width.toLong() * height.toLong() <= PhotoLimits.PICK_MAX_PIXELS

    /** The sample size that brings the decoded bitmap nearest to [targetSide] on its long side. */
    fun inSampleSizeFor(width: Int, height: Int, targetSide: Int): Int {
        var sample = 1
        val longSide = maxOf(width, height)
        while (longSide / (sample * 2) >= targetSide && targetSide > 0) sample *= 2
        return sample
    }

    fun thumbnailQuality(bytes: Int): Int? = when {
        bytes <= 0 -> null
        bytes <= PhotoLimits.THUMB_MAX_BYTES -> THUMB_QUALITY_OK
        else -> null
    }

    const val THUMB_QUALITY_OK = 50
    /** Thumbnail qualities tried in order until it fits [PhotoLimits.THUMB_MAX_BYTES]. */
    val THUMB_QUALITIES: List<Int> = listOf(50, 40, 30, 20)
}

/**
 * The JPEG marker walk shared by the encoder-output scan and the received-image check. A marker is `FF` plus a
 * non-zero byte (padding `FF`s are skipped); `RSTn` and `TEM` have no length, `SOI`/`EOI` none either, every other
 * marker carries a two-byte length that includes itself. After `SOS` the entropy-coded data runs to `EOI`, with
 * `FF00` an escaped literal and `FFD0`–`FFD7` restart markers.
 */
internal object JpegMarkers {
    sealed interface Scan {
        /** Every segment before SOS, plus whether an EOI ended cleanly with nothing after it. */
        data class Ok(val markers: List<Int>, val sofMarkers: List<Sof>, val endsAt: Int) : Scan
        object Broken : Scan
    }

    data class Sof(val marker: Int, val height: Int, val width: Int)

    private fun u8(bytes: ByteArray, at: Int): Int = bytes[at].toInt() and 0xFF
    private fun u16(bytes: ByteArray, at: Int): Int = (u8(bytes, at) shl 8) or u8(bytes, at + 1)

    /** The marker at [at] (which must hold `FF`), or -1. Padding `FF` bytes are skipped. */
    private fun markerAt(bytes: ByteArray, at: Int): Pair<Int, Int>? {
        if (at >= bytes.size || u8(bytes, at) != 0xFF) return null
        var i = at + 1
        while (i < bytes.size && u8(bytes, i) == 0xFF) i++
        if (i >= bytes.size) return null
        return u8(bytes, i) to i + 1
    }

    fun scan(bytes: ByteArray, maxSegments: Int = 64): Scan {
        if (bytes.size < 4 || u8(bytes, 0) != 0xFF || u8(bytes, 1) != 0xD8) return Scan.Broken
        val markers = mutableListOf(0xD8)
        val sofs = mutableListOf<Sof>()
        var i = 2
        var segments = 0
        while (true) {
            if (i >= bytes.size) return Scan.Broken
            val (marker, after) = markerAt(bytes, i) ?: return Scan.Broken
            i = after
            when (marker) {
                0x00 -> return Scan.Broken // an escaped FF belongs in entropy data, not in a header
                0xD9 -> return Scan.Broken // EOI before any SOS: no picture
                0xD8 -> return Scan.Broken // a second SOI: a polyglot or a glued second file
                0x01, in 0xD0..0xD7 -> markers += marker // no length field
                0xDA -> { // SOS: length, then entropy data to EOI
                    if (i + 2 > bytes.size) return Scan.Broken
                    val len = u16(bytes, i)
                    if (len < 2 || i + len > bytes.size) return Scan.Broken
                    markers += marker
                    i += len
                    return scanEntropy(bytes, i, markers, sofs)
                }
                else -> {
                    if (i + 2 > bytes.size) return Scan.Broken
                    val len = u16(bytes, i)
                    if (len < 2 || i + len > bytes.size) return Scan.Broken
                    if (marker == 0xC0 || marker == 0xC2) {
                        if (len < 8) return Scan.Broken
                        sofs += Sof(marker, u16(bytes, i + 3), u16(bytes, i + 5))
                    }
                    markers += marker
                    i += len
                    if (++segments > maxSegments) return Scan.Broken
                }
            }
        }
    }

    private fun scanEntropy(bytes: ByteArray, from: Int, markers: List<Int>, sofs: List<Sof>): Scan {
        var i = from
        while (i < bytes.size) {
            if (u8(bytes, i) != 0xFF) { i++; continue }
            val (marker, after) = markerAt(bytes, i) ?: return Scan.Broken
            when (marker) {
                0x00 -> i = after
                0xD9 -> {
                    // Only padding zeroes may follow EOI; anything else is a second file glued on.
                    var j = after
                    while (j < bytes.size && u8(bytes, j) == 0) j++
                    return if (j == bytes.size) Scan.Ok(markers, sofs, after) else Scan.Broken
                }
                0xD8 -> return Scan.Broken
                in 0xD0..0xD7 -> i = after
                else -> return Scan.Broken // a header marker inside entropy data: not one clean picture
            }
        }
        return Scan.Broken // cut off: no EOI
    }

    /** APP1–APP15 (EXIF, XMP, ICC, Photoshop…) and COM. */
    fun isForbidden(marker: Int): Boolean = marker == 0xFE || marker in 0xE1..0xEF

    /** The only markers an encoder output may hold (section 4.2): SOI, APP0, DQT, SOF0, DHT, SOS, RSTn, EOI. */
    fun isAllowedFromEncoder(marker: Int): Boolean =
        marker == 0xD8 || marker == 0xD9 || marker == 0xE0 || marker == 0xDB ||
            marker == 0xC0 || marker == 0xC4 || marker == 0xDA || marker == 0x01 || marker in 0xD0..0xD7

    /**
     * The encoder output with every APP1–APP15 and COM segment removed (the entropy data untouched). The platform
     * JPEG encoder adds an APP2 segment of its own, which the scan below — and the node's same scan — must refuse,
     * so the sender strips those segments and then scans what is left. Null when the bytes are not one clean file.
     */
    fun stripForbiddenSegments(bytes: ByteArray): ByteArray? {
        if (bytes.size < 4 || u8(bytes, 0) != 0xFF || u8(bytes, 1) != 0xD8) return null
        val out = java.io.ByteArrayOutputStream(bytes.size)
        out.write(bytes, 0, 2)
        var i = 2
        while (true) {
            if (i >= bytes.size) return null
            val at = i
            val (marker, after) = markerAt(bytes, i) ?: return null
            i = after
            when (marker) {
                0x00, 0xD8, 0xD9 -> return null // escaped FF or a second SOI/EOI in the header: not encoder output
                0xDA -> { // SOS: the rest of the file (entropy data and EOI) goes through unchanged.
                    if (after - 2 < at) return null
                    out.write(bytes, at, bytes.size - at)
                    return out.toByteArray()
                }
                0x01, in 0xD0..0xD7 -> out.write(bytes, at, after - at)
                else -> {
                    if (i + 2 > bytes.size) return null
                    val len = u16(bytes, i)
                    if (len < 2 || i + len > bytes.size) return null
                    if (!isForbidden(marker)) out.write(bytes, at, i + len - at)
                    i += len
                }
            }
        }
    }

    /** True only for a clean file with no APP1–APP15 or COM segment. Used on what we encode ourselves. */
    fun cleanOfMetadata(bytes: ByteArray): Boolean {
        val scan = scan(bytes) as? Scan.Ok ?: return false
        return scan.markers.none { isForbidden(it) } && scan.markers.all { isAllowedFromEncoder(it) }
    }
}

/**
 * Section 4.9, before any decoder runs on a received photo: length, SOI, then the marker parser must find exactly
 * one SOF0 or SOF2 frame header with both sides in 1..2,048 px and at most 4 megapixels, no metadata segments, and
 * one clean end at EOI. Returns the frame size, or null for anything hostile or broken.
 */
internal object HostilePhoto {
    fun check(bytes: ByteArray): JpegMarkers.Sof? {
        if (bytes.isEmpty() || bytes.size > PhotoLimits.RECEIVE_MAX_BYTES) return null
        if (bytes.size < 4 || (bytes[0].toInt() and 0xFF) != 0xFF || (bytes[1].toInt() and 0xFF) != 0xD8 ||
            (bytes[2].toInt() and 0xFF) != 0xFF
        ) return null
        val scan = JpegMarkers.scan(bytes) as? JpegMarkers.Scan.Ok ?: return null
        if (scan.markers.any { JpegMarkers.isForbidden(it) }) return null
        if (scan.sofMarkers.size != 1) return null
        val sof = scan.sofMarkers.single()
        if (sof.width !in 1..PhotoLimits.RECEIVE_MAX_SIDE_PX || sof.height !in 1..PhotoLimits.RECEIVE_MAX_SIDE_PX) return null
        if (sof.width.toLong() * sof.height.toLong() > PhotoLimits.RECEIVE_MAX_PIXELS) return null
        return sof
    }
}

internal data class PreparedPhoto(
    /** `thumbnail || photo`, both JPEG and metadata-free. */
    val itemBytes: ByteArray,
    val thumbnailBytes: ByteArray,
    val photoBytes: ByteArray,
    val width: Int,
    val height: Int,
) {
    // ByteArrays compare by reference; the screen compares items by id, so keep data-class equality cheap and safe.
    override fun equals(other: Any?): Boolean =
        other is PreparedPhoto && itemBytes === other.itemBytes && width == other.width && height == other.height

    override fun hashCode(): Int = System.identityHashCode(itemBytes) * 31 + width
}

/** Why a picked photo cannot be sent. The screen says the matching words; nothing about the file is shown. */
internal enum class PhotoPrepFailure { NOT_A_PHOTO, TOO_LARGE, BAD_METADATA_SURVIVED }

internal sealed interface PhotoPrepResult {
    data class Ready(val photo: PreparedPhoto) : PhotoPrepResult
    data class Refused(val failure: PhotoPrepFailure) : PhotoPrepResult
}

/** A picked photo ready to send, with the good-resolution source bitmap the editor works on. */
internal sealed interface PhotoPrepSourceResult {
    data class Ready(val photo: PreparedPhoto, val source: Bitmap) : PhotoPrepSourceResult
    data class Refused(val failure: PhotoPrepFailure) : PhotoPrepSourceResult
}

/** Why a picture for a made page was refused. */
internal enum class PagePictureFailure { NOT_A_PHOTO, TOO_LARGE, NO_ROOM }

internal sealed interface PagePictureResult {
    data class Ready(val jpeg: ByteArray, val width: Int, val height: Int) : PagePictureResult
    data class Refused(val failure: PagePictureFailure) : PagePictureResult
}

/**
 * Decode a picked image off the main thread, turn its pixels by the EXIF orientation, shrink and re-encode it.
 * Only pixels survive `Bitmap.compress`; the output is still scanned and refused if a metadata segment appears.
 * Callers catch [OutOfMemoryError] as well; this function also guards its own allocations where it can.
 */
internal object PhotoPrep {
    fun prepare(pickedBytes: ByteArray, exifOrientation: Int): PhotoPrepResult {
        try {
            val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
            BitmapFactory.decodeByteArray(pickedBytes, 0, pickedBytes.size, bounds)
            if (bounds.outWidth <= 0 || bounds.outHeight <= 0 || bounds.outMimeType == null) {
                if (bounds.outMimeType?.startsWith("image/") != true) return PhotoPrepResult.Refused(PhotoPrepFailure.NOT_A_PHOTO)
                if (bounds.outWidth <= 0 || bounds.outHeight <= 0) return PhotoPrepResult.Refused(PhotoPrepFailure.NOT_A_PHOTO)
            }
            if (!PhotoSizes.pickBoundsAllowed(bounds.outWidth, bounds.outHeight)) {
                return PhotoPrepResult.Refused(PhotoPrepFailure.TOO_LARGE)
            }
            val orientation = PhotoOrientation.of(exifOrientation)
            val options = BitmapFactory.Options().apply {
                inSampleSize = PhotoSizes.inSampleSize(bounds.outWidth, bounds.outHeight)
                inPreferredConfig = Bitmap.Config.ARGB_8888
            }
            val decoded = BitmapFactory.decodeByteArray(pickedBytes, 0, pickedBytes.size, options)
                ?: return PhotoPrepResult.Refused(PhotoPrepFailure.NOT_A_PHOTO)
            clearGainmap(decoded)
            try {
                val oriented = applyOrientation(decoded, orientation)
                if (oriented !== decoded) decoded.recycle()
                try {
                    return encodeSteps(oriented)
                } finally {
                    oriented.recycle()
                }
            } catch (e: OutOfMemoryError) {
                return PhotoPrepResult.Refused(PhotoPrepFailure.TOO_LARGE)
            }
        } catch (e: OutOfMemoryError) {
            return PhotoPrepResult.Refused(PhotoPrepFailure.TOO_LARGE)
        } catch (_: Exception) {
            return PhotoPrepResult.Refused(PhotoPrepFailure.NOT_A_PHOTO)
        }
    }

    /**
     * Like [prepare], but keeps the oriented decoded bitmap (at the same MEM_CAP_PX size) for the editor. The caller
     * owns [PhotoPrepSourceResult.Ready.source] and recycles it. OOM becomes TOO_LARGE, never a crash.
     */
    fun prepareWithSource(pickedBytes: ByteArray, exifOrientation: Int): PhotoPrepSourceResult {
        var source: Bitmap? = null
        try {
            val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
            BitmapFactory.decodeByteArray(pickedBytes, 0, pickedBytes.size, bounds)
            if (bounds.outWidth <= 0 || bounds.outHeight <= 0 || bounds.outMimeType == null) {
                if (bounds.outMimeType?.startsWith("image/") != true) {
                    return PhotoPrepSourceResult.Refused(PhotoPrepFailure.NOT_A_PHOTO)
                }
                if (bounds.outWidth <= 0 || bounds.outHeight <= 0) {
                    return PhotoPrepSourceResult.Refused(PhotoPrepFailure.NOT_A_PHOTO)
                }
            }
            if (!PhotoSizes.pickBoundsAllowed(bounds.outWidth, bounds.outHeight)) {
                return PhotoPrepSourceResult.Refused(PhotoPrepFailure.TOO_LARGE)
            }
            val orientation = PhotoOrientation.of(exifOrientation)
            val options = BitmapFactory.Options().apply {
                inSampleSize = PhotoSizes.inSampleSize(bounds.outWidth, bounds.outHeight)
                inPreferredConfig = Bitmap.Config.ARGB_8888
            }
            val decoded = BitmapFactory.decodeByteArray(pickedBytes, 0, pickedBytes.size, options)
                ?: return PhotoPrepSourceResult.Refused(PhotoPrepFailure.NOT_A_PHOTO)
            clearGainmap(decoded)
            val oriented = applyOrientation(decoded, orientation)
            if (oriented !== decoded) decoded.recycle()
            source = oriented
            return when (val result = encodeSteps(oriented)) {
                is PhotoPrepResult.Ready -> {
                    val keep = oriented
                    source = null
                    PhotoPrepSourceResult.Ready(result.photo, keep)
                }
                is PhotoPrepResult.Refused -> {
                    source = null
                    oriented.recycle()
                    PhotoPrepSourceResult.Refused(result.failure)
                }
            }
        } catch (_: OutOfMemoryError) {
            source?.recycle()
            return PhotoPrepSourceResult.Refused(PhotoPrepFailure.TOO_LARGE)
        } catch (_: Exception) {
            source?.recycle()
            return PhotoPrepSourceResult.Refused(PhotoPrepFailure.NOT_A_PHOTO)
        }
    }

    /** Encode an edited bitmap through the same size steps, metadata strip, scan and thumbnail as a picked one. */
    fun encodeBitmap(source: Bitmap): PhotoPrepResult = try {
        encodeSteps(source)
    } catch (_: OutOfMemoryError) {
        PhotoPrepResult.Refused(PhotoPrepFailure.TOO_LARGE)
    } catch (_: Exception) {
        PhotoPrepResult.Refused(PhotoPrepFailure.NOT_A_PHOTO)
    }

    /** Long side and JPEG quality for a page picture, tried in order until it fits the page's byte budget. */
    private val PAGE_PICTURE_STEPS: List<Pair<Int, Int>> = listOf(
        1_280 to 85, 1_280 to 75, 1_024 to 75, 1_024 to 65, 800 to 65, 800 to 55,
        640 to 55, 640 to 45, 480 to 45, 480 to 35, 360 to 35, 360 to 30,
        240 to 30, 240 to 25, 160 to 25, 160 to 20,
    )

    /**
     * Prepare one picture for a made page: same bounds, EXIF orientation, metadata stripping and clean scan as
     * the photo path, scaled and compressed until the JPEG fits [maxJpegBytes]. No thumbnail is made.
     */
    fun prepareForPage(pickedBytes: ByteArray, exifOrientation: Int, maxJpegBytes: Int): PagePictureResult {
        if (maxJpegBytes < 256) return PagePictureResult.Refused(PagePictureFailure.NO_ROOM)
        var oriented: Bitmap? = null
        try {
            val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
            BitmapFactory.decodeByteArray(pickedBytes, 0, pickedBytes.size, bounds)
            if (bounds.outWidth <= 0 || bounds.outHeight <= 0) {
                return PagePictureResult.Refused(PagePictureFailure.NOT_A_PHOTO)
            }
            if (!PhotoSizes.pickBoundsAllowed(bounds.outWidth, bounds.outHeight)) {
                return PagePictureResult.Refused(PagePictureFailure.TOO_LARGE)
            }
            val options = BitmapFactory.Options().apply {
                inSampleSize = PhotoSizes.inSampleSize(bounds.outWidth, bounds.outHeight)
                inPreferredConfig = Bitmap.Config.ARGB_8888
            }
            val decoded = BitmapFactory.decodeByteArray(pickedBytes, 0, pickedBytes.size, options)
                ?: return PagePictureResult.Refused(PagePictureFailure.NOT_A_PHOTO)
            clearGainmap(decoded)
            val orientation = PhotoOrientation.of(exifOrientation)
            val turned = applyOrientation(decoded, orientation)
            if (turned !== decoded) decoded.recycle()
            oriented = turned
            for ((side, quality) in PAGE_PICTURE_STEPS) {
                val (w, h) = PhotoSizes.scaled(turned.width, turned.height, side)
                val scaled = if (w == turned.width && h == turned.height) turned
                    else Bitmap.createScaledBitmap(turned, w, h, true).also { clearGainmap(it) }
                try {
                    val jpeg = encodeJpeg(scaled, quality)?.let { JpegMarkers.stripForbiddenSegments(it) }
                        ?: return PagePictureResult.Refused(PagePictureFailure.NOT_A_PHOTO)
                    if (!JpegMarkers.cleanOfMetadata(jpeg)) {
                        return PagePictureResult.Refused(PagePictureFailure.TOO_LARGE)
                    }
                    if (jpeg.size <= maxJpegBytes) {
                        if (HostilePhoto.check(jpeg) == null) {
                            return PagePictureResult.Refused(PagePictureFailure.NOT_A_PHOTO)
                        }
                        return PagePictureResult.Ready(jpeg, w, h)
                    }
                } finally {
                    if (scaled !== turned) scaled.recycle()
                }
            }
            return PagePictureResult.Refused(PagePictureFailure.NO_ROOM)
        } catch (_: OutOfMemoryError) {
            return PagePictureResult.Refused(PagePictureFailure.TOO_LARGE)
        } catch (_: Exception) {
            return PagePictureResult.Refused(PagePictureFailure.NOT_A_PHOTO)
        } finally {
            oriented?.let { if (!it.isRecycled) it.recycle() }
        }
    }

    private fun encodeSteps(source: Bitmap): PhotoPrepResult {
        var last: ByteArray? = null
        for ((side, quality) in PhotoLimits.STEPS) {
            val (w, h) = PhotoSizes.scaled(source.width, source.height, side)
            val scaled = if (w == source.width && h == source.height) source
                else Bitmap.createScaledBitmap(source, w, h, true).also { clearGainmap(it) }
            try {
                val jpeg = encodeJpeg(scaled, quality)?.let { JpegMarkers.stripForbiddenSegments(it) }
                    ?: return PhotoPrepResult.Refused(PhotoPrepFailure.NOT_A_PHOTO)
                last = jpeg
                if (!JpegMarkers.cleanOfMetadata(jpeg)) return PhotoPrepResult.Refused(PhotoPrepFailure.BAD_METADATA_SURVIVED)
                if (jpeg.size > PhotoLimits.MAX_PHOTO_BYTES) continue
                val thumb = thumbnailOf(scaled) ?: return PhotoPrepResult.Refused(PhotoPrepFailure.BAD_METADATA_SURVIVED)
                return PhotoPrepResult.Ready(PreparedPhoto(thumb + jpeg, thumb, jpeg, w, h))
            } finally {
                if (scaled !== source) scaled.recycle()
            }
        }
        // Even the smallest step is over the limit (or the last encode was): refuse rather than send it big.
        last?.let { if (it.size <= PhotoLimits.MAX_PHOTO_BYTES) return PhotoPrepResult.Refused(PhotoPrepFailure.BAD_METADATA_SURVIVED) }
        return PhotoPrepResult.Refused(PhotoPrepFailure.TOO_LARGE)
    }

    private fun thumbnailOf(source: Bitmap): ByteArray? {
        val (w, h) = PhotoSizes.scaled(source.width, source.height, PhotoLimits.THUMB_SIDE_PX)
        val thumb = if (w == source.width && h == source.height) source
            else Bitmap.createScaledBitmap(source, w, h, true).also { clearGainmap(it) }
        try {
            for (quality in PhotoSizes.THUMB_QUALITIES) {
                val jpeg = encodeJpeg(thumb, quality)?.let { JpegMarkers.stripForbiddenSegments(it) } ?: return null
                if (!JpegMarkers.cleanOfMetadata(jpeg)) return null
                if (jpeg.size <= PhotoLimits.THUMB_MAX_BYTES) return jpeg
            }
            return null
        } finally {
            if (thumb !== source) thumb.recycle()
        }
    }

    fun encodeJpeg(bitmap: Bitmap, quality: Int): ByteArray? {
        val out = ByteArrayOutputStream()
        if (!bitmap.compress(Bitmap.CompressFormat.JPEG, quality.coerceIn(1, 100), out)) return null
        return out.toByteArray()
    }

    fun applyOrientation(source: Bitmap, orientation: PhotoOrientation): Bitmap {
        if (orientation.rotateDegrees == 0 && !orientation.flipHorizontal) return source
        val matrix = Matrix()
        if (orientation.flipHorizontal) matrix.preScale(-1f, 1f)
        if (orientation.rotateDegrees != 0) matrix.postRotate(orientation.rotateDegrees.toFloat())
        return Bitmap.createBitmap(source, 0, 0, source.width, source.height, matrix, true)
            .also { clearGainmap(it) }
    }

    /** An Ultra HDR bitmap decodes with a gain map, which `compress(JPEG)` would write as a second image. */
    private fun clearGainmap(bitmap: Bitmap) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) bitmap.setGainmap(null)
    }

    /**
     * Decode a received photo for display (section 4.9): the hostile check has already passed, then bounds and
     * `inSampleSize` to about the view size, RGB_565 for thumbnails. Off the main thread; null means the words
     * "Photo cannot be shown." Every failure, including [OutOfMemoryError], becomes null.
     */
    fun decodeReceived(bytes: ByteArray, targetSidePx: Int, thumbnail: Boolean = false): Bitmap? {
        if (HostilePhoto.check(bytes) == null) return null
        return try {
            val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
            BitmapFactory.decodeByteArray(bytes, 0, bytes.size, bounds)
            if (bounds.outWidth <= 0 || bounds.outHeight <= 0) return null
            val options = BitmapFactory.Options().apply {
                inSampleSize = PhotoSizes.inSampleSizeFor(bounds.outWidth, bounds.outHeight, targetSidePx.coerceAtLeast(1))
                inPreferredConfig = if (thumbnail) Bitmap.Config.RGB_565 else Bitmap.Config.ARGB_8888
            }
            val decoded = BitmapFactory.decodeByteArray(bytes, 0, bytes.size, options) ?: return null
            if (thumbnail) decoded else toSrgbOnWhite(decoded)
        } catch (_: OutOfMemoryError) {
            null
        } catch (_: Exception) {
            null
        }
    }

    /**
     * The display copy: sRGB (a wide-gamut or Adobe profile must not be dropped by the decoder) on white, so a
     * transparent picture does not turn black. The decoded source is recycled after the copy; on any failure the
     * bounded decoded bitmap is shown as it is.
     */
    private fun toSrgbOnWhite(source: Bitmap): Bitmap {
        return try {
            val srgb = android.graphics.ColorSpace.get(android.graphics.ColorSpace.Named.SRGB)
            val copy = Bitmap.createBitmap(source.width, source.height, Bitmap.Config.ARGB_8888, true, srgb)
            val canvas = android.graphics.Canvas(copy)
            canvas.drawColor(android.graphics.Color.WHITE)
            canvas.drawBitmap(source, 0f, 0f, null)
            source.recycle()
            copy
        } catch (_: Exception) {
            source
        }
    }
}
