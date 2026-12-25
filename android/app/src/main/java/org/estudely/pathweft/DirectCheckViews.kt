@file:android.annotation.SuppressLint("ViewConstructor")

package org.estudely.pathweft

import android.content.Context
import android.graphics.Canvas
import android.graphics.DashPathEffect
import android.graphics.Paint
import android.graphics.Path
import android.util.TypedValue
import android.view.View

/* iroh trial (D-97), step 4: the two drawings of the direct test, after the approved mockup. Leaves with the trial. */

/** The mark before a step: done, failed, running or still to come. */
internal class DirectMarkView(context: Context, private val look: Look) : View(context) {
    private val paint = Paint(Paint.ANTI_ALIAS_FLAG)
    private val path = Path()
    var state = DirectStepState.NEXT
        set(value) {
            if (field != value) {
                field = value
                invalidate()
            }
        }

    override fun onDraw(canvas: Canvas) {
        val middle = width / 2f
        val radius = look.dp(10f)
        paint.style = Paint.Style.FILL
        when (state) {
            DirectStepState.DONE, DirectStepState.FAILED -> {
                paint.color = if (state == DirectStepState.DONE) look.live else look.soft
                canvas.drawCircle(middle, middle, radius, paint)
                drawSign(canvas, middle, middle, state == DirectStepState.DONE, look.dp(13f), look.onLive, paint, path)
            }
            DirectStepState.NOW, DirectStepState.NEXT -> {
                paint.style = Paint.Style.STROKE
                paint.strokeWidth = look.dp(2.4f)
                paint.color = if (state == DirectStepState.NOW) look.ink else look.none
                canvas.drawCircle(middle, middle, radius - look.dp(1.2f), paint)
                if (state == DirectStepState.NOW) {
                    paint.style = Paint.Style.FILL
                    canvas.drawCircle(middle, middle, look.dp(3.5f), paint)
                }
            }
        }
    }
}

/** A tick or a cross in a box of [size] around the point. */
private fun drawSign(
    canvas: Canvas, x: Float, y: Float, tick: Boolean, size: Float, color: Int, paint: Paint, path: Path,
) {
    paint.style = Paint.Style.STROKE
    paint.color = color
    paint.strokeWidth = size * 0.19f
    paint.strokeCap = Paint.Cap.ROUND
    paint.strokeJoin = Paint.Join.ROUND
    val unit = size / 24f
    fun at(px: Float, py: Float) = x + (px - 12f) * unit to y + (py - 12f) * unit
    path.reset()
    if (tick) {
        at(5f, 12.5f).let { path.moveTo(it.first, it.second) }
        at(9.5f, 17f).let { path.lineTo(it.first, it.second) }
        at(19f, 7.5f).let { path.lineTo(it.first, it.second) }
    } else {
        for ((from, to) in listOf((6f to 6f) to (18f to 18f), (18f to 6f) to (6f to 18f))) {
            at(from.first, from.second).let { path.moveTo(it.first, it.second) }
            at(to.first, to.second).let { path.lineTo(it.first, it.second) }
        }
    }
    canvas.drawPath(path, paint)
}

/** This phone and the other one, the relay above them and what runs between. */
internal class DirectPictureView(context: Context, private val look: Look) : View(context) {
    private val paint = Paint(Paint.ANTI_ALIAS_FLAG)
    private val path = Path()
    private var picture = DirectPicture.ASKING
    private var person = ""
    private val dots = DashPathEffect(floatArrayOf(look.dp(1.5f), look.dp(7f)), 0f)
    private val pill = android.graphics.RectF()

    private fun sp(value: Float) =
        TypedValue.applyDimension(TypedValue.COMPLEX_UNIT_SP, value, resources.displayMetrics)

    fun show(next: DirectPicture, name: String) {
        if (next == picture && name == person) return
        val height = name != person
        picture = next
        person = name
        contentDescription = listOf(
            context.getString(R.string.direct_check_this_phone), name,
            context.getString(R.string.direct_check_relay_label),
        ).joinToString(", ")
        if (height) requestLayout()
        invalidate()
    }

