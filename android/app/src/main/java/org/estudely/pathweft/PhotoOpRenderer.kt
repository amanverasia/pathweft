package org.estudely.pathweft

import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Matrix
import android.graphics.Paint
import android.graphics.Path
import android.graphics.Typeface
import kotlin.math.atan2
import kotlin.math.cos
import kotlin.math.hypot
import kotlin.math.max
import kotlin.math.min
import kotlin.math.sin

/*
 * Draws the operation list on a target canvas in target pixels: the six values `a b tx d e ty` map source
 * photo pixels to the target (screen view or full-size output bitmap), so the approach uses the exact same
 * drawing code for what is seen and what is sent. Hide is always an opaque solid black brush or box: it is
 * burnt into the pixels, cannot be reversed, and its coverage is rounded outward to whole target pixels with no
 * anti-aliasing, so no original pixel under a hidden area (including its edge) is ever left.
 */
internal class PhotoOpRenderer(private val typeface: Typeface) {
    private val strokePaint = Paint(Paint.ANTI_ALIAS_FLAG or Paint.FILTER_BITMAP_FLAG).apply {
        style = Paint.Style.STROKE
        strokeCap = Paint.Cap.ROUND
        strokeJoin = Paint.Join.ROUND
    }
    private val fillPaint = Paint(Paint.ANTI_ALIAS_FLAG or Paint.FILTER_BITMAP_FLAG).apply {
        style = Paint.Style.FILL
    }
    private val hideStrokePaint = Paint().apply {
        style = Paint.Style.STROKE
        strokeCap = Paint.Cap.ROUND
        strokeJoin = Paint.Join.ROUND
        color = Color.BLACK
        isAntiAlias = false
        isDither = false
    }
    private val hideFillPaint = Paint().apply {
        style = Paint.Style.FILL
        color = Color.BLACK
        isAntiAlias = false
        isDither = false
    }
    private val textPaint = Paint(Paint.ANTI_ALIAS_FLAG or Paint.FILTER_BITMAP_FLAG).apply {
        typeface = this@PhotoOpRenderer.typeface
        textAlign = Paint.Align.CENTER
    }
    private val path = Path()
    private val shapePath = Path()
    private val shapeMatrix = Matrix()
    private val mapped = ArrayList<PhotoPoint>(16)

    fun draw(
        canvas: Canvas, ops: List<PhotoOp>, sourceW: Int, sourceH: Int,
        map: DoubleArray = IDENTITY,
    ) {
        for (op in ops) drawOp(canvas, op, sourceW, sourceH, map)
    }

    fun drawOp(
        canvas: Canvas, op: PhotoOp, sourceW: Int, sourceH: Int,
        map: DoubleArray = IDENTITY,
    ) {
        val scale = hypot(map[0], map[3]).coerceAtLeast(1e-6)
        // The sent thumbnail is scaled down to THUMB_SIDE_PX, so a hide area is grown outward by at least that
        // whole downscale footprint (at least one whole target pixel). That way even a thumbnail pixel whose
        // centre lies inside a hidden area takes no colour from an original pixel. The painted polygon is shared
        // with the tests in PhotoGeometry.hidePaintedPolygon.
        val margin = PhotoGeometry.hideMargin(sourceW, sourceH, map)
        when (op) {
            is PhotoOp.Draw -> {
                val width = PhotoGeometry.strokeWidthPx(op.width, sourceW.toDouble(), sourceH.toDouble()).toFloat()
                mapPoints(op.points, map)
                drawStroke(canvas, strokePaint, fillPaint, 0, width * scale.toFloat())
            }
            is PhotoOp.HidePaint -> {
                mapPoints(op.points, map)
                // Grow the brush all round so every pixel touching the hidden area is painted its full black.
                drawStroke(
                    canvas, hideStrokePaint, hideFillPaint, Color.BLACK,
                    op.width.toFloat() * scale.toFloat() + 2f * margin.toFloat(),
                )
            }
            is PhotoOp.HideBox -> {
                val poly = PhotoGeometry.hidePaintedPolygon(op.quad, map, margin)
                if (poly.size >= 3) {
                    shapePath.reset()
                    shapePath.moveTo(poly[0].x.toFloat(), poly[0].y.toFloat())
                    for (i in 1 until poly.size) shapePath.lineTo(poly[i].x.toFloat(), poly[i].y.toFloat())
                    shapePath.close()
                    canvas.drawPath(shapePath, hideFillPaint)
                }
            }
            is PhotoOp.Shape -> {
                val widthPx = PhotoGeometry.strokeWidthPx(op.width, sourceW.toDouble(), sourceH.toDouble())
                strokePaint.color = op.color.argb
                strokePaint.strokeWidth = (widthPx * scale).toFloat()
                when (op.kind) {
                    PhotoShape.ARROW -> {
                        buildArrowPath(op, widthPx)
                        shapeMatrix.setValues(
                            floatArrayOf(
                                map[0].toFloat(), map[1].toFloat(), map[2].toFloat(),
                                map[3].toFloat(), map[4].toFloat(), map[5].toFloat(),
                                0f, 0f, 1f,
                            ),
                        )
                        shapePath.transform(shapeMatrix)
                        canvas.drawPath(shapePath, strokePaint)
                    }
                    PhotoShape.BOX, PhotoShape.CIRCLE -> {
                        val quad = op.quad ?: PhotoQuad.fromRect(
                            PhotoRect(
                                min(op.from.x, op.to.x), min(op.from.y, op.to.y),
                                max(op.from.x, op.to.x), max(op.from.y, op.to.y),
                            ),
                        )
                        val pts = quad.corners.map { mapPoint(it.x, it.y, map) }
                        if (op.kind == PhotoShape.BOX) {
                            shapePath.reset()
                            shapePath.moveTo(pts[0].x.toFloat(), pts[0].y.toFloat())
                            for (i in 1 until pts.size) shapePath.lineTo(pts[i].x.toFloat(), pts[i].y.toFloat())
                            shapePath.close()
                        } else {
                            val cx = pts.sumOf { it.x } / pts.size
                            val cy = pts.sumOf { it.y } / pts.size
                            val ux = (pts[1].x - pts[0].x) / 2.0
                            val uy = (pts[1].y - pts[0].y) / 2.0
                            val vx = (pts[3].x - pts[0].x) / 2.0
                            val vy = (pts[3].y - pts[0].y) / 2.0
                            shapePath.reset()
                            shapePath.addCircle(0f, 0f, 1f, Path.Direction.CW)
                            shapeMatrix.setValues(
                                floatArrayOf(
                                    ux.toFloat(), vx.toFloat(), cx.toFloat(),
                                    uy.toFloat(), vy.toFloat(), cy.toFloat(),
                                    0f, 0f, 1f,
                                ),
                            )
                            shapePath.transform(shapeMatrix)
                        }
                        canvas.drawPath(shapePath, strokePaint)
                    }
                }
            }
            is PhotoOp.Text -> if (op.text.isNotEmpty()) {
                val at = mapPoint(op.at.x, op.at.y, map)
                textPaint.color = op.color.argb
                textPaint.textSize = (op.size * scale).toFloat()
                val fm = textPaint.fontMetrics
                val baseline = (at.y - (fm.ascent + fm.descent) / 2.0).toFloat()
                canvas.drawText(op.text, at.x.toFloat(), baseline, textPaint)
            }
        }
    }

