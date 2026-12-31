package org.estudely.pathweft

import kotlin.math.abs
import kotlin.math.hypot
import kotlin.math.max
import kotlin.math.min
import kotlin.math.roundToInt

/*
 * The pure geometry of the photo page and its editor: how a picture fits a view, how the screen maps to photo
 * pixels, the crop rules (inside the picture, never too small, Free or Square) and the single photo transform
 * (90-degree turns and a crop rectangle, with room for a small angle and mirroring later). No Android types, so
 * JVM tests check every case. The screen only draws what this model says.
 */

internal data class PhotoPoint(val x: Double, val y: Double)

internal data class PhotoRect(val left: Double, val top: Double, val right: Double, val bottom: Double) {
    val width: Double get() = right - left
    val height: Double get() = bottom - top
    val centerX: Double get() = (left + right) / 2.0
    val centerY: Double get() = (top + bottom) / 2.0

    fun translated(dx: Double, dy: Double) = PhotoRect(left + dx, top + dy, right + dx, bottom + dy)
    fun clampTo(bounds: PhotoRect): PhotoRect = PhotoRect(
        left.coerceIn(bounds.left, bounds.right), top.coerceIn(bounds.top, bounds.bottom),
        right.coerceIn(bounds.left, bounds.right), bottom.coerceIn(bounds.top, bounds.bottom),
    )
}

/** Four corners in order around a dragged area (top-left, top-right, bottom-right, bottom-left as seen). */
internal data class PhotoQuad(
    val p0: PhotoPoint, val p1: PhotoPoint, val p2: PhotoPoint, val p3: PhotoPoint,
) {
    val corners: List<PhotoPoint> get() = listOf(p0, p1, p2, p3)

    companion object {
        fun fromRect(rect: PhotoRect): PhotoQuad {
            val left = min(rect.left, rect.right)
            val right = max(rect.left, rect.right)
            val top = min(rect.top, rect.bottom)
            val bottom = max(rect.top, rect.bottom)
            return PhotoQuad(
                PhotoPoint(left, top), PhotoPoint(right, top),
                PhotoPoint(right, bottom), PhotoPoint(left, bottom),
            )
        }
    }
}

internal enum class PhotoAspect { FREE, SQUARE }

internal enum class CropHandle { NONE, MOVE, TOP_LEFT, TOP_RIGHT, BOTTOM_LEFT, BOTTOM_RIGHT, TOP, BOTTOM, LEFT, RIGHT }

/**
 * The one transform applied to the picked photo: a left-right mirror in source coordinates, 90-degree turns
 * clockwise, a small straighten angle in degrees about the oriented picture's centre (with the picture zoomed just
 * enough to cover its frame, so no empty corner ever shows), and a crop in that oriented frame.
 */
internal data class PhotoTransform(
    val turns: Int = 0,
    /** Crop in the coordinates of the photo turned by [turns] (and source-mirrored); null means the whole frame. */
    val crop: PhotoRect? = null,
    /** Left-right flip of the source before the quarter turns. */
    val mirror: Boolean = false,
    /** Clockwise straighten angle in degrees, clamped to -45..45. */
    val straighten: Double = 0.0,
) {
    val normalizedTurns: Int get() = ((turns % 4) + 4) % 4
    val normalizedStraighten: Double get() = clampStraighten(straighten)
}

/** The straighten slider limits, shared by the model, the slider and the plan. */
internal const val PHOTO_MAX_STRAIGHTEN = 45.0

internal fun clampStraighten(degrees: Double): Double {
    if (degrees.isNaN()) return 0.0
    val clamped = degrees.coerceIn(-PHOTO_MAX_STRAIGHTEN, PHOTO_MAX_STRAIGHTEN)
    return if (abs(clamped) < 1e-9) 0.0 else clamped
}

internal enum class PhotoShape { ARROW, CIRCLE, BOX }

/** The drawing and text colours (five, chosen to read on most photos). ARGB, no Android types. */
internal enum class PhotoInk(val argb: Int) {
    WHITE(0xFFFFFFFF.toInt()),
    BLACK(0xFF111111.toInt()),
    RED(0xFFE53935.toInt()),
    ORANGE(0xFFFF8A00.toInt()),
    BLUE(0xFF1E88E5.toInt()),
}

internal enum class PhotoStrokeWidth { THIN, THICK }

/** One edit of the photo, in source photo coordinates. The sealed list is open for more kinds later. */
internal sealed interface PhotoOp {
    /** A freehand pen stroke; one point is a dot. Width is resolved from the photo size at draw time. */
    data class Draw(val points: List<PhotoPoint>, val color: PhotoInk, val width: PhotoStrokeWidth) : PhotoOp
    /** A line of text centred on [at]; [size] is the font size in source pixels. */
    data class Text(val text: String, val at: PhotoPoint, val color: PhotoInk, val size: Double) : PhotoOp
    /** A solid black hide brush stroke over a face or number; burnt into pixels, never reversible. */
    data class HidePaint(val points: List<PhotoPoint>, val width: Double) : PhotoOp
    /** A solid black hide box: four source corners mapped from the dragged output rectangle. */
    data class HideBox(val quad: PhotoQuad) : PhotoOp {
        constructor(rect: PhotoRect) : this(PhotoQuad.fromRect(rect))
    }
    /** An arrow ([from] to [to]) or a box/ellipse kept as [quad], the four corners dragged in output space. */
    data class Shape(
        val kind: PhotoShape, val from: PhotoPoint, val to: PhotoPoint,
        val color: PhotoInk, val width: PhotoStrokeWidth,
        val quad: PhotoQuad? = null,
    ) : PhotoOp
}

