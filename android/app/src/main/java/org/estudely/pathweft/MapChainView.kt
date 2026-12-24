package org.estudely.pathweft

import android.content.Context
import android.graphics.Canvas
import android.graphics.DashPathEffect
import android.graphics.Paint
import android.graphics.PathEffect
import android.text.TextPaint
import android.text.TextUtils
import android.view.View
import kotlin.math.min

/**
 * The way to one person, in their card: this phone, the sign of the first step, who passes it on, "?" where this phone
 * does not know how it goes on, and the person. One line runs through the middle: solid as far as the way is known,
 * dotted around "?" and beyond the internet relays. The text below says the same, so TalkBack skips the picture.
 */
internal class MapChainView(context: Context, private val look: Look, private val node: MapNode, parent: MapNode?) : View(context) {
    /** [text] or [icon] in a circle; [after] is the kind of line that leads to the next one. */
    private class Stop(val text: String?, val icon: Int?, val radius: Float, val label: String?, val fill: Int,
        val edge: Int?, val ink: Int, val after: PathEffect?, val edgeEffect: PathEffect? = null)

    private val paint = TextPaint(Paint.ANTI_ALIAS_FLAG).apply { strokeCap = Paint.Cap.ROUND }
    private val dots = DashPathEffect(floatArrayOf(1.5f, 7f), 0f)
    private val dash = DashPathEffect(floatArrayOf(6f, 5f), 0f)
    private val internet = node.place == MapPlace.INTERNET
    private val line = if (internet) look.sky else look.live
    private val fs = resources.configuration.fontScale
    private val stops = buildList {
        val unknown = if (parent != null) maxOf(node.rings, 1) else node.rings
        val known = if (node.dashed) dash else null
        val sign = if (internet) R.drawable.ic_internet_cloud else signIcon(node.sector)
        add(Stop(null, R.drawable.ic_map_phone, 17f, context.getString(R.string.network_map_phone), look.tint, look.live, look.live,
            if (sign == null && parent == null && unknown > 0) dots else known))
        if (sign != null) add(Stop(null, sign, 13f, null, if (internet) look.skyTint else look.tint, line, line,
            if (internet || (parent == null && unknown > 0)) dots else known))
        if (parent != null) add(Stop(mapInitial(parent.name), null, 17f, parent.name, look.live, null, look.onLive, dots))
        repeat(unknown) { add(Stop("?", null, 13f, null, look.bar, look.none, look.soft, dots)) }
        add(if (internet) Stop(mapInitial(node.name), null, 17f, node.name, look.ground, look.sky, look.sky, null,
                DashPathEffect(floatArrayOf(5f, 4f), 0f))
            else Stop(mapInitial(node.name), null, 17f, node.name, look.live, null, look.onLive, null))
    }

    init { importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO }

    override fun onMeasure(widthMeasureSpec: Int, heightMeasureSpec: Int) =
        setMeasuredDimension(MeasureSpec.getSize(widthMeasureSpec), look.px(MIDDLE + 24f + 18f * fs))

    override fun onDraw(canvas: Canvas) {
        canvas.save()
        canvas.scale(look.density, look.density)
        val wide = width / look.density
        // Not wider than a phone, or the circles lose each other in landscape.
        val room = min(wide, 360f)
        val rtl = layoutDirection == LAYOUT_DIRECTION_RTL
        fun across(x: Float) = if (rtl) wide - x else x
        fun at(i: Int) = across(EDGE + (room - 2 * EDGE) * i / stops.lastIndex)
        paint.style = Paint.Style.STROKE
        paint.strokeWidth = 3f
        paint.color = line
        for (i in 0 until stops.lastIndex) {
            paint.pathEffect = stops[i].after
            canvas.drawLine(at(i), MIDDLE, at(i + 1), MIDDLE, paint)
        }
        stops.forEachIndexed { i, stop ->
            val x = at(i)
            paint.pathEffect = null
            paint.style = Paint.Style.FILL
            paint.color = look.bar
            canvas.drawCircle(x, MIDDLE, stop.radius + 1f, paint)
            paint.color = stop.fill
            canvas.drawCircle(x, MIDDLE, stop.radius, paint)
            if (stop.edge != null) {
                paint.style = Paint.Style.STROKE
                paint.strokeWidth = if (stop.radius > 15f) 2f else 1.5f
                paint.color = stop.edge
                paint.pathEffect = stop.edgeEffect
                canvas.drawCircle(x, MIDDLE, stop.radius, paint)
                paint.pathEffect = null
                paint.style = Paint.Style.FILL
            }
            if (stop.icon != null) context.getDrawable(stop.icon)?.mutate()?.let { icon ->
                val size = if (stop.radius > 15f) 18f else 15f
                icon.setTint(stop.ink)
                icon.setBounds(0, 0, 96, 96)
                canvas.save()
                canvas.translate(x - size / 2f, MIDDLE - size / 2f)
                canvas.scale(size / 96f, size / 96f)
                icon.draw(canvas)
                canvas.restore()
            }
            if (stop.text != null) {
                paint.color = stop.ink
                paint.typeface = look.bold
                paint.textAlign = Paint.Align.CENTER
                paint.textSize = 15f
                canvas.drawText(stop.text, x, MIDDLE + 5.4f, paint)
            }
            if (stop.label != null) {
                paint.color = look.soft
                paint.typeface = look.medium
                paint.textSize = 12f * fs
                val text = TextUtils.ellipsize(stop.label, paint, room / 3f, TextUtils.TruncateAt.END).toString()
                // The first and the last name begin and end with the picture.
                paint.textAlign = when {
                    i == 0 -> if (rtl) Paint.Align.RIGHT else Paint.Align.LEFT
                    i == stops.lastIndex -> if (rtl) Paint.Align.LEFT else Paint.Align.RIGHT
                    else -> Paint.Align.CENTER
                }
                val labelX = if (i == 0) across(0f) else if (i == stops.lastIndex) across(room) else x
                canvas.drawText(text, labelX, MIDDLE + 23f + 13f * fs, paint)
            }
        }
        canvas.restore()
    }

    private companion object {
        const val MIDDLE = 26f
        const val EDGE = 24f
    }
}
