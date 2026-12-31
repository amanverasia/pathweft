package org.estudely.pathweft

import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.graphics.Path
import android.graphics.Typeface
import kotlin.math.ceil
import kotlin.math.floor
import kotlin.math.hypot
import kotlin.math.max
import kotlin.math.min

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
        // The sent thumbnail is scaled down to THUMB_SIDE_PX, so a hide area is grown outward by half that
        // downscale footprint (at least one whole target pixel) and rounded outward. That way even a thumbnail
        // pixel whose centre lies inside a hidden area takes no colour from an original pixel.
        val targetLong = max(sourceW * scale, sourceH * scale)
        val margin = max(1.0, targetLong / PhotoLimits.THUMB_SIDE_PX).toFloat()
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
                    op.width.toFloat() * scale.toFloat() + 2f * margin,
                )
            }
            is PhotoOp.HideBox -> {
                if (op.rect.width > 0.0 && op.rect.height > 0.0) {
                    val corners = mapRect(op.rect, map)
                    val left = floor(corners[0] - margin).toFloat()
                    val top = floor(corners[1] - margin).toFloat()
                    val right = ceil(corners[2] + margin).toFloat()
                    val bottom = ceil(corners[3] + margin).toFloat()
                    if (right > left && bottom > top) canvas.drawRect(left, top, right, bottom, hideFillPaint)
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

    private fun mapPoint(x: Double, y: Double, map: DoubleArray): PhotoPoint = PhotoPoint(
        map[0] * x + map[1] * y + map[2],
        map[3] * x + map[4] * y + map[5],
    )

    /** [rect] mapped to the smallest target rectangle (left, top, right, bottom) holding all four corners. */
    private fun mapRect(rect: PhotoRect, map: DoubleArray): DoubleArray {
        val a = mapPoint(rect.left, rect.top, map)
        val b = mapPoint(rect.right, rect.top, map)
        val c = mapPoint(rect.right, rect.bottom, map)
        val d = mapPoint(rect.left, rect.bottom, map)
        return doubleArrayOf(
            min(min(a.x, b.x), min(c.x, d.x)), min(min(a.y, b.y), min(c.y, d.y)),
            max(max(a.x, b.x), max(c.x, d.x)), max(max(a.y, b.y), max(c.y, d.y)),
        )
    }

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
