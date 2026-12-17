@file:android.annotation.SuppressLint("ViewConstructor")

package org.estudely.pathweft

import android.content.Context
import android.content.res.ColorStateList
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.Path
import android.graphics.drawable.ColorDrawable
import android.graphics.drawable.Drawable
import android.graphics.drawable.GradientDrawable
import android.graphics.drawable.RippleDrawable
import android.os.Build
import android.text.TextUtils
import android.util.TypedValue
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.view.accessibility.AccessibilityNodeInfo
import android.widget.Button
import android.widget.FrameLayout
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.TextView

/*
 * The rows of the Apps place and of the page of one app, drawn with plain views as in the design (mine/app.html, screens
 * "apps" and "review"). Sizes are those of the design: its pixels are dp.
 */

private fun Look.fill(color: Int, radius: Float = 12f) = GradientDrawable().apply { cornerRadius = dp(radius); setColor(color) }

private fun Look.touch(content: Drawable?) =
    RippleDrawable(ColorStateList.valueOf((ink and 0x00FFFFFF) or 0x22000000), content, if (content == null) ColorDrawable(0xFFFFFFFF.toInt()) else null)

/** A button of the design: 48 dp high, rounded, in the colour of what it does. */
internal fun Look.appsButton(context: Context, style: ButtonStyle): Button = Button(context).apply {
    val (fillColor, textColor) = when (style) {
        ButtonStyle.QUIET -> bar to ink
        ButtonStyle.GO -> live to onLive
        ButtonStyle.FIX -> wait to onWait
    }
    isAllCaps = false
    stateListAnimator = null
    background = touch(fill(fillColor))
    setTextColor(textColor)
    typeface = semibold
    setTextSize(TypedValue.COMPLEX_UNIT_SP, 16f)
    minHeight = px(48f)
    minimumHeight = px(48f)
    minWidth = 0
    minimumWidth = 0
    setPadding(px(18f), px(6f), px(18f), px(6f))
    gravity = Gravity.CENTER
}

private fun Look.rule(context: Context) = View(context).apply {
    setBackgroundColor(line)
    importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
}

private fun TextView.say(value: CharSequence?) {
    if (value.isNullOrEmpty()) { visibility = View.GONE; return }
    if (text.toString() != value.toString()) text = value
    visibility = View.VISIBLE
}

/** One row on the Apps screens. It is built once and bound again only when its item changed. */
internal interface AppsRowView {
    fun accepts(item: Any): Boolean
    fun bind(item: Any)
}

/** Keeps the rows in order and touches a row only when its content changed, so that nothing flickers or loses focus. */
internal class AppsRowList(private val container: ViewGroup, private val create: (Any) -> View, private val key: (Any) -> String) {
    private val rows = LinkedHashMap<String, Pair<View, Any>>()

    fun show(items: List<Any>) {
        val keep = items.map(key).toSet()
        for (old in rows.keys.toList()) if (old !in keep) container.removeView(rows.remove(old)!!.first)
        items.forEachIndexed { index, item ->
            var entry = rows[key(item)]
            if (entry != null && !(entry.first as AppsRowView).accepts(item)) {
                container.removeView(entry.first)
                entry = null
            }
            val view = entry?.first ?: create(item).also { container.addView(it, index, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT)) }
            if (container.getChildAt(index) !== view) {
                container.removeView(view)
                container.addView(view, index, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
            }
            if (entry?.second != item) (view as AppsRowView).bind(item)
            rows[key(item)] = view to item
        }
    }
}

/** A paragraph: soft or in the colour that needs the owner. */
internal class AppsTextRow(context: Context, private val look: Look) : LinearLayout(context), AppsRowView {
    private val text = look.label(15.5f, look.soft)

    init {
        orientation = VERTICAL
        addView(text)
        text.id = R.id.apps_note
    }

    override fun accepts(item: Any) = item is AppsItem.Intro || item is AppsItem.Note

