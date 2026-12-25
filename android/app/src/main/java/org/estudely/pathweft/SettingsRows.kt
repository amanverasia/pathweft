@file:android.annotation.SuppressLint("ViewConstructor")

package org.estudely.pathweft

import android.content.Context
import android.content.res.ColorStateList
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.drawable.ColorDrawable
import android.graphics.drawable.RippleDrawable
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.view.accessibility.AccessibilityEvent
import android.view.accessibility.AccessibilityNodeInfo
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.TextView

/** What a tap on the Settings place asks for. */
internal interface SettingsActions {
    fun toggle(switch: SettingsSwitch, on: Boolean)
    fun internetToggle(on: Boolean)
    // delivery check (D-94)
    fun deliveryCheckToggle(on: Boolean)
    // iroh trial (D-97)
    fun directCheckToggle(on: Boolean)
    fun keepRunning()
    fun open(target: SettingsTarget)
}

/** The view ids of the rows, for the tests and the phone scripts. */
internal val SETTINGS_SWITCH_IDS = mapOf(
    SettingsSwitch.START_BY_ITSELF to R.id.settings_start_by_itself,
    SettingsSwitch.FIND_PATHS to R.id.settings_find_paths,
    SettingsSwitch.PROTECT_LINKS to R.id.settings_protect_links,
    SettingsSwitch.CHANGE_KEYS to R.id.settings_change_keys,
    SettingsSwitch.SHOW_NAMES to R.id.settings_show_names,
)

internal val SETTINGS_TARGET_IDS = mapOf(
    SettingsTarget.BLOCKED_PEOPLE to R.id.settings_blocked_people,
    SettingsTarget.MAILBOX to R.id.settings_mailbox,
    SettingsTarget.INTERNET to R.id.settings_internet,
    SettingsTarget.FEEDS to R.id.settings_feeds,
    SettingsTarget.YOUR_ID to R.id.settings_your_id,
    SettingsTarget.RAW to R.id.settings_raw,
    SettingsTarget.GUIDE to R.id.settings_guide,
    SettingsTarget.REPORT to R.id.settings_report,
    SettingsTarget.TERMS to R.id.settings_terms,
    SettingsTarget.PRIVACY to R.id.settings_privacy,
    SettingsTarget.LICENCES to R.id.settings_licences,
    // delivery check (D-94)
    SettingsTarget.DELIVERY_CHECK_SENT to R.id.settings_delivery_check_sent,
)

private interface SettingsRow {
    fun accepts(item: SettingsItem): Boolean
    fun bind(item: SettingsItem)
}

private fun Look.rowTouch() =
    RippleDrawable(ColorStateList.valueOf((ink and 0x00FFFFFF) or 0x22000000), null, ColorDrawable(0xFFFFFFFF.toInt()))

private fun TextView.showText(value: String?) {
    if (value == null) { visibility = View.GONE; return }
    // Not known yet: the line keeps its room, so the rows below stay where they are when it comes.
    val shown = value.ifEmpty { " " }
    if (text.toString() != shown) text = shown
    visibility = View.VISIBLE
}

/** A row of the design: a line above it, the title and a text below it, and something at the end. */
private abstract class LineRow(context: Context, protected val look: Look) : LinearLayout(context) {
    protected val title = look.label(17.5f, look.ink, look.semibold)
    protected val text = look.label(15.5f, look.soft)
    private val paint = Paint().apply { color = look.line }

    init {
        gravity = Gravity.CENTER_VERTICAL
        minimumHeight = look.px(64f)
        setPadding(look.px(20f), look.px(10f), look.px(20f), look.px(10f))
        setWillNotDraw(false)
        background = look.rowTouch()
        isClickable = true
        isFocusable = true
        text.setPadding(0, look.px(2f), 0, 0)
        val column = LinearLayout(context).apply { orientation = VERTICAL; addView(title); addView(text) }
        addView(column, LayoutParams(0, WRAP_CONTENT, 1f).apply { marginEnd = look.px(18f) })
    }

    override fun onDraw(canvas: Canvas) {
        super.onDraw(canvas)
        canvas.drawRect(0f, 0f, width.toFloat(), 1f.coerceAtLeast(look.dp(1f)), paint)
    }
}

