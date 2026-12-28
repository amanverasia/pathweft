@file:android.annotation.SuppressLint("ViewConstructor")

package org.estudely.pathweft

import android.content.Context
import android.content.res.ColorStateList
import android.graphics.drawable.ColorDrawable
import android.graphics.drawable.GradientDrawable
import android.graphics.drawable.RippleDrawable
import android.text.TextUtils
import android.util.TypedValue
import android.view.Gravity
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.view.accessibility.AccessibilityNodeInfo
import android.widget.Button
import android.widget.LinearLayout
import android.widget.TextView

/*
 * The rows of the internet pages, in the look of the Settings place and the page of a person (design 4.2, 4.6, 4.8):
 * 20 dp gutters, a 1 dp line above a fact, 17.5 sp semibold titles, 15.5 sp running text, the pill switch, and
 * buttons with a 12 dp corner. Rows grow with the text size: no row has a fixed height but its minimum.
 */

internal fun Look.internetRounded(color: Int, radius: Float = 12f) = GradientDrawable().apply {
    cornerRadius = dp(radius); setColor(color)
}

internal fun Look.internetPressed(content: android.graphics.drawable.Drawable?) = RippleDrawable(
    ColorStateList.valueOf((ink and 0x00FFFFFF) or 0x22000000), content,
    if (content == null) ColorDrawable(0xFFFFFFFF.toInt()) else null)

internal fun Look.internetRule(context: Context): View =
    View(context).apply { setBackgroundColor(line) }

internal fun TextView.internetPut(value: CharSequence?) {
    if (value.isNullOrEmpty()) { visibility = View.GONE; return }
    if (text.toString() != value.toString()) text = value
    visibility = View.VISIBLE
}

/** Running text as on the person page: 15.5 sp, lines a little taller than the font's own. */
internal fun Look.internetRunning(color: Int, size: Float = 15.5f, font: android.graphics.Typeface = text): TextView =
    label(size, color, font).apply { letterSpacing = -0.008f; setLineSpacing(0f, 1.38f / 1.302f) }

internal fun Look.internetTitle(color: Int = ink, size: Float = 17.5f): TextView =
    label(size, color, semibold).apply { letterSpacing = -0.018f }

/** A whole row that is one switch for TalkBack, read once with its state (as the strict row of the person page). */
private class InternetSwitchRow(context: Context) : LinearLayout(context) {
    var on: Boolean? = null
    override fun onInitializeAccessibilityNodeInfo(info: AccessibilityNodeInfo) {
        super.onInitializeAccessibilityNodeInfo(info)
        info.className = "android.widget.Switch"
        info.isCheckable = true
        info.isChecked = on == true
    }
}

internal fun Look.internetSwitchRow(context: Context, title: String, text: String, on: Boolean, toggle: (Boolean) -> Unit): LinearLayout {
    val titleView = internetTitle().apply { internetPut(title); importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO }
    val textView = internetRunning(soft).apply { internetPut(text); importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO }
    val pill = PillSwitch(context, this).apply {
        importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
        checked = on
        onToggle = toggle
    }
    return InternetSwitchRow(context).apply {
        this.on = on
        gravity = Gravity.CENTER_VERTICAL
        minimumHeight = px(64f)
        setPadding(px(20f), px(10f), px(20f), px(10f))
        val column = LinearLayout(context).apply { orientation = LinearLayout.VERTICAL; addView(titleView); addView(textView) }
        addView(column, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f).apply { marginEnd = px(18f) })
        addView(pill)
        isClickable = true
        isFocusable = true
        background = internetPressed(null)
        // No state description of our own: the Switch class already says on or off, in TalkBack's own words.
        contentDescription = title + ". " + text
        setOnClickListener { toggle(!on) }
    }
}

/**
 * A switch row whose title, text and state can be rebound in place (the Add sheet): the whole row is one
 * switch for TalkBack, and toggling only asks; the caller rebinds when the answer is known, so a cancelled
 * Turn on sheet leaves the row exactly as it was.
 */
internal class InternetDynamicSwitchRow(context: Context, look: Look) : LinearLayout(context) {
    private val titleView = look.internetTitle().apply { importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO }
    private val textView = look.internetRunning(look.soft).apply { importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO }
    private val pill = PillSwitch(context, look).apply { importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO }
    var on: Boolean? = null
    var onToggle: ((Boolean) -> Unit)? = null

    init {
        gravity = Gravity.CENTER_VERTICAL
        minimumHeight = look.px(64f)
        setPadding(look.px(20f), look.px(10f), look.px(20f), look.px(10f))
        val column = LinearLayout(context).apply { orientation = LinearLayout.VERTICAL; addView(titleView); addView(textView) }
        addView(column, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f).apply { marginEnd = look.px(18f) })
        addView(pill)
        isClickable = true
        isFocusable = true
        background = look.internetPressed(null)
        pill.onToggle = { onToggle?.invoke(it) }
        setOnClickListener { onToggle?.invoke(!(on == true)) }
    }

    fun bind(title: String, text: String, on: Boolean) {
        this.on = on
        pill.checked = on
        titleView.internetPut(title)
        textView.internetPut(text)
        contentDescription = title + ". " + text
    }

    override fun onInitializeAccessibilityNodeInfo(info: AccessibilityNodeInfo) {
        super.onInitializeAccessibilityNodeInfo(info)
        info.className = "android.widget.Switch"
        info.isCheckable = true
        info.isChecked = on == true
    }
}