    /** The arrow in source pixels; the canvas map (turn, mirror, straighten, crop) then places it exactly. */
    private fun buildArrowPath(op: PhotoOp.Shape, widthPx: Double) {
        shapePath.reset()
        val dx = op.to.x - op.from.x
        val dy = op.to.y - op.from.y
        val len = hypot(dx, dy)
        shapePath.moveTo(op.from.x.toFloat(), op.from.y.toFloat())
        shapePath.lineTo(op.to.x.toFloat(), op.to.y.toFloat())
        if (len > 1e-6) {
            val head = min(len * 0.35, max(widthPx * 3.5, len * 0.18))
            val angle = atan2(dy, dx)
            val spread = Math.toRadians(28.0)
            for (sign in listOf(-1.0, 1.0)) {
                val a = angle + sign * spread
                val hx = (op.to.x - cos(a) * head).toFloat()
                val hy = (op.to.y - sin(a) * head).toFloat()
                shapePath.moveTo(op.to.x.toFloat(), op.to.y.toFloat())
                shapePath.lineTo(hx, hy)
            }
        }
    }

    private fun mapPoint(x: Double, y: Double, map: DoubleArray): PhotoPoint = PhotoPoint(
        map[0] * x + map[1] * y + map[2],
        map[3] * x + map[4] * y + map[5],
    )

    private fun mapPoints(points: List<PhotoPoint>, map: DoubleArray) {
        mapped.clear()
        for (p in points) mapped += mapPoint(p.x, p.y, map)
    }

    private fun drawStroke(
        canvas: Canvas, stroke: Paint, fill: Paint, argb: Int, width: Float,
    ) {
        if (mapped.isEmpty()) return
        val radius = width / 2f
        if (mapped.size == 1) {
            fill.color = argb
            canvas.drawCircle(mapped[0].x.toFloat(), mapped[0].y.toFloat(), radius, fill)
            return
        }
        stroke.color = argb
        stroke.strokeWidth = width
        path.reset()
        path.moveTo(mapped[0].x.toFloat(), mapped[0].y.toFloat())
        for (i in 1 until mapped.size) {
            path.lineTo(mapped[i].x.toFloat(), mapped[i].y.toFloat())
        }
        canvas.drawPath(path, stroke)
    }

    fun measureWidth(text: String, size: Double): Float {
        textPaint.textSize = size.toFloat()
        return textPaint.measureText(text)
    }

    fun lineHeight(size: Double): Float {
        textPaint.textSize = size.toFloat()
        val fm = textPaint.fontMetrics
        return fm.descent - fm.ascent
    }

    companion object {
        val IDENTITY = doubleArrayOf(1.0, 0.0, 0.0, 0.0, 1.0, 0.0)
    }
}