    override fun bind(item: Any) {
        when (item) {
            is AppsItem.Intro -> {
                setPadding(look.px(20f), 0, look.px(20f), look.px(2f))
                text.setTextColor(look.soft)
                text.typeface = look.text
                text.say(item.text)
            }
            is AppsItem.Note -> {
                setPadding(look.px(20f), look.px(if (item.small) 8f else 12f), look.px(20f), look.px(4f))
                text.setTextSize(TypedValue.COMPLEX_UNIT_SP, if (item.small) 14f else 15.5f)
                text.setTextColor(if (item.tone == Tone.ATTENTION) look.wait else look.soft)
                text.typeface = if (item.tone == Tone.ATTENTION) look.semibold else look.text
                text.say(item.text)
            }
        }
    }
}

/** The title of a section, below a line unless it is the first one. */
internal class AppsHeadingRow(context: Context, private val look: Look) : LinearLayout(context), AppsRowView {
    private val rule = look.rule(context)
    private val text = look.label(15.5f, look.ink, look.semibold)

    init {
        orientation = VERTICAL
        addView(rule, LayoutParams(MATCH_PARENT, 1.coerceAtLeast(look.px(1f))))
        text.setPadding(look.px(20f), look.px(14f), look.px(20f), look.px(2f))
        addView(text)
        text.isFocusable = true
        look.heading(text)
    }

    override fun accepts(item: Any) = item is AppsItem.Heading

    override fun bind(item: Any) {
        item as AppsItem.Heading
        rule.visibility = if (item.divider) View.VISIBLE else View.GONE
        setPadding(0, look.px(if (item.divider) 8f else 0f), 0, 0)
        text.say(item.text)
    }
}

/**
 * One app: its square with a letter (the built-in chat has its icon), its name, whom it reaches and, at the end, the
 * messages kept for it or the Review button. When the room is narrow (a small phone or large text) those go below.
 */
internal class AppsRow(
    context: Context, private val look: Look, private val roomy: Boolean,
    private val open: (AppsItem.App) -> Unit,
) : LinearLayout(context), AppsRowView {
    private val face = FrameLayout(context)
    private val letter = look.label(19f, look.soft, look.bold).apply { gravity = Gravity.CENTER }
    private val icon = ImageView(context).apply { importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO }
    private val title = look.label(17.5f, look.ink, look.semibold).apply { id = R.id.apps_row_title }
    private val packageLine = look.label(14f, look.soft).apply { id = R.id.apps_row_package }
    private val text = look.label(15.5f, look.soft).apply { id = R.id.apps_row_text }
    private val side = look.label(14f, look.soft).apply { id = R.id.apps_row_side }
    private val review = look.appsButton(context, ButtonStyle.FIX).apply { id = R.id.apps_review }
    private var item: AppsItem.App? = null

    init {
        id = R.id.apps_row
        gravity = Gravity.CENTER_VERTICAL
        minimumHeight = look.px(66f)
        setPadding(look.px(20f), look.px(11f), look.px(20f), look.px(11f))
        background = look.touch(null)
        isClickable = true
        isFocusable = true
        setOnClickListener { item?.let(open) }
        face.importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO
        face.addView(letter, FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT))
        face.addView(icon, FrameLayout.LayoutParams(look.px(23f), look.px(23f), Gravity.CENTER))
        addView(face, LayoutParams(look.px(44f), look.px(44f)))
        val column = LinearLayout(context).apply {
            orientation = VERTICAL
            addView(title)
            addView(packageLine, LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { topMargin = look.px(1f) })
            addView(text, LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { topMargin = look.px(1f) })
        }
        addView(column, LayoutParams(0, WRAP_CONTENT, 1f).apply { marginStart = look.px(14f) })
        side.gravity = Gravity.END
        if (roomy) {
            addView(side, LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { marginStart = look.px(14f) })
            addView(review, LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { marginStart = look.px(14f) })
        } else {
            side.gravity = Gravity.START
            column.addView(side, LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { topMargin = look.px(4f) })
            column.addView(review, LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { topMargin = look.px(8f) })
        }
        review.setOnClickListener { item?.let(open) }
    }

    override fun accepts(item: Any) = item is AppsItem.App

    override fun bind(item: Any) {
        item as AppsItem.App
        this.item = item
        val ours = item.face == null
        face.background = look.fill(if (ours) look.tint else look.bar)
        if (ours) {
            icon.setImageResource(R.drawable.ic_chat)
            icon.imageTintList = ColorStateList.valueOf(look.live)
            icon.visibility = View.VISIBLE
            letter.visibility = View.GONE
        } else {
            icon.visibility = View.GONE
            letter.say(item.face)
        }
        title.say(item.title)
        // A package is one long word: it may break only after a dot. What is read and found stays the plain package.
        packageLine.say(item.packageLine?.replace(".", ".\u200B"))
        packageLine.contentDescription = item.packageLine
        text.say(item.text)
        // At the end of the row the count stands on two lines, as in the design; below the name it is one line.
        side.say(if (roomy) item.side else item.side?.replace("\n", " "))
        side.setTextColor(if (item.sideTone == Tone.ATTENTION) look.wait else look.soft)
        side.typeface = if (item.sideTone == Tone.ATTENTION) look.semibold else look.text
        review.visibility = if (item.review == null) View.GONE else View.VISIBLE
        if (item.review != null && review.text.toString() != item.review) review.text = item.review
        review.contentDescription = item.reviewDescription
        contentDescription = item.description
    }
}

