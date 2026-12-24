@file:android.annotation.SuppressLint("ViewConstructor")

package org.estudely.pathweft

import android.content.Context
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.Path
import android.graphics.Typeface
import android.os.Build
import android.util.TypedValue
import android.view.View
import android.view.accessibility.AccessibilityNodeInfo
import android.widget.TextView
import kotlin.math.roundToInt

/** Colours, fonts and sizes of the Network screen. Sizes are those of the design (mine/app.html): its pixels are dp. */
internal class Look(private val context: Context) {
    val density = context.resources.displayMetrics.density
    fun dp(value: Float) = value * density
    fun px(value: Float) = (value * density).roundToInt()
    private fun color(id: Int) = context.getColor(id)
    val ground = color(R.color.pw_ground)
    val bar = color(R.color.pw_bar)
    val ink = color(R.color.pw_ink)
    val soft = color(R.color.pw_soft)
    val line = color(R.color.pw_line)
    val none = color(R.color.pw_none)
    val live = color(R.color.pw_live)
    val onLive = color(R.color.pw_on_live)
    val tint = color(R.color.pw_tint)
    val wait = color(R.color.pw_wait)
    val onWait = color(R.color.pw_on_wait)
    val waitTint = color(R.color.pw_wait_tint)
    val sky = color(R.color.pw_sky)
    val skyTint = color(R.color.pw_sky_tint)

    private fun font(id: Int): Typeface = try { context.resources.getFont(id) } catch (_: Exception) { Typeface.DEFAULT }
    val text = font(R.font.dm_sans_text)
    val medium = font(R.font.dm_sans_medium)
    // Before Android 9 the font cannot change its weight, so the heavier ones are made bold by Android.
    val semibold = if (Build.VERSION.SDK_INT >= 28) font(R.font.dm_sans_semibold) else Typeface.create(text, Typeface.BOLD)
    val bold = if (Build.VERSION.SDK_INT >= 28) font(R.font.dm_sans_bold) else Typeface.create(text, Typeface.BOLD)

    /** Marks a text as a heading for TalkBack, where Android knows about headings (Android 9 and later). */
    fun heading(view: TextView) { if (Build.VERSION.SDK_INT >= 28) view.isAccessibilityHeading = true }

    /** Text sizes are in sp, so that the owner's text size setting is followed. */
    fun label(size: Float, color: Int, font: Typeface = text): TextView = TextView(context).apply {
        setTextSize(TypedValue.COMPLEX_UNIT_SP, size)
        setTextColor(color)
        typeface = font
        fontFeatureSettings = "tnum"
        includeFontPadding = false
    }
}

/** The switch of the design: a filled track with the thumb on the right when on, an outline with a small thumb when off. */
internal class PillSwitch(context: Context, private val look: Look) : View(context) {
    private val paint = Paint(Paint.ANTI_ALIAS_FLAG)
    var checked = false
        set(value) { if (field != value) { field = value; invalidate() } }
    var onToggle: ((Boolean) -> Unit)? = null

    init {
        isClickable = true
        isFocusable = true
        setOnClickListener { onToggle?.invoke(!checked) }
    }

    override fun onMeasure(widthSpec: Int, heightSpec: Int) =
        setMeasuredDimension(look.px(52f), look.px(48f)) // The touch area is 48 dp high; the track is 32.

    override fun onDraw(canvas: Canvas) {
        val track = look.dp(32f)
        val top = (height - track) / 2
        val right = width.toFloat()
        if (checked) {
            paint.style = Paint.Style.FILL
            paint.color = look.live
            canvas.drawRoundRect(0f, top, right, top + track, track / 2, track / 2, paint)
            paint.color = look.onLive
            canvas.drawCircle(right - look.dp(16f), top + track / 2, look.dp(12f), paint)
        } else {
            val stroke = look.dp(2f)
            paint.style = Paint.Style.STROKE
            paint.strokeWidth = stroke
            paint.color = look.none
            canvas.drawRoundRect(stroke / 2, top + stroke / 2, right - stroke / 2, top + track - stroke / 2, track / 2, track / 2, paint)
            paint.style = Paint.Style.FILL
            canvas.drawCircle(look.dp(16f), top + track / 2, look.dp(9f), paint)
        }
    }

    override fun onInitializeAccessibilityNodeInfo(info: AccessibilityNodeInfo) {
        super.onInitializeAccessibilityNodeInfo(info)
        info.className = "android.widget.Switch"
        info.isCheckable = true
        info.isChecked = checked
    }
}

/**
 * The line from a connection to one person. The trunk comes down at x = 34 from the connection's icon, bends round
 * and runs to the person; each device in between is an open ring, the person a filled dot. Without a path there is
 * only an open grey ring. The dot is 30 dp from the top of the row, where the name ends and the second line begins.
 */
internal class BranchView(context: Context, private val look: Look) : View(context) {
    private val paint = Paint(Paint.ANTI_ALIAS_FLAG)
    private val path = Path()
    private var line: Line = Line.Away

    init { importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO }

    fun show(next: Line) {
        if (next == line) return
        val widthChanged = (next is Line.Away) != (line is Line.Away)
        line = next
        if (widthChanged) requestLayout()
        invalidate()
    }

    override fun onMeasure(widthSpec: Int, heightSpec: Int) {
        setMeasuredDimension(look.px(if (line is Line.Away) AWAY_WIDTH else BRANCH_WIDTH), getDefaultSize(look.px(ROW_HEIGHT), heightSpec))
    }

    override fun onDraw(canvas: Canvas) {
        val centre = look.dp(DOT_Y)
        val trunk = look.dp(TRUNK_X)
        paint.strokeCap = Paint.Cap.ROUND
        when (val shown = line) {
            Line.Away -> {
                paint.style = Paint.Style.FILL
                paint.color = look.ground
                canvas.drawCircle(trunk, centre, look.dp(6.5f), paint)
                paint.style = Paint.Style.STROKE
                paint.strokeWidth = look.dp(2.4f)
                paint.color = look.none
                canvas.drawCircle(trunk, centre, look.dp(6.5f), paint)
            }
            is Line.Branch -> {
                val end = look.dp(END_X)
                paint.style = Paint.Style.STROKE
                paint.strokeWidth = look.dp(3f)
                paint.color = look.live
                path.reset()
                path.moveTo(trunk, 0f)
                path.lineTo(trunk, if (shown.last) centre - look.dp(13f) else height.toFloat())
                path.moveTo(trunk, centre - look.dp(13f))
                path.quadTo(trunk, centre, trunk + look.dp(13f), centre)
                path.lineTo(end - look.dp(7f), centre)
                canvas.drawPath(path, paint)
                for (ring in 1..shown.rings) {
                    val x = trunk + (end - trunk) * ring / (shown.rings + 1) + look.dp(5f)
                    paint.style = Paint.Style.FILL
                    paint.color = look.ground
                    canvas.drawCircle(x, centre, look.dp(5.5f), paint)
                    paint.style = Paint.Style.STROKE
                    paint.strokeWidth = look.dp(2.8f)
                    paint.color = look.live
                    canvas.drawCircle(x, centre, look.dp(5.5f), paint)
                }
                paint.style = Paint.Style.FILL
                paint.color = look.live
                canvas.drawCircle(end, centre, look.dp(7.5f), paint)
            }
        }
    }

    companion object {
        const val BRANCH_WIDTH = 122f
        const val AWAY_WIDTH = 68f
        const val ROW_HEIGHT = 60f
        const val DOT_Y = 30f
        const val TRUNK_X = 34f
        const val END_X = 108f
    }
}
