package org.estudely.pathweft

import android.app.Activity
import android.app.Dialog
import android.content.Context
import android.util.TypedValue
import android.view.View
import android.view.ViewGroup
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import kotlin.math.max

/** [which] is DialogInterface.BUTTON_POSITIVE, BUTTON_NEGATIVE or BUTTON_NEUTRAL. The dialog closes, then [action] runs. */
internal class SafeButton(val which: Int, val label: CharSequence, val action: () -> Unit = {})

/**
 * A full-screen question or document whose buttons cannot be pushed off the screen. AlertDialog lays out a long message
 * together with a view of its own differently on some phones, and then leaves no room for the buttons. Here the bar is
 * measured first, and the title and [content] scroll in what is left. The buttons stand in the order given and keep the
 * ids `android.R.id.button1` to `button3` of AlertDialog. Returns the dialog, not yet shown.
 */
internal fun Activity.safeDialog(
    title: CharSequence, content: List<View>, buttons: List<SafeButton>, cancelable: Boolean = true,
): Dialog {
    val look = Look(this)
    val dialog = SafeDialog(this)
    val column = LinearLayout(this).apply {
        orientation = LinearLayout.VERTICAL
        setPadding(0, look.px(16f), 0, look.px(12f))
        addView(look.label(22f, look.ink, look.semibold).apply {
            text = title
            look.heading(this)
            setPadding(look.px(20f), 0, look.px(20f), look.px(12f))
        })
        for (view in content) addView(view, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
    }
    val scroll = ScrollView(this).apply {
        id = R.id.safe_scroll
        // Says that there is more to read, without making anybody scroll before answering.
        isScrollbarFadingEnabled = false
        isVerticalFadingEdgeEnabled = true
        setFadingEdgeLength(look.px(48f))
        addView(column)
    }
    val bar = ButtonBar(this)
    for (button in buttons) {
        val click = { dialog.dismiss(); button.action() }
        val view = if (button.which == Dialog.BUTTON_POSITIVE) {
            look.internetFilledButton(this, button.label.toString(), onClick = click)
        } else {
            look.internetTextButton(this, button.label.toString(), look.live, click)
        }
        view.id = when (button.which) {
            Dialog.BUTTON_POSITIVE -> android.R.id.button1
            Dialog.BUTTON_NEGATIVE -> android.R.id.button2
            else -> android.R.id.button3
        }
        view.maxLines = 3
        bar.addView(view)
    }
    val root = LinearLayout(this).apply {
        orientation = LinearLayout.VERTICAL
        setBackgroundColor(look.ground)
        addView(scroll, LinearLayout.LayoutParams(MATCH_PARENT, 0, 1f))
        addView(View(context).apply { setBackgroundColor(look.line) }, LinearLayout.LayoutParams(MATCH_PARENT, max(1, look.px(1f))))
        addView(bar, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        padForBars()
    }
    dialog.setTitle(title)
    dialog.setContentView(root)
    dialog.setCancelable(cancelable)
    dialog.window?.setLayout(MATCH_PARENT, MATCH_PARENT)
    return dialog
}

/** Running text inside a [safeDialog]. */
internal fun Activity.safeText(value: CharSequence): TextView {
    val look = Look(this)
    return look.label(16f, look.ink).apply {
        text = value
        includeFontPadding = true
        setLineSpacing(0f, 1.15f)
        setPadding(look.px(20f), 0, look.px(20f), look.px(4f))
    }
}

/** Goes away with its screen, so that a screen built again (text size, dark theme) leaks no window. */
private class SafeDialog(private val activity: Activity) : Dialog(activity, R.style.PathweftNetworkTheme) {
    private val gone = object : View.OnAttachStateChangeListener {
        override fun onViewAttachedToWindow(view: View) = Unit
        override fun onViewDetachedFromWindow(view: View) = dismiss()
    }

    override fun onStart() {
        super.onStart()
        activity.window.decorView.addOnAttachStateChangeListener(gone)
    }

    override fun onStop() {
        activity.window.decorView.removeOnAttachStateChangeListener(gone)
        super.onStop()
    }
}

/**
 * The buttons of a [safeDialog] or a Nearby sheet: side by side where their words fit, else in more rows. It takes at most a third of the
 * height; where large text would need more (split screen, landscape), the words are made smaller, never below the
 * normal size.
 */
internal class ButtonBar(context: Context) : ViewGroup(context) {
    private val density = resources.displayMetrics.density
    private val gap = (8 * density).toInt()
    private var rows: List<List<TextView>> = emptyList()
    private var sizes: List<Float>? = null

    override fun onMeasure(widthSpec: Int, heightSpec: Int) {
        val width = MeasureSpec.getSize(widthSpec)
        val room = width - 2 * gap
        val limit = MeasureSpec.getSize(heightSpec) / 3
        val buttons = (0 until childCount).map { getChildAt(it) as TextView }
        val full = sizes ?: buttons.map { it.textSize }.also { sizes = it }
        val free = MeasureSpec.makeMeasureSpec(0, MeasureSpec.UNSPECIFIED)
        var scale = 1f
        var height: Int
        while (true) {
            buttons.forEachIndexed { i, button ->
                button.setTextSize(TypedValue.COMPLEX_UNIT_PX, max(full[i] * scale, 14 * density))
            }
            val packed = mutableListOf<MutableList<TextView>>()
            var tooWide = false
            for (button in buttons) {
                button.measure(free, free)
                if (button.measuredWidth > room) tooWide = true
                // Every button of a row gets the same width, so the widest word decides.
                val row = packed.lastOrNull()
                val widest = max(button.measuredWidth, row?.maxOfOrNull { it.measuredWidth } ?: 0)
                if (row != null && widest * (row.size + 1) + gap * row.size <= room) row.add(button)
                else packed.add(mutableListOf(button))
            }
            rows = packed
            height = 2 * gap
            for (row in rows) {
                val each = MeasureSpec.makeMeasureSpec((room - gap * (row.size - 1)) / row.size, MeasureSpec.EXACTLY)
                row.forEach { it.measure(each, free) }
                val tallest = row.maxOf { it.measuredHeight }
                row.forEach { it.measure(each, MeasureSpec.makeMeasureSpec(tallest, MeasureSpec.EXACTLY)) }
                height += tallest
            }
            height += gap * (rows.size - 1)
            if (!tooWide && height <= limit || buttons.indices.all { full[it] * scale <= 14 * density }) break
            scale *= 0.9f
        }
        setMeasuredDimension(width, resolveSize(height, heightSpec))
    }

    override fun onLayout(changed: Boolean, left: Int, top: Int, right: Int, bottom: Int) {
        var y = gap
        val rtl = layoutDirection == LAYOUT_DIRECTION_RTL
        for (row in rows) {
            var x = gap
            for (button in row) {
                val at = if (rtl) measuredWidth - x - button.measuredWidth else x
                button.layout(at, y, at + button.measuredWidth, y + button.measuredHeight)
                x += button.measuredWidth + gap
            }
            y += row.maxOf { it.measuredHeight } + gap
        }
    }
}