// The page of one app.

/** What the page of one app is made of, top to bottom. The page turns an [AppsPage] into these. */
internal sealed interface AppsPageRow {
    val key: String

    data class Intro(override val key: String, val text: String, val origin: String?) : AppsPageRow
    data class Section(override val key: String, val title: String?, val text: String?, val divider: Boolean, val top: Float) : AppsPageRow
    data class Person(override val key: String, val pick: AppsPage.Pick) : AppsPageRow
    data class Note(override val key: String, val text: String, val tone: Tone) : AppsPageRow
    data class Switch(override val key: String, val setting: AppsPage.Setting) : AppsPageRow
    data class Group(override val key: String, val line: AppsPage.GroupLine) : AppsPageRow
    data class Messages(override val key: String, val messages: AppsPage.Messages) : AppsPageRow
    data class End(override val key: String, val label: String) : AppsPageRow
}

internal interface AppsPageActions {
    fun toggle(id: String)
    fun switchGroups(on: Boolean)
    fun openGroup(id: String)
    fun deleteMessages()
    fun end()
}

/** The words under the title: what the app may do, and which app it is exactly (its package and when it came). */
internal class AppsPageIntroRow(context: Context, private val look: Look) : LinearLayout(context), AppsRowView {
    private val text = look.label(15.5f, look.ink)
    private val origin = look.label(15.5f, look.soft).apply { id = R.id.apps_page_origin }

    init {
        orientation = VERTICAL
        setPadding(look.px(20f), look.px(4f), look.px(20f), 0)
        addView(text)
        addView(origin, LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { topMargin = look.px(2f) })
    }

    override fun accepts(item: Any) = item is AppsPageRow.Intro
    override fun bind(item: Any) {
        item as AppsPageRow.Intro
        text.say(item.text)
        origin.say(item.origin)
    }
}

/** The line and title above a part of the page, with its soft sentence. */
internal class AppsPageSectionRow(context: Context, private val look: Look) : LinearLayout(context), AppsRowView {
    private val rule = look.rule(context)
    private val title = look.label(15.5f, look.ink, look.semibold)
    private val text = look.label(15.5f, look.soft)

    init {
        orientation = VERTICAL
        addView(rule, LayoutParams(MATCH_PARENT, 1.coerceAtLeast(look.px(1f))))
        title.setPadding(look.px(20f), look.px(14f), look.px(20f), 0)
        addView(title)
        text.setPadding(look.px(20f), look.px(2f), look.px(20f), look.px(4f))
        addView(text)
        look.heading(title)
    }

    override fun accepts(item: Any) = item is AppsPageRow.Section
    override fun bind(item: Any) {
        item as AppsPageRow.Section
        rule.visibility = if (item.divider) View.VISIBLE else View.GONE
        setPadding(0, look.px(item.top), 0, 0)
        title.say(item.title)
        // Without a title the sentence starts right below the line.
        text.setPadding(look.px(20f), look.px(if (item.title == null) 14f else 2f), look.px(20f), look.px(4f))
        text.say(item.text)
    }
}