internal data class PhotoEditState(
    val transform: PhotoTransform = PhotoTransform(),
    val ops: List<PhotoOp> = emptyList(),
) {
    val hasEdits: Boolean get() =
        transform.normalizedTurns != 0 || transform.crop != null || transform.mirror ||
            transform.normalizedStraighten != 0.0 || ops.isNotEmpty()
}

/** Undo history: every committed step can be undone, Reset clears both the edits and the history. */
internal data class PhotoHistory(
    val current: PhotoEditState = PhotoEditState(),
    val past: List<PhotoEditState> = emptyList(),
) {
    val canUndo: Boolean get() = past.isNotEmpty()

    fun commit(next: PhotoEditState): PhotoHistory {
        if (next == current) return this
        return PhotoHistory(next, (past + current).takeLast(MAX_STEPS))
    }

    fun undo(): PhotoHistory =
        if (past.isEmpty()) this else PhotoHistory(past.last(), past.dropLast(1))

    /** Reset is itself one undoable step, so a mistaken Reset can always be taken back. */
    fun reset(): PhotoHistory = commit(PhotoEditState())

    companion object {
        const val MAX_STEPS = 50
    }
}

internal object PhotoGeometry {
    private const val EPS = 1e-6

    /** The rectangle a [contentW] by [contentH] picture fills inside a [viewW] by [viewH] view without cropping it. */
    fun fit(contentW: Double, contentH: Double, viewW: Double, viewH: Double): PhotoRect {
        if (contentW <= 0.0 || contentH <= 0.0 || viewW <= 0.0 || viewH <= 0.0) return PhotoRect(0.0, 0.0, 0.0, 0.0)
        val scale = min(viewW / contentW, viewH / contentH)
        val w = contentW * scale
        val h = contentH * scale
        val left = (viewW - w) / 2.0
        val top = (viewH - h) / 2.0
        return PhotoRect(left, top, left + w, top + h)
    }

    /** A point in view pixels to photo pixels under [fit]; can lie outside the photo during a drag. */
    fun viewToPhoto(viewX: Double, viewY: Double, fit: PhotoRect, photoW: Double, photoH: Double): PhotoPoint {
        if (photoW <= 0.0 || photoH <= 0.0 || fit.width <= 0.0 || fit.height <= 0.0) return PhotoPoint(0.0, 0.0)
        val sx = fit.width / photoW
        val sy = fit.height / photoH
        return PhotoPoint((viewX - fit.left) / sx, (viewY - fit.top) / sy)
    }

    /** A photo point in pixels to view pixels under [fit]. */
    fun photoToView(px: Double, py: Double, fit: PhotoRect, photoW: Double, photoH: Double): PhotoPoint {
        if (photoW <= 0.0 || photoH <= 0.0) return PhotoPoint(fit.left, fit.top)
        val sx = fit.width / photoW
        val sy = fit.height / photoH
        return PhotoPoint(fit.left + px * sx, fit.top + py * sy)
    }

    /** The size after [turns] clockwise quarter turns. */
    fun rotatedSize(width: Double, height: Double, turns: Int): Pair<Double, Double> =
        if ((((turns % 4) + 4) % 4) % 2 == 1) height to width else width to height

    /** The whole turned photo, from (0, 0). */
    fun fullBounds(sourceW: Double, sourceH: Double, turns: Int): PhotoRect {
        val (w, h) = rotatedSize(sourceW, sourceH, turns)
        return PhotoRect(0.0, 0.0, w, h)
    }

    /** A crop on the photo before a clockwise 90-degree turn, moved to the turned photo. */
    fun rotateRectClockwise(rect: PhotoRect, rotatedWidth: Double, rotatedHeight: Double): PhotoRect =
        PhotoRect(rotatedHeight - rect.bottom, rect.left, rotatedHeight - rect.top, rect.right)

    /** A point on the photo before a clockwise 90-degree turn, moved to the turned photo. */
    fun rotatePointClockwise(point: PhotoPoint, rotatedWidth: Double, rotatedHeight: Double): PhotoPoint =
        PhotoPoint(rotatedHeight - point.y, point.x)

    /** The smallest crop side allowed: a few percent of the short side, never more than the photo itself. */
    fun minCropSide(width: Double, height: Double): Double {
        val shortSide = min(width, height)
        if (shortSide <= 0.0) return 0.0
        return max(1.0, min(max(32.0, 0.05 * shortSide), shortSide))
    }

    /** Make [rect] valid inside [bounds] and at least [minSide] on both sides. */
    fun clampCrop(rect: PhotoRect, bounds: PhotoRect, minSide: Double): PhotoRect {
        val bw = bounds.width
        val bh = bounds.height
        val minS = minSide.coerceAtMost(min(bw, bh))
        var left = min(rect.left, rect.right)
        var right = max(rect.left, rect.right)
        var top = min(rect.top, rect.bottom)
        var bottom = max(rect.top, rect.bottom)
        // First keep the requested position, then enforce the smallest size inside the bounds.
        left = left.coerceIn(bounds.left, bounds.right)
        right = right.coerceIn(bounds.left, bounds.right)
        top = top.coerceIn(bounds.top, bounds.bottom)
        bottom = bottom.coerceIn(bounds.top, bounds.bottom)
        if (right - left < minS) {
            val mid = (left + right) / 2.0
            left = (mid - minS / 2.0).coerceIn(bounds.left, bounds.right - minS)
            right = left + minS
        }
        if (bottom - top < minS) {
            val mid = (top + bottom) / 2.0
            top = (mid - minS / 2.0).coerceIn(bounds.top, bounds.bottom - minS)
            bottom = top + minS
        }
        return PhotoRect(left, top, right, bottom)
    }

    /** The largest selection with [aspect] that fits inside [bounds], centred. */
    fun resetCrop(bounds: PhotoRect, aspect: PhotoAspect): PhotoRect {
        if (aspect == PhotoAspect.FREE) return bounds
        val side = min(bounds.width, bounds.height)
        return centredRect(bounds.centerX, bounds.centerY, side, side, bounds)
    }