    // The relay, its name, then the two circles with their names; the names grow with the text size.
    // With large text the relay's name stands above it, where it crosses no line.
    private val nameAbove = context.resources.configuration.fontScale >= 1.3f
    private val cloudTop get() = look.dp(10f) + if (nameAbove) sp(12f) + look.dp(8f) else 0f
    private val cloudBottom get() = cloudTop + look.dp(48f)
    private val relayBase get() = if (nameAbove) look.dp(6f) + sp(12f) else cloudBottom + look.dp(6f) + sp(12f)
    private val circleY get() = if (nameAbove) cloudBottom + look.dp(42f) else relayBase + look.dp(36f)
    private val nameBase get() = circleY + look.dp(28f) + sp(13f)

    override fun onMeasure(widthSpec: Int, heightSpec: Int) =
        setMeasuredDimension(MeasureSpec.getSize(widthSpec), (nameBase + look.dp(10f)).toInt())

    override fun onDraw(canvas: Canvas) {
        val centre = width / 2f
        val radius = look.dp(24f)
        val reach = minOf(width / 2f - radius - look.dp(14f), look.dp(108f))
        val left = centre - reach
        val right = centre + reach
        val cloudMid = (cloudTop + cloudBottom) / 2
        val done = picture == DirectPicture.DIRECT
        val connected = picture != DirectPicture.ASKING && picture != DirectPicture.CONNECTING &&
            picture != DirectPicture.FAILED

        // The two ways up to the relay.
        paint.style = Paint.Style.STROKE
        paint.strokeWidth = look.dp(3f)
        paint.strokeCap = Paint.Cap.ROUND
        paint.color = if (picture == DirectPicture.FAILED) look.none else look.sky
        paint.alpha = if (done || picture == DirectPicture.ASKING) 90 else 255
        paint.pathEffect = if (connected) null else dots
        for ((from, to) in listOf(left to centre - look.dp(36f), right to centre + look.dp(36f))) {
            path.reset()
            path.moveTo(from, circleY - radius)
            path.cubicTo(from, cloudMid + look.dp(2f), from + (to - from) * 0.45f, cloudMid, to, cloudMid)
            canvas.drawPath(path, paint)
        }

        // The relay.
        paint.pathEffect = null
        paint.style = Paint.Style.FILL
        paint.color = look.skyTint
        paint.alpha = if (done) 90 else 255
        pill.set(centre - look.dp(36f), cloudTop, centre + look.dp(36f), cloudBottom)
        canvas.drawRoundRect(pill, look.dp(24f), look.dp(24f), paint)
        paint.style = Paint.Style.STROKE
        paint.strokeWidth = look.dp(2f)
        paint.color = look.sky
        paint.alpha = if (done) 90 else 255
        canvas.drawRoundRect(pill, look.dp(24f), look.dp(24f), paint)
        cloud(canvas, centre, cloudMid)
        text(canvas, context.getString(R.string.direct_check_relay_label), centre, relayBase, 12f, look.soft, done)

        // What runs between the two phones.
        val from = left + radius + look.dp(4f)
        val to = right - radius - look.dp(4f)
        when (picture) {
            DirectPicture.TRYING -> between(canvas, from, to, look.live, dashed = true, sign = "?")
            DirectPicture.DIRECT_NOW -> between(canvas, from, to, look.live, dashed = false, sign = "")
            DirectPicture.DIRECT -> {
                paint.style = Paint.Style.STROKE
                paint.strokeWidth = look.dp(3f)
                paint.color = look.live
                for (offset in listOf(-3.5f, 3.5f)) {
                    canvas.drawLine(from, circleY + look.dp(offset), to, circleY + look.dp(offset), paint)
                }
                paint.style = Paint.Style.FILL
                canvas.drawCircle(centre, circleY, look.dp(14f), paint)
                drawSign(canvas, centre, circleY, true, look.dp(18f), look.onLive, paint, path)
            }
            DirectPicture.RELAY, DirectPicture.FAILED ->
                between(canvas, from, to, look.none, dashed = true, sign = "x")
            DirectPicture.ASKING, DirectPicture.CONNECTING -> {}
        }

        // This phone.
        paint.pathEffect = null
        paint.style = Paint.Style.FILL
        paint.color = look.tint
        canvas.drawCircle(left, circleY, radius, paint)
        paint.style = Paint.Style.STROKE
        paint.strokeWidth = look.dp(2.4f)
        paint.color = look.live
        canvas.drawCircle(left, circleY, radius, paint)
        paint.strokeWidth = look.dp(2f)
        canvas.drawRoundRect(
            left - look.dp(7f), circleY - look.dp(11f), left + look.dp(7f), circleY + look.dp(11f),
            look.dp(2f), look.dp(2f), paint,
        )
        canvas.drawLine(left - look.dp(2f), circleY + look.dp(6.5f), left + look.dp(2f), circleY + look.dp(6.5f), paint)

        // The other one.
        paint.style = Paint.Style.FILL
        paint.color = look.live
        canvas.drawCircle(right, circleY, radius, paint)
        val initial = person.take(if (person.isEmpty()) 0 else person.offsetByCodePoints(0, 1)).uppercase()
        text(canvas, initial, right, circleY + look.dp(6.5f), 18f, look.onLive, false, look.bold, scaled = false)

        text(canvas, context.getString(R.string.direct_check_this_phone), left, nameBase, 13f, look.ink, false, look.semibold)
        text(canvas, person, right, nameBase, 13f, look.ink, false, look.semibold)
    }