/** One of the four switches. The whole row is the switch: it is easier to hit, and TalkBack reads it as one. */
private class ToggleRow(context: Context, look: Look, private val actions: SettingsActions) : LineRow(context, look), SettingsRow {
    private val pill = PillSwitch(context, look)
    private var item: SettingsItem.Toggle? = null

    init {
        // The row takes the taps; the drawn switch only shows the state.
        pill.isClickable = false
        pill.isFocusable = false
        pill.importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO
        // The switch keeps 48 dp of height for its own touch area elsewhere; here only its 32 dp track counts.
        addView(pill, LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { topMargin = -look.px(8f); bottomMargin = -look.px(8f) })
        setOnClickListener { item?.let { actions.toggle(it.switch, !it.on) } }
    }

    override fun accepts(item: SettingsItem) = item is SettingsItem.Toggle

    override fun bind(item: SettingsItem) {
        item as SettingsItem.Toggle
        val changed = this.item?.on != item.on
        this.item = item
        id = SETTINGS_SWITCH_IDS.getValue(item.switch)
        title.showText(item.title)
        text.showText(item.text)
        pill.checked = item.on
        contentDescription = item.title + ". " + item.text
        // As a switch of Android does: TalkBack and the tests read the new state, not a remembered one.
        if (changed) sendAccessibilityEvent(AccessibilityEvent.TYPE_WINDOW_CONTENT_CHANGED)
    }

    override fun onInitializeAccessibilityNodeInfo(info: AccessibilityNodeInfo) {
        super.onInitializeAccessibilityNodeInfo(info)
        info.className = "android.widget.Switch"
        info.isCheckable = true
        info.isChecked = item?.on == true
    }
}

// delivery check (D-94): switch row for "Help test delivery", matching ToggleRow's Look and TalkBack role.
private class DeliveryCheckToggleRow(context: Context, look: Look, private val actions: SettingsActions) : LineRow(context, look), SettingsRow {
    private val pill = PillSwitch(context, look)
    private var item: SettingsItem.DeliveryCheckToggle? = null

    init {
        pill.isClickable = false
        pill.isFocusable = false
        pill.importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO
        addView(pill, LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { topMargin = -look.px(8f); bottomMargin = -look.px(8f) })
        setOnClickListener { item?.let { actions.deliveryCheckToggle(!it.on) } }
    }

    override fun accepts(item: SettingsItem) = item is SettingsItem.DeliveryCheckToggle

    override fun bind(item: SettingsItem) {
        item as SettingsItem.DeliveryCheckToggle
        val changed = this.item?.on != item.on
        this.item = item
        id = R.id.settings_delivery_check
        title.showText(item.title)
        text.showText(item.text)
        pill.checked = item.on
        contentDescription = item.title + ". " + item.text
        if (changed) sendAccessibilityEvent(AccessibilityEvent.TYPE_WINDOW_CONTENT_CHANGED)
    }

    override fun onInitializeAccessibilityNodeInfo(info: AccessibilityNodeInfo) {
        super.onInitializeAccessibilityNodeInfo(info)
        info.className = "android.widget.Switch"
        info.isCheckable = true
        info.isChecked = item?.on == true
    }
}

// iroh trial (D-97): switch row for "Test direct connections".
private class DirectToggleRow(context: Context, look: Look, private val actions: SettingsActions) : LineRow(context, look), SettingsRow {
    private val pill = PillSwitch(context, look)
    private var item: SettingsItem.DirectToggle? = null

    init {
        pill.isClickable = false
        pill.isFocusable = false
        pill.importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO
        addView(pill, LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { topMargin = -look.px(8f); bottomMargin = -look.px(8f) })
        setOnClickListener { item?.let { actions.directCheckToggle(!it.on) } }
    }

    override fun accepts(item: SettingsItem) = item is SettingsItem.DirectToggle

    override fun bind(item: SettingsItem) {
        item as SettingsItem.DirectToggle
        val changed = this.item?.on != item.on
        this.item = item
        id = R.id.settings_direct_check
        title.showText(item.title)
        text.showText(item.text)
        pill.checked = item.on
        contentDescription = item.title + ". " + item.text
        if (changed) sendAccessibilityEvent(AccessibilityEvent.TYPE_WINDOW_CONTENT_CHANGED)
    }

    override fun onInitializeAccessibilityNodeInfo(info: AccessibilityNodeInfo) {
        super.onInitializeAccessibilityNodeInfo(info)
        info.className = "android.widget.Switch"
        info.isCheckable = true
        info.isChecked = item?.on == true
    }
}