    /** [rect] made square (in photo pixels) inside [bounds], keeping its centre where it can. */
    fun toSquare(rect: PhotoRect, bounds: PhotoRect, minSide: Double): PhotoRect {
        val maxSide = min(bounds.width, bounds.height)
        val minS = minSide.coerceAtMost(maxSide)
        val side = max(minS, min(rect.width, rect.height)).coerceAtMost(maxSide)
        return centredRect(rect.centerX, rect.centerY, side, side, bounds)
    }

    private fun centredRect(cx: Double, cy: Double, w: Double, h: Double, bounds: PhotoRect): PhotoRect {
        val left = (cx - w / 2.0).coerceIn(bounds.left, bounds.right - w)
        val top = (cy - h / 2.0).coerceIn(bounds.top, bounds.bottom - h)
        return PhotoRect(left, top, left + w, top + h)
    }

    /**
     * Drag a crop handle by (dx, dy) photo pixels from [start]. The result never leaves [bounds], never gets
     * smaller than [minSide], and with SQUARE stays square. Corner handles move both sides from the opposite
     * corner; edge handles move that side only (square edges keep the opposite edge and the middle of the other
     * side); MOVE slides the whole frame.
     */
    fun dragCrop(
        start: PhotoRect, bounds: PhotoRect, handle: CropHandle, dx: Double, dy: Double,
        aspect: PhotoAspect, minSide: Double,
    ): PhotoRect {
        val minS = minSide.coerceAtMost(min(bounds.width, bounds.height))
        val base = clampCrop(start, bounds, minS)
        if (handle == CropHandle.NONE) return base
        if (handle == CropHandle.MOVE) {
            val left = (base.left + dx).coerceIn(bounds.left, bounds.right - base.width)
            val top = (base.top + dy).coerceIn(bounds.top, bounds.bottom - base.height)
            return PhotoRect(left, top, left + base.width, top + base.height)
        }
        val movesLeft = handle == CropHandle.LEFT || handle == CropHandle.TOP_LEFT || handle == CropHandle.BOTTOM_LEFT
        val movesRight = handle == CropHandle.RIGHT || handle == CropHandle.TOP_RIGHT || handle == CropHandle.BOTTOM_RIGHT
        val movesTop = handle == CropHandle.TOP || handle == CropHandle.TOP_LEFT || handle == CropHandle.TOP_RIGHT
        val movesBottom = handle == CropHandle.BOTTOM || handle == CropHandle.BOTTOM_LEFT || handle == CropHandle.BOTTOM_RIGHT
        if (aspect == PhotoAspect.FREE) {
            val left = if (movesLeft) (base.left + dx).coerceIn(bounds.left, base.right - minS) else base.left
            val right = if (movesRight) (base.right + dx).coerceIn(base.left + minS, bounds.right) else base.right
            val top = if (movesTop) (base.top + dy).coerceIn(bounds.top, base.bottom - minS) else base.top
            val bottom = if (movesBottom) (base.bottom + dy).coerceIn(base.top + minS, bounds.bottom) else base.bottom
            return PhotoRect(left, top, right, bottom)
        }
        val corner = (movesLeft != movesRight) && (movesTop != movesBottom)
        if (corner) {
            val anchorX = if (movesLeft) base.right else base.left
            val anchorY = if (movesTop) base.bottom else base.top
            val dirX = if (movesLeft) -1.0 else 1.0
            val dirY = if (movesTop) -1.0 else 1.0
            val maxX = if (dirX > 0) bounds.right - anchorX else anchorX - bounds.left
            val maxY = if (dirY > 0) bounds.bottom - anchorY else anchorY - bounds.top
            val maxSide = min(maxX, maxY)
            val minS2 = minS.coerceAtMost(maxSide)
            val draggedX = (if (movesLeft) base.left else base.right) + dx
            val draggedY = (if (movesTop) base.top else base.bottom) + dy
            // Direction from the fixed anchor to the dragged corner; dragging past the anchor shrinks to minSide.
            val wantedX = max(0.0, (draggedX - anchorX) * dirX)
            val wantedY = max(0.0, (draggedY - anchorY) * dirY)
            val wanted = max(wantedX, wantedY)
            val side = wanted.coerceIn(minS2, maxSide)
            val x = anchorX + dirX * side
            val y = anchorY + dirY * side
            return PhotoRect(min(anchorX, x), min(anchorY, y), max(anchorX, x), max(anchorY, y))
        }
        // A square edge: the opposite edge stays, the other dimension stays centred on the selection's middle.
        if (movesLeft || movesRight) {
            val anchorX = if (movesLeft) base.right else base.left
            val maxX = if (movesLeft) anchorX - bounds.left else bounds.right - anchorX
            val maxY = 2.0 * min(base.centerY - bounds.top, bounds.bottom - base.centerY)
            val maxSide = min(maxX, maxY)
            val minS2 = minS.coerceAtMost(maxSide)
            val dirX = if (movesLeft) -1.0 else 1.0
            val draggedX = (if (movesLeft) base.left else base.right) + dx
            val wanted = max(0.0, (draggedX - anchorX) * dirX)
            val side = wanted.coerceIn(minS2, maxSide)
            val x = anchorX + (if (movesLeft) -side else side)
            val top = (base.centerY - side / 2.0).coerceIn(bounds.top, bounds.bottom - side)
            return PhotoRect(min(anchorX, x), top, max(anchorX, x), top + side)
        }
        val anchorY = if (movesTop) base.bottom else base.top
        val maxY = if (movesTop) anchorY - bounds.top else bounds.bottom - anchorY
        val maxX = 2.0 * min(base.centerX - bounds.left, bounds.right - base.centerX)
        val maxSide = min(maxX, maxY)
        val minS2 = minS.coerceAtMost(maxSide)
        val dirY = if (movesTop) -1.0 else 1.0
        val draggedY = (if (movesTop) base.top else base.bottom) + dy
        val wanted = max(0.0, (draggedY - anchorY) * dirY)
        val side = wanted.coerceIn(minS2, maxSide)
        val y = anchorY + (if (movesTop) -side else side)
        val left = (base.centerX - side / 2.0).coerceIn(bounds.left, bounds.right - side)
        return PhotoRect(left, min(anchorY, y), left + side, max(anchorY, y))
    }