    private fun between(canvas: Canvas, from: Float, to: Float, color: Int, dashed: Boolean, sign: String) {
        val centre = width / 2f
        paint.style = Paint.Style.STROKE
        paint.strokeWidth = look.dp(3f)
        paint.color = color
        paint.pathEffect = if (dashed) dots else null
        canvas.drawLine(from, circleY, to, circleY, paint)
        paint.pathEffect = null
        if (sign.isEmpty()) return
        paint.style = Paint.Style.FILL
        paint.color = look.bar
        canvas.drawCircle(centre, circleY, look.dp(14f), paint)
        paint.style = Paint.Style.STROKE
        paint.strokeWidth = look.dp(1.6f)
        paint.color = look.none
        canvas.drawCircle(centre, circleY, look.dp(14f), paint)
        if (sign == "x") {
            drawSign(canvas, centre, circleY, false, look.dp(12f), look.soft, paint, path)
        } else {
            text(canvas, sign, centre, circleY + look.dp(5f), 14f, look.soft, false, look.semibold, scaled = false)
        }
    }

    private fun cloud(canvas: Canvas, x: Float, y: Float) {
        val unit = look.dp(1.25f)
        fun px(value: Float) = x + (value - 12f) * unit
        fun py(value: Float) = y + (value - 12f) * unit
        path.reset()
        path.moveTo(px(7f), py(18f))
        path.lineTo(px(17f), py(18f))
        path.cubicTo(px(22.5f), py(17.5f), px(22.5f), py(10.5f), px(17.8f), py(10.2f))
        path.cubicTo(px(17f), py(4.5f), px(8f), py(4f), px(6.2f), py(12f))
        path.cubicTo(px(1.8f), py(12.5f), px(2.5f), py(18f), px(7f), py(18f))
        canvas.drawPath(path, paint)
    }

    private fun text(
        canvas: Canvas, value: String, x: Float, base: Float, size: Float, color: Int, faded: Boolean,
        face: android.graphics.Typeface = look.medium, scaled: Boolean = true,
    ) {
        paint.style = Paint.Style.FILL
        paint.pathEffect = null
        paint.color = color
        paint.alpha = if (faded) 90 else 255
        paint.typeface = face
        paint.textSize = if (scaled) sp(size) else look.dp(size)
        paint.textAlign = Paint.Align.CENTER
        // A long name is shortened to its half of the picture.
        val limit = if (x == width / 2f) width.toFloat() else minOf(x, width - x) * 2
        val shown = android.text.TextUtils.ellipsize(
            value, android.text.TextPaint(paint), limit, android.text.TextUtils.TruncateAt.END,
        ).toString()
        canvas.drawText(shown, x, base, paint)
    }
}