/**
 * The split Internet chat row (design 4.1): the words on the left open the internet page, a 1 dp divider, then the
 * pill switch, which turns internet chat on or off. TalkBack reads the words as one button and the pill as a switch.
 */
private class InternetSplitRow(context: Context, private val look: Look, private val actions: SettingsActions) : LinearLayout(context), SettingsRow {
    private val title = look.label(17.5f, look.ink, look.semibold)
    private val text = look.label(15.5f, look.soft)
    private val words = InternetWords(context).apply { orientation = VERTICAL }
    private val pill = PillSwitch(context, look)
    private val paint = Paint().apply { color = look.line }
    private var item: SettingsItem.InternetToggle? = null

    init {
        gravity = Gravity.CENTER_VERTICAL
        minimumHeight = look.px(64f)
        setPadding(look.px(20f), look.px(10f), look.px(20f), look.px(10f))
        setWillNotDraw(false)
        text.setPadding(0, look.px(2f), 0, 0)
        words.addView(title)
        words.addView(text)
        words.id = R.id.settings_internet
        words.isClickable = true
        words.isFocusable = true
        words.background = look.rowTouch()
        words.minimumHeight = look.px(48f)
        words.gravity = Gravity.CENTER_VERTICAL
        words.setOnClickListener { actions.open(SettingsTarget.INTERNET) }
        addView(words, LayoutParams(0, WRAP_CONTENT, 1f).apply { marginEnd = look.px(12f) })
        val divider = View(context).apply {
            setBackgroundColor(look.line)
            importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO
        }
        addView(divider, LayoutParams(1.coerceAtLeast(look.px(1f)), look.px(36f)).apply {
            topMargin = look.px(8f); bottomMargin = look.px(8f); marginEnd = look.px(12f)
        })
        pill.id = R.id.settings_internet_switch
        pill.contentDescription = context.getString(R.string.settings_internet)
        pill.onToggle = { actions.internetToggle(it) }
        addView(pill, LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { topMargin = -look.px(8f); bottomMargin = -look.px(8f) })
    }

    override fun onDraw(canvas: Canvas) {
        super.onDraw(canvas)
        canvas.drawRect(0f, 0f, width.toFloat(), 1f.coerceAtLeast(look.dp(1f)), paint)
    }

    override fun accepts(item: SettingsItem) = item is SettingsItem.InternetToggle

    override fun bind(item: SettingsItem) {
        item as SettingsItem.InternetToggle
        val changed = this.item?.on != item.on && this.item != null
        this.item = item
        id = R.id.settings_internet_row
        title.showText(item.title)
        text.showText(item.text)
        text.setTextColor(if (item.attention) look.wait else look.soft)
        text.typeface = if (item.attention) look.semibold else look.text
        words.contentDescription = item.description
        pill.checked = item.on
        if (changed) pill.sendAccessibilityEvent(AccessibilityEvent.TYPE_WINDOW_CONTENT_CHANGED)
    }

}

/** The words of the split row, read by TalkBack as one button. */
private class InternetWords(context: Context) : LinearLayout(context) {
    override fun onInitializeAccessibilityNodeInfo(info: AccessibilityNodeInfo) {
        super.onInitializeAccessibilityNodeInfo(info)
        info.className = "android.widget.Button"
        info.isClickable = true
    }
}

/** A row that leads on: to another screen, a dialog, or the clipboard. */
private class LinkRow(context: Context, look: Look, private val actions: SettingsActions) : LineRow(context, look), SettingsRow {
    private val arrow = ImageView(context)
    private var item: SettingsItem.Link? = null

    init {
        arrow.setImageResource(R.drawable.ic_settings_chevron)
        arrow.imageTintList = ColorStateList.valueOf(look.soft)
        arrow.importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO
        addView(arrow, LayoutParams(look.px(20f), look.px(20f)))
        setOnClickListener { item?.let { actions.open(it.target) } }
    }

    override fun accepts(item: SettingsItem) = item is SettingsItem.Link

    override fun bind(item: SettingsItem) {
        item as SettingsItem.Link
        this.item = item
        id = SETTINGS_TARGET_IDS.getValue(item.target)
        // A row with its title only is lower, but never below the 48 dp of a touch area.
        minimumHeight = look.px(if (item.text == null) 56f else 64f)
        title.showText(item.title)
        text.showText(item.text)
        contentDescription = item.description
    }