/** The box of a person on the page: an outline, or filled with a tick. */
internal class AppsPickBox(context: Context, private val look: Look) : View(context) {
    private val paint = Paint(Paint.ANTI_ALIAS_FLAG)
    private val tick = Path()
    var checked = false
        set(value) { if (field != value) { field = value; invalidate() } }

    init { importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO }

    override fun onMeasure(widthSpec: Int, heightSpec: Int) = setMeasuredDimension(look.px(24f), look.px(24f))

    override fun onDraw(canvas: Canvas) {
        val size = width.toFloat()
        val radius = look.dp(7f)
        if (checked) {
            paint.style = Paint.Style.FILL
            paint.color = look.live
            canvas.drawRoundRect(0f, 0f, size, size, radius, radius, paint)
            // The tick of the design: "m5 12.5 4.5 4.5L19 7.5" in a 24 square, drawn 17 dp wide in the middle.
            val scale = look.dp(17f) / 24f
            val start = (size - look.dp(17f)) / 2
            tick.reset()
            tick.moveTo(start + 5f * scale, start + 12.5f * scale)
            tick.lineTo(start + 9.5f * scale, start + 17f * scale)
            tick.lineTo(start + 19f * scale, start + 7.5f * scale)
            paint.style = Paint.Style.STROKE
            paint.strokeWidth = 3f * scale
            paint.strokeCap = Paint.Cap.ROUND
            paint.strokeJoin = Paint.Join.ROUND
            paint.color = look.onLive
            canvas.drawPath(tick, paint)
        } else {
            val stroke = look.dp(2f)
            paint.style = Paint.Style.STROKE
            paint.strokeWidth = stroke
            paint.color = look.none
            canvas.drawRoundRect(stroke / 2, stroke / 2, size - stroke / 2, size - stroke / 2, radius - stroke / 2, radius - stroke / 2, paint)
        }
    }
}

/** One of the owner's people, with the box that says whether the app may reach them. */
internal class AppsPickRow(context: Context, private val look: Look, private val actions: AppsPageActions) : LinearLayout(context), AppsRowView {
    private val box = AppsPickBox(context, look)
    private val name = look.label(17.5f, look.ink, look.semibold)
    private val text = look.label(15.5f, look.soft)
    private var pick: AppsPage.Pick? = null

    init {
        id = R.id.apps_page_person
        gravity = Gravity.CENTER_VERTICAL
        minimumHeight = look.px(50f)
        setPadding(look.px(20f), look.px(6f), look.px(20f), look.px(6f))
        background = look.touch(null)
        isClickable = true
        isFocusable = true
        setOnClickListener { pick?.let { actions.toggle(it.id) } }
        addView(box)
        val column = LinearLayout(context).apply { orientation = VERTICAL; addView(name); addView(text) }
        addView(column, LayoutParams(0, WRAP_CONTENT, 1f).apply { marginStart = look.px(16f) })
    }

    override fun accepts(item: Any) = item is AppsPageRow.Person
    override fun bind(item: Any) {
        item as AppsPageRow.Person
        pick = item.pick
        box.checked = item.pick.checked
        name.say(item.pick.name)
        text.say(item.pick.text)
        contentDescription = item.pick.description
        // From Android 11 the words of the state are set, which also tells TalkBack at once that it changed (also by
        // Undo or Save, without a tap on this row). Before, the tap's own event carries the new state below.
        if (Build.VERSION.SDK_INT >= 30 && stateDescription?.toString() != item.pick.state) stateDescription = item.pick.state
    }

    override fun onInitializeAccessibilityNodeInfo(info: AccessibilityNodeInfo) {
        super.onInitializeAccessibilityNodeInfo(info)
        info.className = "android.widget.CheckBox"
        info.isCheckable = true
        @Suppress("DEPRECATION") // The newer form needs Android 16.
        info.isChecked = pick?.checked == true
    }
}