    /** Which handle is under a photo point, within [tolerance] photo pixels of a corner or edge. */
    fun hitCrop(rect: PhotoRect, x: Double, y: Double, tolerance: Double): CropHandle {
        val nearLeft = abs(x - rect.left) <= tolerance
        val nearRight = abs(x - rect.right) <= tolerance
        val nearTop = abs(y - rect.top) <= tolerance
        val nearBottom = abs(y - rect.bottom) <= tolerance
        val withinX = x >= rect.left - tolerance && x <= rect.right + tolerance
        val withinY = y >= rect.top - tolerance && y <= rect.bottom + tolerance
        if (nearLeft && nearTop) return CropHandle.TOP_LEFT
        if (nearRight && nearTop) return CropHandle.TOP_RIGHT
        if (nearLeft && nearBottom) return CropHandle.BOTTOM_LEFT
        if (nearRight && nearBottom) return CropHandle.BOTTOM_RIGHT
        if (nearTop && withinX) return CropHandle.TOP
        if (nearBottom && withinX) return CropHandle.BOTTOM
        if (nearLeft && withinY) return CropHandle.LEFT
        if (nearRight && withinY) return CropHandle.RIGHT
        if (x >= rect.left && x <= rect.right && y >= rect.top && y <= rect.bottom) return CropHandle.MOVE
        return CropHandle.NONE
    }

    fun cropEquals(a: PhotoRect, b: PhotoRect): Boolean =
        abs(a.left - b.left) <= EPS && abs(a.top - b.top) <= EPS &&
            abs(a.right - b.right) <= EPS && abs(a.bottom - b.bottom) <= EPS

    /** The crop of [state] inside the turned photo, never outside it. */
    fun cropInBounds(state: PhotoEditState, sourceW: Int, sourceH: Int): PhotoRect {
        val turns = state.transform.normalizedTurns
        val bounds = fullBounds(sourceW.toDouble(), sourceH.toDouble(), turns)
        val minS = minCropSide(bounds.width, bounds.height)
        val rect = state.transform.crop ?: return bounds
        return clampCrop(rect, bounds, minS)
    }

    /** The size of the edited photo in pixels (after the transform). */
    fun editedSize(state: PhotoEditState, sourceW: Int, sourceH: Int): Pair<Int, Int> {
        val rect = cropInBounds(state, sourceW, sourceH)
        return max(1, rect.width.roundToInt()) to max(1, rect.height.roundToInt())
    }

    /** A clockwise 90-degree turn of the whole edit: crop, mirror and straighten stay with the picture. */
    fun rotateClockwise(state: PhotoEditState, sourceW: Int, sourceH: Int): PhotoEditState {
        val oldTurns = state.transform.normalizedTurns
        val (rw, rh) = rotatedSize(sourceW.toDouble(), sourceH.toDouble(), oldTurns)
        val oldCrop = state.transform.crop
        val newCrop = oldCrop?.let { rotateRectClockwise(it, rw, rh) }
        val straighten = state.transform.normalizedStraighten
        return state.copy(
            transform = state.transform.copy(
                turns = (oldTurns + 1) % 4, crop = newCrop, straighten = straighten,
            ),
        )
    }

    /**
     * Left-right flip of the whole displayed edit: the crop mirrors in the oriented frame, the straighten angle
     * changes sign (a mirror conjugates a rotation) and the source mirror toggles. With an odd number of quarter
     * turns a source horizontal flip is a vertical flip on screen, so two extra quarter turns keep the button a
     * true left-right flip of what the user sees.
     */
    fun mirrorTransform(state: PhotoEditState, sourceW: Int, sourceH: Int): PhotoEditState {
        val t = state.transform
        val oldTurns = t.normalizedTurns
        val (rw, rh) = rotatedSize(sourceW.toDouble(), sourceH.toDouble(), oldTurns)
        val newTurns = if (oldTurns % 2 == 1) (oldTurns + 2) % 4 else oldTurns
        val newCrop = t.crop?.let {
            PhotoRect(rw - it.right, it.top, rw - it.left, it.bottom)
        }
        val next = t.copy(
            turns = newTurns, crop = newCrop, mirror = !t.mirror,
            straighten = clampStraighten(-t.normalizedStraighten),
        )
        return state.copy(transform = next)
    }

    /** Set the straighten angle (clamped -45..45) of the whole edit; crop stays in its oriented frame. */
    fun withStraighten(state: PhotoEditState, degrees: Double): PhotoEditState =
        state.copy(transform = state.transform.copy(straighten = clampStraighten(degrees)))

    /** Done in the crop tool: keep [draft] when it really crops, or null when it is the whole turned photo. */
    fun withCrop(state: PhotoEditState, draft: PhotoRect, sourceW: Int, sourceH: Int): PhotoEditState {
        val turns = state.transform.normalizedTurns
        val bounds = fullBounds(sourceW.toDouble(), sourceH.toDouble(), turns)
        val minS = minCropSide(bounds.width, bounds.height)
        val clamped = clampCrop(draft, bounds, minS)
        val edges = 0.5
        val whole = abs(clamped.left - bounds.left) < edges && abs(clamped.top - bounds.top) < edges &&
            abs(clamped.right - bounds.right) < edges && abs(clamped.bottom - bounds.bottom) < edges
        return state.copy(transform = state.transform.copy(turns = turns, crop = if (whole) null else clamped))
    }