    override fun onInitializeAccessibilityNodeInfo(info: AccessibilityNodeInfo) {
        super.onInitializeAccessibilityNodeInfo(info)
        info.className = "android.widget.Button"
    }
}

/** The "Keep Pathweft running" row: a link row, its text in the attention colour while Android stops Pathweft. */
private class KeepRunningRow(context: Context, look: Look, private val actions: SettingsActions) : LineRow(context, look), SettingsRow {
    private val arrow = ImageView(context)

    init {
        arrow.setImageResource(R.drawable.ic_settings_chevron)
        arrow.imageTintList = ColorStateList.valueOf(look.soft)
        arrow.importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO
        addView(arrow, LayoutParams(look.px(20f), look.px(20f)))
        setOnClickListener { actions.keepRunning() }
    }

    override fun accepts(item: SettingsItem) = item is SettingsItem.KeepRunning

    override fun bind(item: SettingsItem) {
        item as SettingsItem.KeepRunning
        id = R.id.settings_keep_running
        minimumHeight = look.px(64f)
        title.showText(item.title)
        text.showText(item.text)
        text.setTextColor(if (item.attention) look.wait else look.soft)
        text.typeface = if (item.attention) look.semibold else look.text
        contentDescription = item.description
    }

    override fun onInitializeAccessibilityNodeInfo(info: AccessibilityNodeInfo) {
        super.onInitializeAccessibilityNodeInfo(info)
        info.className = "android.widget.Button"
    }
}

private class GapRow(context: Context, private val look: Look) : View(context), SettingsRow {
    init { importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO }

    override fun onMeasure(widthSpec: Int, heightSpec: Int) = setMeasuredDimension(getDefaultSize(0, widthSpec), look.px(16f))

    override fun accepts(item: SettingsItem) = item is SettingsItem.Gap
    override fun bind(item: SettingsItem) = Unit
}

private class CaptionRow(context: Context, look: Look) : LinearLayout(context), SettingsRow {
    private val text = look.label(14.5f, look.soft)

    init {
        setPadding(look.px(20f), look.px(14f), look.px(20f), look.px(8f))
        addView(text, LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        text.isFocusable = true
    }

    override fun accepts(item: SettingsItem) = item is SettingsItem.Caption

    override fun bind(item: SettingsItem) {
        item as SettingsItem.Caption
        if (item.key == "version") text.id = R.id.settings_version
        text.showText(item.text)
    }
}

/** Keeps the rows in order and touches a row only when its content changed, so that nothing flickers or loses focus. */
internal class SettingsRowList(private val container: ViewGroup, private val look: Look, private val actions: SettingsActions) {
    private val rows = LinkedHashMap<String, Pair<View, SettingsItem>>()

    private fun create(item: SettingsItem): View = when (item) {
        is SettingsItem.InternetToggle -> InternetSplitRow(container.context, look, actions)
        is SettingsItem.Toggle -> ToggleRow(container.context, look, actions)
        // delivery check (D-94)
        is SettingsItem.DeliveryCheckToggle -> DeliveryCheckToggleRow(container.context, look, actions)
        is SettingsItem.DirectToggle -> DirectToggleRow(container.context, look, actions)
        is SettingsItem.KeepRunning -> KeepRunningRow(container.context, look, actions)
        is SettingsItem.Link -> LinkRow(container.context, look, actions)
        is SettingsItem.Gap -> GapRow(container.context, look)
        is SettingsItem.Caption -> CaptionRow(container.context, look)
    }

    fun show(items: List<SettingsItem>) {
        val keep = items.map { it.key }.toSet()
        for (key in rows.keys.toList()) if (key !in keep) container.removeView(rows.remove(key)!!.first)
        items.forEachIndexed { index, item ->
            var entry = rows[item.key]
            if (entry != null && !(entry.first as SettingsRow).accepts(item)) {
                container.removeView(entry.first)
                entry = null
            }
            val view = entry?.first ?: create(item).also {
                container.addView(it, index, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
            }
            if (container.getChildAt(index) !== view) {
                container.removeView(view)
                container.addView(view, index, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
            }
            if (entry?.second != item) (view as SettingsRow).bind(item)
            rows[item.key] = view to item
        }
    }
}