/** A setting with the switch of the design: the Groups permission of the app. */
internal class AppsPageSwitchRow(context: Context, private val look: Look, private val actions: AppsPageActions) : LinearLayout(context), AppsRowView {
    private val rule = look.rule(context)
    private val title = look.label(17.5f, look.ink, look.semibold)
    private val text = look.label(15.5f, look.soft)
    private val switch = PillSwitch(context, look).apply { id = R.id.app_groups_switch }

    init {
        orientation = VERTICAL
        setPadding(0, look.px(12f), 0, 0)
        addView(rule, LayoutParams(MATCH_PARENT, 1.coerceAtLeast(look.px(1f))))
        val row = LinearLayout(context).apply {
            gravity = Gravity.CENTER_VERTICAL
            setPadding(look.px(20f), look.px(10f), look.px(20f), look.px(10f))
        }
        val column = LinearLayout(context).apply { orientation = VERTICAL; addView(title); addView(text) }
        row.addView(column, LayoutParams(0, WRAP_CONTENT, 1f).apply { marginEnd = look.px(18f) })
        row.addView(switch)
        addView(row)
        switch.onToggle = { actions.switchGroups(it) }
    }

    override fun accepts(item: Any) = item is AppsPageRow.Switch
    override fun bind(item: Any) {
        item as AppsPageRow.Switch
        title.say(item.setting.title)
        text.say(item.setting.text)
        switch.checked = item.setting.on
        switch.contentDescription = item.setting.description
    }
}

/** One group of the app. A tap opens the group's own page, where it can be forgotten. */
internal class AppsPageGroupRow(context: Context, private val look: Look, private val actions: AppsPageActions) : LinearLayout(context), AppsRowView {
    private val name = look.label(16.5f, look.ink, look.semibold)
    private val text = look.label(15f, look.soft)
    private val attention = look.label(15f, look.wait, look.semibold)
    private val arrow = ImageView(context)
    private var line: AppsPage.GroupLine? = null

    init {
        id = R.id.apps_page_group
        gravity = Gravity.CENTER_VERTICAL
        minimumHeight = look.px(56f)
        setPadding(look.px(20f), look.px(8f), look.px(16f), look.px(8f))
        background = look.touch(null)
        isClickable = true
        isFocusable = true
        setOnClickListener { line?.let { actions.openGroup(it.id) } }
        val column = LinearLayout(context).apply { orientation = VERTICAL; addView(name); addView(text); addView(attention) }
        addView(column, LayoutParams(0, WRAP_CONTENT, 1f))
        arrow.setImageResource(R.drawable.ic_apps_open)
        arrow.imageTintList = ColorStateList.valueOf(look.soft)
        arrow.importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO
        addView(arrow, LayoutParams(look.px(20f), look.px(20f)).apply { marginStart = look.px(12f) })
    }

    override fun accepts(item: Any) = item is AppsPageRow.Group
    override fun bind(item: Any) {
        item as AppsPageRow.Group
        line = item.line
        name.say(item.line.name)
        text.say(item.line.text)
        attention.say(item.line.attention)
        contentDescription = item.line.description
    }
}

/** What the node keeps for the app, and the button that deletes it. */
internal class AppsPageMessagesRow(context: Context, private val look: Look, private val actions: AppsPageActions) : LinearLayout(context), AppsRowView {
    private val rule = look.rule(context)
    private val title = look.label(17.5f, look.ink, look.semibold)
    private val text = look.label(15.5f, look.soft)
    private val attention = look.label(15.5f, look.wait, look.semibold)
    private val delete = look.appsButton(context, ButtonStyle.QUIET).apply { id = R.id.apps_page_delete_messages }

    init {
        id = R.id.apps_page_messages
        orientation = VERTICAL
        setPadding(0, look.px(12f), 0, 0)
        addView(rule, LayoutParams(MATCH_PARENT, 1.coerceAtLeast(look.px(1f))))
        val column = LinearLayout(context).apply {
            orientation = VERTICAL
            setPadding(look.px(20f), look.px(12f), look.px(20f), 0)
            addView(title)
            addView(text, LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { topMargin = look.px(2f) })
            addView(attention, LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { topMargin = look.px(2f) })
            addView(delete, LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { topMargin = look.px(10f) })
        }
        addView(column)
        delete.setOnClickListener { actions.deleteMessages() }
    }