    /**
     * A dragged arrow from two source points, both clamped to the photo; null when too small. Boxes and ellipses
     * dragged on the page use [shapeFromOutputDrag] so their corners stay exact at any straighten angle.
     */
    fun shapeFrom(
        kind: PhotoShape, a: PhotoPoint, b: PhotoPoint, sourceW: Double, sourceH: Double,
        widthPx: Double, color: PhotoInk = PhotoInk.WHITE, width: PhotoStrokeWidth = PhotoStrokeWidth.THIN,
    ): PhotoOp.Shape? {
        if (sourceW <= 0.0 || sourceH <= 0.0) return null
        val from = PhotoPoint(a.x.coerceIn(0.0, sourceW), a.y.coerceIn(0.0, sourceH))
        val to = PhotoPoint(b.x.coerceIn(0.0, sourceW), b.y.coerceIn(0.0, sourceH))
        val minSize = max(1.0, widthPx * 0.25)
        when (kind) {
            PhotoShape.ARROW -> {
                val visible = abs(to.x - from.x) >= minSize || abs(to.y - from.y) >= minSize
                if (!visible) return null
                return PhotoOp.Shape(kind, from, to, color, width)
            }
            PhotoShape.CIRCLE, PhotoShape.BOX -> {
                val rect = PhotoRect(
                    min(from.x, to.x), min(from.y, to.y), max(from.x, to.x), max(from.y, to.y),
                )
                if (rect.width < minSize || rect.height < minSize) return null
                val quad = PhotoQuad.fromRect(rect)
                return PhotoOp.Shape(kind, quad.p0, quad.p2, color, width, quad)
            }
        }
    }

    /** The zoom that makes the whole oriented frame covered after a [degrees] turn around its centre. */
    fun straightenZoom(width: Double, height: Double, degrees: Double): Double {
        val deg = clampStraighten(degrees)
        if (width <= 0.0 || height <= 0.0 || abs(deg) < 1e-9) return 1.0
        val rad = Math.toRadians(deg)
        val c = abs(kotlin.math.cos(rad))
        val s = abs(kotlin.math.sin(rad))
        val zx = (width * c + height * s) / width
        val zy = (width * s + height * c) / height
        return max(1.0, max(zx, zy))
    }

    /** Reset in the crop tool or the page: back to the picked photo with no edits. */
    fun reset(state: PhotoEditState): PhotoEditState = PhotoEditState()

    /** Pen stroke width in source pixels: two clear sizes that look the same at any resolution. */
    fun strokeWidthPx(style: PhotoStrokeWidth, sourceW: Double, sourceH: Double): Double {
        val longSide = max(sourceW, sourceH)
        return when (style) {
            PhotoStrokeWidth.THIN -> max(1.0, longSide * 0.006)
            PhotoStrokeWidth.THICK -> max(2.0, longSide * 0.02)
        }
    }

    /** The hide brush covers about a seventh of the short side, so one pass can cover a face or a number. */
    fun hideBrushWidth(sourceW: Double, sourceH: Double): Double {
        val shortSide = min(sourceW, sourceH)
        val longSide = max(sourceW, sourceH)
        if (shortSide <= 0.0) return 1.0
        return max(1.0, min(shortSide * 0.14, longSide))
    }

    fun minTextSize(sourceW: Double, sourceH: Double): Double {
        val shortSide = min(sourceW, sourceH)
        val longSide = max(sourceW, sourceH)
        if (shortSide <= 0.0) return 1.0
        return max(1.0, min(shortSide * 0.02, longSide))
    }

    fun maxTextSize(sourceW: Double, sourceH: Double): Double {
        val longSide = max(sourceW, sourceH)
        if (longSide <= 0.0) return 1.0
        return max(minTextSize(sourceW, sourceH), longSide * 0.5)
    }

    fun defaultTextSize(sourceW: Double, sourceH: Double): Double {
        val shortSide = min(sourceW, sourceH)
        val wanted = if (shortSide > 0.0) shortSide * 0.10 else 1.0
        return clampTextSize(wanted, sourceW, sourceH)
    }

    fun clampTextSize(size: Double, sourceW: Double, sourceH: Double): Double =
        size.coerceIn(minTextSize(sourceW, sourceH), maxTextSize(sourceW, sourceH))

    /** A dragged hide box from two source points on an unstraightened photo; legacy source-axis helper. */
    fun hideBoxFrom(a: PhotoPoint, b: PhotoPoint, sourceW: Double, sourceH: Double): PhotoRect? {
        if (sourceW <= 0.0 || sourceH <= 0.0) return null
        val left = min(a.x, b.x).coerceIn(0.0, sourceW)
        val right = max(a.x, b.x).coerceIn(0.0, sourceW)
        val top = min(a.y, b.y).coerceIn(0.0, sourceH)
        val bottom = max(a.y, b.y).coerceIn(0.0, sourceH)
        if (right - left < 1.0 || bottom - top < 1.0) return null
        return PhotoRect(left, top, right, bottom)
    }

    /** A view point in output photo pixels (crop applied, turns/mirror/straighten applied). */
    fun viewToOutput(
        viewX: Double, viewY: Double, fit: PhotoRect, outputW: Double, outputH: Double, clampToPhoto: Boolean,
    ): PhotoPoint {
        if (fit.width <= 0.0 || fit.height <= 0.0 || outputW <= 0.0 || outputH <= 0.0) {
            return PhotoPoint(0.0, 0.0)
        }
        var u = (viewX - fit.left) / fit.width * outputW
        var v = (viewY - fit.top) / fit.height * outputH
        if (clampToPhoto) {
            u = u.coerceIn(0.0, outputW)
            v = v.coerceIn(0.0, outputH)
        }
        return PhotoPoint(u, v)
    }

