package org.estudely.pathweft.mini

import android.content.Context
import android.content.res.ColorStateList
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.Typeface
import android.graphics.drawable.ColorDrawable
import android.graphics.drawable.Drawable
import android.graphics.drawable.GradientDrawable
import android.graphics.drawable.RippleDrawable
import android.os.Build
import android.util.TypedValue
import android.view.Gravity
import android.view.View
import android.widget.Button
import android.widget.LinearLayout
import android.widget.TextView
import kotlin.math.roundToInt

/** The three Pathweft button styles: quiet, filled main action, and attention. */
enum class MiniButtonStyle { QUIET, GO, FIX }

/**
 * Pathweft's look for the mini demo (and the group screens): the pw_* colours, DM Sans,
 * 12 dp corners, ripples and the three button styles of the Pathweft app.
 */
class MiniLook(private val context: Context) {
    val density = context.resources.displayMetrics.density
    fun dp(value: Float): Float = value * density
    fun px(value: Float): Int = (value * density).roundToInt()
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
    val mark = color(R.color.pw_mark)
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

    fun fill(color: Int, radius: Float = 12f): GradientDrawable = GradientDrawable().apply {
        cornerRadius = dp(radius)
        setColor(color)
    }

    fun shape(color: Int, radius: Float = 12f): GradientDrawable = fill(color, radius)

    fun ripple(content: Drawable?): RippleDrawable = RippleDrawable(
        ColorStateList.valueOf((ink and 0x00FFFFFF) or 0x22000000),
        content,
        if (content == null) ColorDrawable(0xFFFFFFFF.toInt()) else null,
    )

    fun button(style: MiniButtonStyle): Button = Button(context).apply { applyButton(this, style) }

    /** Styles a button as one of Pathweft's own: 48 dp high, 12 dp rounded, semibold 16 sp. */
    fun applyButton(button: Button, style: MiniButtonStyle) {
        val fillColor = when (style) {
            MiniButtonStyle.QUIET -> bar
            MiniButtonStyle.GO -> live
            MiniButtonStyle.FIX -> wait
        }
        val textColor = when (style) {
            MiniButtonStyle.QUIET -> ink
            MiniButtonStyle.GO -> onLive
            MiniButtonStyle.FIX -> onWait
        }
        button.isAllCaps = false
        button.stateListAnimator = null
        button.background = ripple(fill(fillColor))
        button.setTextColor(textColor)
        button.typeface = semibold
        button.setTextSize(TypedValue.COMPLEX_UNIT_SP, 16f)
        button.minHeight = px(48f)
        button.minimumHeight = px(48f)
        button.minWidth = 0
        button.minimumWidth = 0
        button.setPadding(px(16f), px(6f), px(16f), px(6f))
        button.gravity = Gravity.CENTER
        button.includeFontPadding = false
        button.isSingleLine = false
        button.maxLines = 2
    }

    /** A small rounded page mark: a symbol on a tinted tile, so pages are told apart from afar. */
    fun mark(symbol: String, fg: Int, bg: Int): TextView = TextView(context).apply {
        text = symbol
        setTextSize(TypedValue.COMPLEX_UNIT_SP, 18f)
        setTextColor(fg)
        typeface = bold
        gravity = Gravity.CENTER
        background = fill(bg, 12f)
        includeFontPadding = false
        importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
    }

    /** A rounded input field in the Pathweft bar colour. */
    fun field(view: TextView, size: Float = 17f) {
        view.setBackground(fill(bar, 12f))
        view.setTextColor(ink)
        view.setHintTextColor(none)
        view.typeface = text
        view.setTextSize(TypedValue.COMPLEX_UNIT_SP, size)
        view.setPadding(px(14f), px(12f), px(14f), px(12f))
        view.includeFontPadding = false
    }
}

/** A large rounded progress bar in Pathweft's colours. */
class MiniProgressBar(context: Context, private val look: MiniLook) : View(context) {
    private val paint = Paint(Paint.ANTI_ALIAS_FLAG)
    private var fraction = 0f

    fun setFraction(value: Float) {
        val f = value.coerceIn(0f, 1f)
        if (f != fraction) {
            fraction = f
            invalidate()
        }
    }

    override fun onMeasure(widthSpec: Int, heightSpec: Int) {
        setMeasuredDimension(getDefaultSize(0, widthSpec), look.px(14f))
    }

    override fun onDraw(canvas: Canvas) {
        val r = height / 2f
        paint.style = Paint.Style.FILL
        paint.color = look.line
        canvas.drawRoundRect(0f, 0f, width.toFloat(), height.toFloat(), r, r, paint)
        if (fraction > 0f) {
            paint.color = look.live
            canvas.drawRoundRect(0f, 0f, width * fraction, height.toFloat(), r, r, paint)
        }
    }
}

/** The mark of a page kind: chess, tic-tac-toe, poll, hello and the owner's own pages. */
fun MiniLook.pageMark(pageId: String, title: String): TextView {
    val (symbol, fg, bg) = when (pageId) {
        "chess" -> Triple("\u265E\uFE0E", live, tint)
        "tictac" -> Triple("XO", sky, skyTint)
        "poll" -> Triple("?", wait, waitTint)
        "hello" -> Triple("Hi", mark, line)
        "draw" -> Triple("\u270E\uFE0E", sky, skyTint)
        "quiz" -> Triple("!", wait, waitTint)
        "bill" -> Triple("\u20B9", live, tint)
        else -> Triple(initialMark(title), onLive, live)
    }
    return mark(symbol, fg, bg)
}

private fun initialMark(title: String): String {
    val c = title.trim().firstOrNull()
    return if (c != null && c.isLetterOrDigit()) c.uppercaseChar().toString() else "Aa"
}

/** Fills an arrival card: page mark, page name, peer, count and the large progress bar. */
fun showArrival(
    card: LinearLayout, look: MiniLook, pageId: String, title: String,
    peer: String, done: Int, total: Int,
) {
    card.removeAllViews()
    card.orientation = LinearLayout.VERTICAL
    card.background = look.fill(look.tint, 12f)
    card.setPadding(look.px(12f), look.px(10f), look.px(12f), look.px(10f))
    val row = LinearLayout(card.context).apply {
        orientation = LinearLayout.HORIZONTAL
        gravity = Gravity.CENTER_VERTICAL
    }
    val mark = look.pageMark(pageId, title)
    row.addView(mark, LinearLayout.LayoutParams(look.px(40f), look.px(40f)))
    val text = look.label(15f, look.ink, look.semibold).apply {
        this.text = card.context.getString(R.string.mini_arriving, title, peer)
        maxLines = 2
    }
    row.addView(text, LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f).apply {
        marginStart = look.px(10f)
    })
    val count = look.label(15f, look.ink, look.semibold).apply {
        this.text = card.context.getString(R.string.mini_progress_count, done, total)
    }
    row.addView(count, LinearLayout.LayoutParams(
        LinearLayout.LayoutParams.WRAP_CONTENT,
        LinearLayout.LayoutParams.WRAP_CONTENT,
    ).apply { marginStart = look.px(8f) })
    card.addView(row)
    val bar = MiniProgressBar(card.context, look)
    bar.setFraction(if (total > 0) done.toFloat() / total else 0f)
    card.addView(bar, LinearLayout.LayoutParams(
        LinearLayout.LayoutParams.MATCH_PARENT,
        LinearLayout.LayoutParams.WRAP_CONTENT,
    ).apply { topMargin = look.px(8f) })
}