    override fun accepts(item: Any) = item is AppsPageRow.Messages
    override fun bind(item: Any) {
        item as AppsPageRow.Messages
        title.say(item.messages.title)
        text.say(item.messages.text)
        attention.say(item.messages.attention)
        delete.visibility = if (item.messages.delete == null) View.GONE else View.VISIBLE
        if (item.messages.delete != null && delete.text.toString() != item.messages.delete) delete.text = item.messages.delete
    }
}

/** Ending the access, at the end of the page in the colour that needs the owner, as "Block Anna" on a person's page. */
internal class AppsPageEndRow(context: Context, private val look: Look, private val actions: AppsPageActions) : LinearLayout(context), AppsRowView {
    private val rule = look.rule(context)
    private val button = look.label(16f, look.wait, look.semibold)

    init {
        orientation = VERTICAL
        setPadding(0, look.px(12f), 0, 0)
        addView(rule, LayoutParams(MATCH_PARENT, 1.coerceAtLeast(look.px(1f))))
        button.id = R.id.apps_page_end
        button.gravity = Gravity.CENTER_VERTICAL
        button.minHeight = look.px(48f)
        button.setPadding(look.px(20f), look.px(4f), look.px(20f), look.px(4f))
        button.background = look.touch(null)
        button.isClickable = true
        button.isFocusable = true
        button.setOnClickListener { actions.end() }
        button.accessibilityDelegate = object : View.AccessibilityDelegate() {
            override fun onInitializeAccessibilityNodeInfo(host: View, info: AccessibilityNodeInfo) {
                super.onInitializeAccessibilityNodeInfo(host, info)
                info.className = "android.widget.Button"
            }
        }
        addView(button, LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = look.px(4f) })
    }

    override fun accepts(item: Any) = item is AppsPageRow.End
    override fun bind(item: Any) {
        item as AppsPageRow.End
        button.say(item.label)
    }
}

/** A soft sentence on the page, or one in the colour that needs the owner. */
internal class AppsPageNoteRow(context: Context, private val look: Look) : LinearLayout(context), AppsRowView {
    private val text = look.label(15.5f, look.soft)

    init {
        orientation = VERTICAL
        addView(text)
    }

    override fun accepts(item: Any) = item is AppsPageRow.Note
    override fun bind(item: Any) {
        item as AppsPageRow.Note
        setPadding(look.px(20f), look.px(6f), look.px(20f), look.px(6f))
        text.setTextColor(if (item.tone == Tone.ATTENTION) look.wait else look.soft)
        text.say(item.text)
    }
}

/** The top of the page: back, and the name of the app. */
internal class AppsPageHead(context: Context, look: Look, back: () -> Unit, backDescription: String) : LinearLayout(context) {
    val title = look.label(23f, look.ink, look.bold).apply {
        id = R.id.apps_page_title
        maxLines = 2
        ellipsize = TextUtils.TruncateAt.END
        look.heading(this)
    }

    init {
        gravity = Gravity.CENTER_VERTICAL
        minimumHeight = look.px(60f)
        setPadding(look.px(4f), 0, look.px(20f), 0)
        val arrow = ImageView(context).apply {
            id = R.id.apps_page_back
            setImageResource(R.drawable.ic_apps_back)
            imageTintList = ColorStateList.valueOf(look.ink)
            scaleType = ImageView.ScaleType.CENTER_INSIDE
            setPadding(look.px(11f), look.px(11f), look.px(11f), look.px(11f))
            background = look.touch(null)
            isClickable = true
            isFocusable = true
            contentDescription = backDescription
            setOnClickListener { back() }
        }
        addView(arrow, LayoutParams(look.px(48f), look.px(48f)))
        addView(title, LayoutParams(0, WRAP_CONTENT, 1f).apply { marginStart = look.px(4f) })
    }
}