    /**
     * The dragged rectangle as seen in output pixels: both drag corners are clamped to the output first, then the
     * size is checked in output axes (never in a tilted source frame). Null when too small to be a real drag.
     */
    fun outputDragRect(
        a: PhotoPoint, b: PhotoPoint, outputW: Double, outputH: Double, minSize: Double,
    ): PhotoRect? {
        if (outputW <= 0.0 || outputH <= 0.0) return null
        val ax = a.x.coerceIn(0.0, outputW)
        val ay = a.y.coerceIn(0.0, outputH)
        val bx = b.x.coerceIn(0.0, outputW)
        val by = b.y.coerceIn(0.0, outputH)
        val left = min(ax, bx)
        val right = max(ax, bx)
        val top = min(ay, by)
        val bottom = max(ay, by)
        val need = max(0.0, minSize)
        if (right - left < need || bottom - top < need) return null
        return PhotoRect(left, top, right, bottom)
    }

    /** Map the four corners of a dragged output rectangle back to the source photo, order kept. */
    fun sourceQuadFromOutputRect(
        rect: PhotoRect, sourceW: Int, sourceH: Int, transform: PhotoTransform,
    ): PhotoQuad {
        val plan = PhotoRenderPlan.of(sourceW, sourceH, PhotoEditState(transform), 1.0)
        val c0 = PhotoRenderPlan.unmapPoint(plan, rect.left, rect.top)
        val c1 = PhotoRenderPlan.unmapPoint(plan, rect.right, rect.top)
        val c2 = PhotoRenderPlan.unmapPoint(plan, rect.right, rect.bottom)
        val c3 = PhotoRenderPlan.unmapPoint(plan, rect.left, rect.bottom)
        return PhotoQuad(c0, c1, c2, c3)
    }

    /** A hide box dragged in output pixels, stored as the four source corners; the same function the touch code uses. */
    fun hideBoxFromOutputDrag(
        a: PhotoPoint, b: PhotoPoint, outputW: Double, outputH: Double,
        sourceW: Int, sourceH: Int, transform: PhotoTransform, minSize: Double = 1.0,
    ): PhotoOp.HideBox? {
        if (sourceW <= 0 || sourceH <= 0) return null
        val rect = outputDragRect(a, b, outputW, outputH, minSize) ?: return null
        return PhotoOp.HideBox(sourceQuadFromOutputRect(rect, sourceW, sourceH, transform))
    }

    /** The scale from source pixels to output pixels for one transform (includes straighten cover zoom). */
    fun outputScale(sourceW: Int, sourceH: Int, transform: PhotoTransform): Double {
        val v = PhotoRenderPlan.of(sourceW, sourceH, PhotoEditState(transform), 1.0).values
        return hypot(v[0], v[3]).coerceAtLeast(1e-6)
    }

    /**
     * A box or ellipse dragged in output pixels: clamp and size-check the drag as seen first, then map all four
     * corners to source so the drawn area stays exact at any straighten angle and through later edits.
     */
    fun shapeFromOutputDrag(
        kind: PhotoShape, a: PhotoPoint, b: PhotoPoint, outputW: Double, outputH: Double,
        sourceW: Int, sourceH: Int, transform: PhotoTransform, widthPxSource: Double,
        color: PhotoInk, width: PhotoStrokeWidth,
    ): PhotoOp.Shape? {
        if (sourceW <= 0 || sourceH <= 0) return null
        if (kind == PhotoShape.ARROW) return null
        val visualWidth = widthPxSource * outputScale(sourceW, sourceH, transform)
        val minSize = max(1.0, visualWidth * 0.25)
        val rect = outputDragRect(a, b, outputW, outputH, minSize) ?: return null
        val quad = sourceQuadFromOutputRect(rect, sourceW, sourceH, transform)
        return PhotoOp.Shape(kind, quad.p0, quad.p2, color, width, quad)
    }

    /** The margin every hide box is grown outward by, at least one target pixel; same for preview, send and tests. */
    fun hideMargin(sourceW: Int, sourceH: Int, map: DoubleArray): Double {
        val scale = hypot(map[0], map[3]).coerceAtLeast(1e-6)
        val targetLong = max(sourceW * scale, sourceH * scale)
        return max(1.0, targetLong / PhotoLimits.THUMB_SIDE_PX)
    }