internal fun Look.internetDynamicSwitchRow(context: Context): InternetDynamicSwitchRow = InternetDynamicSwitchRow(context, this)

/** A tappable row that TalkBack reads as one button (request rows, "Add a relay"). */
internal class InternetButtonRow(context: Context) : LinearLayout(context) {
    override fun onInitializeAccessibilityNodeInfo(info: AccessibilityNodeInfo) {
        super.onInitializeAccessibilityNodeInfo(info)
        info.className = "android.widget.Button"
        info.isClickable = true
    }
}

/** The body of a fact, read by TalkBack as one button when the fact is tappable. */
private class InternetFactBody(context: Context) : LinearLayout(context) {
    var buttonRole = false
    override fun onInitializeAccessibilityNodeInfo(info: AccessibilityNodeInfo) {
        super.onInitializeAccessibilityNodeInfo(info)
        if (buttonRole) { info.className = "android.widget.Button"; info.isClickable = true }
    }
}

/**
 * A fact: a line, a title and running text below it, read as one TalkBack stop ([description] or title and text).
 * With [onClick] the body carries the tap, the pressed background and the button role, so there is still one stop.
 */
internal fun Look.internetFact(context: Context, title: String, text: String, titleColor: Int = ink,
    description: String? = null, onClick: (() -> Unit)? = null): LinearLayout {
    val titleView = internetTitle(titleColor).apply { internetPut(title) }
    val textView = internetRunning(soft).apply { internetPut(text); setPadding(0, px(1f), 0, 0) }
    // Even rows: 13 dp below the line and 13 dp below the text, so a fact ends as far from the next line as
    // its title starts below its own line.
    return LinearLayout(context).apply {
        orientation = LinearLayout.VERTICAL
        addView(internetRule(context), LinearLayout.LayoutParams(MATCH_PARENT, 1.coerceAtLeast(px(1f))))
        val body = InternetFactBody(context).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(px(20f), px(13f), px(20f), px(13f))
            addView(titleView)
            addView(textView)
            isFocusable = true
            contentDescription = description ?: (title + ". " + text)
            if (onClick != null) {
                buttonRole = true
                isClickable = true
                background = internetPressed(null)
                setOnClickListener { onClick() }
            }
        }
        addView(body, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
    }
}

/**
 * A button of the internet pages: a disabled one looks disabled (alpha 0.4) in this one place, and TalkBack
 * says so from the same enabled state.
 */
private class InternetButton(context: Context) : TextView(context) {
    override fun setEnabled(enabled: Boolean) {
        super.setEnabled(enabled)
        alpha = if (enabled) 1f else 0.4f
    }

    /** It is a TextView to Android, and TalkBack would leave out the word "button". */
    override fun getAccessibilityClassName(): CharSequence = Button::class.java.name
}

private fun Look.internetButtonView(context: Context, color: Int): TextView = InternetButton(context).apply {
    setTextSize(TypedValue.COMPLEX_UNIT_SP, 16f)
    setTextColor(color)
    typeface = semibold
    fontFeatureSettings = "tnum"
    includeFontPadding = false
}

/** A wide filled button: the live colour, or the attention colour with [attention]. */
internal fun Look.internetFilledButton(context: Context, label: String, attention: Boolean = false, plain: Boolean = false, onClick: () -> Unit): TextView {
    val bg = when { plain -> bar; attention -> wait; else -> live }
    val fg = when { plain -> ink; attention -> onWait; else -> onLive }
    return internetButtonView(context, fg).apply {
        text = label
        letterSpacing = -0.008f
        gravity = Gravity.CENTER
        minimumHeight = px(52f)
        setPadding(px(18f), px(8f), px(18f), px(8f))
        background = internetPressed(internetRounded(bg))
        isClickable = true
        isFocusable = true
        ellipsize = TextUtils.TruncateAt.END
        maxLines = 2
        setOnClickListener { onClick() }
    }
}

/** A button that is only its words, in [color], with room for a finger. */
internal fun Look.internetTextButton(context: Context, label: String, color: Int, onClick: () -> Unit): TextView =
    internetButtonView(context, color).apply {
        text = label
        letterSpacing = -0.008f
        gravity = Gravity.CENTER
        minimumHeight = px(52f)
        setPadding(px(18f), px(8f), px(18f), px(8f))
        background = internetPressed(null)
        isClickable = true
        isFocusable = true
        setOnClickListener { onClick() }
    }