    /**
     * The exact filled quadrilateral the renderer paints for a HideBox: the four source corners mapped through
     * [map], then every edge shifted outward by [margin] (adjacent edges meet at mitred corners). Shared with
     * the tests so coverage is checked against the real painted shape.
     */
    fun hidePaintedPolygon(quad: PhotoQuad, map: DoubleArray, margin: Double): List<PhotoPoint> {
        fun mappedPoint(p: PhotoPoint) = PhotoPoint(
            map[0] * p.x + map[1] * p.y + map[2],
            map[3] * p.x + map[4] * p.y + map[5],
        )
        val pts = quad.corners.map { mappedPoint(it) }
        val n = pts.size
        var area = 0.0
        for (i in 0 until n) {
            val p = pts[i]
            val q = pts[(i + 1) % n]
            area += p.x * q.y - q.x * p.y
        }
        if (abs(area) < 1e-12) return pts
        val cx = pts.sumOf { it.x } / n
        val cy = pts.sumOf { it.y } / n
        val normals = Array(n) { i ->
            val p = pts[i]
            val q = pts[(i + 1) % n]
            val ex = q.x - p.x
            val ey = q.y - p.y
            val len = hypot(ex, ey)
            if (len < 1e-12) {
                PhotoPoint(0.0, 0.0)
            } else {
                var nx = -ey / len
                var ny = ex / len
                val mx = (p.x + q.x) / 2.0
                val my = (p.y + q.y) / 2.0
                if (nx * (cx - mx) + ny * (cy - my) > 0.0) {
                    nx = -nx
                    ny = -ny
                }
                PhotoPoint(nx, ny)
            }
        }
        val offset = Array(n) { i ->
            val p = pts[i]
            val normal = normals[i]
            PhotoPoint(p.x + normal.x * margin, p.y + normal.y * margin)
        }
        val out = ArrayList<PhotoPoint>(n)
        for (i in 0 until n) {
            val prev = (i + n - 1) % n
            val dPrev = PhotoPoint(pts[i].x - pts[prev].x, pts[i].y - pts[prev].y)
            val next = (i + 1) % n
            val dCur = PhotoPoint(pts[next].x - pts[i].x, pts[next].y - pts[i].y)
            val denom = dPrev.x * dCur.y - dPrev.y * dCur.x
            if (abs(denom) < 1e-12) {
                out += offset[i]
            } else {
                val diff = PhotoPoint(offset[i].x - offset[prev].x, offset[i].y - offset[prev].y)
                val t = (diff.x * dCur.y - diff.y * dCur.x) / denom
                out += PhotoPoint(offset[prev].x + dPrev.x * t, offset[prev].y + dPrev.y * t)
            }
        }
        return out
    }

    /** A source point in the edited output (crop applied, turns applied), at full output pixels. */
    fun outputPoint(point: PhotoPoint, sourceW: Int, sourceH: Int, transform: PhotoTransform): PhotoPoint {
        val plan = PhotoRenderPlan.of(sourceW, sourceH, PhotoEditState(transform), 1.0)
        return PhotoRenderPlan.mapPoint(plan, point.x, point.y)
    }

    /** The inverse of [outputPoint]: an edited output point back to source photo pixels. */
    fun outputToSource(point: PhotoPoint, sourceW: Int, sourceH: Int, transform: PhotoTransform): PhotoPoint {
        val plan = PhotoRenderPlan.of(sourceW, sourceH, PhotoEditState(transform), 1.0)
        return PhotoRenderPlan.unmapPoint(plan, point.x, point.y)
    }

    /** Keep a text anchor's output point inside the edited photo, so text can never be dragged lost. */
    fun clampTextAnchor(at: PhotoPoint, sourceW: Int, sourceH: Int, transform: PhotoTransform): PhotoPoint {
        val plan = PhotoRenderPlan.of(sourceW, sourceH, PhotoEditState(transform), 1.0)
        val out = PhotoRenderPlan.mapPoint(plan, at.x, at.y)
        val clamped = PhotoPoint(
            out.x.coerceIn(0.0, plan.outWidth.toDouble()),
            out.y.coerceIn(0.0, plan.outHeight.toDouble()),
        )
        return outputToSource(clamped, sourceW, sourceH, transform)
    }

    /**
     * Keep the whole text box ([halfWSource] x [halfHSource] source pixels around [at]) inside the edited output
     * picture: move it back by the least amount needed, or centre it on an axis where it is wider than the
     * picture. So a long line or a big size can never be dragged or grown lost outside the picture.
     */
    fun clampTextBox(
        at: PhotoPoint, halfWSource: Double, halfHSource: Double,
        sourceW: Int, sourceH: Int, transform: PhotoTransform,
    ): PhotoPoint {
        val plan = PhotoRenderPlan.of(sourceW, sourceH, PhotoEditState(transform), 1.0)
        val corners = listOf(
            PhotoRenderPlan.mapPoint(plan, at.x - halfWSource, at.y - halfHSource),
            PhotoRenderPlan.mapPoint(plan, at.x + halfWSource, at.y - halfHSource),
            PhotoRenderPlan.mapPoint(plan, at.x + halfWSource, at.y + halfHSource),
            PhotoRenderPlan.mapPoint(plan, at.x - halfWSource, at.y + halfHSource),
        )
        val minX = corners.minOf { it.x }
        val maxX = corners.maxOf { it.x }
        val minY = corners.minOf { it.y }
        val maxY = corners.maxOf { it.y }
        val outW = plan.outWidth.toDouble()
        val outH = plan.outHeight.toDouble()
        val boxW = maxX - minX
        val boxH = maxY - minY
        val dx = when {
            boxW >= outW -> outW / 2.0 - (minX + maxX) / 2.0
            minX < 0.0 -> -minX
            maxX > outW -> outW - maxX
            else -> 0.0
        }
        val dy = when {
            boxH >= outH -> outH / 2.0 - (minY + maxY) / 2.0
            minY < 0.0 -> -minY
            maxY > outH -> outH - maxY
            else -> 0.0
        }
        if (dx == 0.0 && dy == 0.0) return at
        val out = PhotoRenderPlan.mapPoint(plan, at.x, at.y)
        return outputToSource(PhotoPoint(out.x + dx, out.y + dy), sourceW, sourceH, transform)
    }

    /**
     * The matrix `a b tx d e ty` mapping source photo pixels to view pixels: the transform (turns and crop) to
     * logical output pixels, then the fitted rectangle on screen. The same plan maps what is drawn on screen and
     * what is drawn on the full-size bitmap at Send.
     */
    fun sourceToViewMatrix(
        sourceW: Int, sourceH: Int, transform: PhotoTransform,
        outputW: Double, outputH: Double, fit: PhotoRect,
    ): DoubleArray {
        if (outputW <= 0.0 || outputH <= 0.0 || fit.width <= 0.0 || fit.height <= 0.0) {
            return doubleArrayOf(1.0, 0.0, 0.0, 0.0, 1.0, 0.0)
        }
        val plan = PhotoRenderPlan.of(sourceW, sourceH, PhotoEditState(transform), 1.0)
        val sx = fit.width / outputW
        val sy = fit.height / outputH
        val v = plan.values
        return doubleArrayOf(
            v[0] * sx, v[1] * sx, fit.left + v[2] * sx,
            v[3] * sy, v[4] * sy, fit.top + v[5] * sy,
        )
    }

    /** A view point to source photo pixels for a gesture; optionally clamped to the fitted photo area. */
    fun viewToSource(
        viewX: Double, viewY: Double, fit: PhotoRect, outputW: Double, outputH: Double,
        transform: PhotoTransform, sourceW: Int, sourceH: Int, clampToPhoto: Boolean,
    ): PhotoPoint {
        if (fit.width <= 0.0 || fit.height <= 0.0 || outputW <= 0.0 || outputH <= 0.0) {
            return PhotoPoint(0.0, 0.0)
        }
        val out = viewToOutput(viewX, viewY, fit, outputW, outputH, clampToPhoto)
        return outputToSource(out, sourceW, sourceH, transform)
    }
}

/** The operation-list helpers: immutable additions and replacements keep the list small and testable. */
internal fun PhotoEditState.withOp(op: PhotoOp): PhotoEditState = copy(ops = ops + op)

internal fun PhotoEditState.withOpReplaced(index: Int, op: PhotoOp): PhotoEditState {
    if (index !in ops.indices) return this
    val next = ops.toMutableList()
    next[index] = op
    return copy(ops = next)
}

/**
 * The affine map from source pixels to output pixels (and output size) for one transform, at [scale] (1.0 is
 * full size). Output is the turned photo cut to the crop, so crop and rotation are applied in one step.
 */
internal data class PhotoRenderSpec(
    val outWidth: Int, val outHeight: Int,
    /** The six values `a b tx d e ty` of the matrix. */
    val values: DoubleArray,
)

/** A 2D affine map `a b tx d e ty` (no Android types). */
internal data class PhotoAffine(
    val a: Double, val b: Double, val tx: Double,
    val d: Double, val e: Double, val ty: Double,
) {
    fun apply(x: Double, y: Double) = PhotoPoint(a * x + b * y + tx, d * x + e * y + ty)

    /** This map applied after [other]: this(other(p)). */
    fun after(other: PhotoAffine) = PhotoAffine(
        a * other.a + b * other.d, a * other.b + b * other.e, a * other.tx + b * other.ty + tx,
        d * other.a + e * other.d, d * other.b + e * other.e, d * other.tx + e * other.ty + ty,
    )

    fun scaled(s: Double) = PhotoAffine(a * s, b * s, tx * s, d * s, e * s, ty * s)
    fun values() = doubleArrayOf(a, b, tx, d, e, ty)
}

/** A pure render plan: output size and matrix for [sourceW] x [sourceH] with [state] at [scale]. */
internal object PhotoRenderPlan {
    fun of(sourceW: Int, sourceH: Int, state: PhotoEditState, scale: Double = 1.0): PhotoRenderSpec {
        val t = state.transform
        val turns = t.normalizedTurns
        val crop = PhotoGeometry.cropInBounds(state, sourceW, sourceH)
        val outW = max(1, (crop.width * scale).roundToInt())
        val outH = max(1, (crop.height * scale).roundToInt())
        val w = sourceW.toDouble()
        val h = sourceH.toDouble()
        val mirror = if (t.mirror) PhotoAffine(-1.0, 0.0, w, 0.0, 1.0, 0.0) else PhotoAffine(1.0, 0.0, 0.0, 0.0, 1.0, 0.0)
        val turn = when (turns) {
            0 -> PhotoAffine(1.0, 0.0, 0.0, 0.0, 1.0, 0.0)
            1 -> PhotoAffine(0.0, -1.0, h, 1.0, 0.0, 0.0)
            2 -> PhotoAffine(-1.0, 0.0, w, 0.0, -1.0, h)
            else -> PhotoAffine(0.0, 1.0, 0.0, -1.0, 0.0, w)
        }
        val oriented = turn.after(mirror)
        val (ow, oh) = PhotoGeometry.rotatedSize(w, h, turns)
        val deg = t.normalizedStraighten
        val z = PhotoGeometry.straightenZoom(ow, oh, deg)
        val rad = Math.toRadians(deg)
        val c = kotlin.math.cos(rad)
        val s = kotlin.math.sin(rad)
        val cx = ow / 2.0
        val cy = oh / 2.0
        // Rotate about the oriented frame's centre and zoom just enough to cover the whole frame.
        val straighten = PhotoAffine(
            z * c, -z * s, cx - z * c * cx + z * s * cy,
            z * s, z * c, cy - z * s * cx - z * c * cy,
        )
        val cropShift = PhotoAffine(1.0, 0.0, -crop.left, 0.0, 1.0, -crop.top)
        val total = cropShift.after(straighten).after(oriented).scaled(scale)
        return PhotoRenderSpec(outW, outH, total.values())
    }

    fun mapPoint(spec: PhotoRenderSpec, x: Double, y: Double): PhotoPoint = PhotoPoint(
        spec.values[0] * x + spec.values[1] * y + spec.values[2],
        spec.values[3] * x + spec.values[4] * y + spec.values[5],
    )

    fun unmapPoint(spec: PhotoRenderSpec, x: Double, y: Double): PhotoPoint {
        val v = spec.values
        val det = v[0] * v[4] - v[1] * v[3]
        if (abs(det) < 1e-12) return PhotoPoint(0.0, 0.0)
        val dx = x - v[2]
        val dy = y - v[5]
        return PhotoPoint((v[4] * dx - v[1] * dy) / det, (-v[3] * dx + v[0] * dy) / det)
    }
}
