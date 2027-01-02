@file:android.annotation.SuppressLint("ViewConstructor")

package org.estudely.pathweft

import android.content.Context
import android.content.res.ColorStateList
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.drawable.ColorDrawable
import android.graphics.drawable.Drawable
import android.graphics.drawable.GradientDrawable
import android.graphics.drawable.RippleDrawable
import android.os.Build
import android.text.TextUtils
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.view.accessibility.AccessibilityNodeInfo
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.PopupWindow
import android.widget.TextView

/*
 * The rows of the page of one person and of the list of people, drawn with plain views as in mine/app.html ("person").
 * Sizes are those of the design: its pixels are dp, its font sizes sp.
 */

/** What a tap on the page of a person asks for. */
internal interface PersonActions {
    fun run(action: PersonAction)
    fun setStrict(on: Boolean)
}

private fun Look.personRounded(color: Int, radius: Float = 12f) = GradientDrawable().apply { cornerRadius = dp(radius); setColor(color) }

private fun Look.personPressed(content: Drawable?) =
    RippleDrawable(ColorStateList.valueOf((ink and 0x00FFFFFF) or 0x22000000), content, if (content == null) ColorDrawable(0xFFFFFFFF.toInt()) else null)

private fun Look.personRule(context: Context) = View(context).apply { setBackgroundColor(line) }

private fun Look.personColor(tone: PersonTone) = when (tone) {
    PersonTone.INK -> ink
    PersonTone.SOFT -> soft
    PersonTone.LIVE -> live
    PersonTone.ATTENTION -> wait
}

/** DM Sans's own line is 1.302 em high; running text in the design has 1.38. */
private const val PERSON_RUNNING_LINE = 1.38f / 1.302f

/** Running text as in the design: 15.5 sp, letters 0.008 em closer, lines 1.38 high. */
private fun Look.personRunning(color: Int, size: Float = 15.5f, font: android.graphics.Typeface = text): TextView =
    label(size, color, font).apply { letterSpacing = -0.008f; setLineSpacing(0f, PERSON_RUNNING_LINE) }

/** A title of a fact or a stop as in the design: 17.5 sp, letters 0.018 em closer. */
private fun Look.personTitle(size: Float = 17.5f): TextView = label(size, ink, semibold).apply { letterSpacing = -0.018f }

private fun TextView.personPut(value: CharSequence?) {
    if (value.isNullOrEmpty()) { visibility = View.GONE; return }
    if (text.toString() != value.toString()) text = value
    visibility = View.VISIBLE
}

/** The top of a page that is not a place: Back, the [title], and the menu when there is one. */
internal class PersonHead(context: Context, look: Look, back: () -> Unit, more: (() -> Unit)?) : LinearLayout(context) {
    val title: TextView = look.label(23f, look.ink, look.bold).apply {
        id = R.id.person_title
        letterSpacing = -0.035f
        look.heading(this)
        maxLines = 3
        ellipsize = TextUtils.TruncateAt.END
    }
    val more = ImageView(context)

    init {
        gravity = Gravity.CENTER_VERTICAL
        minimumHeight = look.px(60f)
        setPadding(look.px(4f), 0, look.px(4f), 0)
        fun icon(view: ImageView, image: Int, description: Int, size: Float, tap: () -> Unit) = view.apply {
            setImageResource(image)
            imageTintList = ColorStateList.valueOf(look.ink)
            scaleType = ImageView.ScaleType.FIT_CENTER
            val inset = look.px((48f - size) / 2)
            setPadding(inset, inset, inset, inset)
            contentDescription = context.getString(description)
            background = look.personPressed(null)
            setOnClickListener { tap() }
        }
        addView(icon(ImageView(context), R.drawable.ic_person_back, R.string.person_back, 25f, back).apply { id = R.id.person_back },
            LayoutParams(look.px(48f), look.px(48f)))
        addView(title, LayoutParams(0, WRAP_CONTENT, 1f))
        if (more != null) addView(icon(this.more, R.drawable.ic_person_more, R.string.person_more, 24f, more).apply { id = R.id.person_more },
            LayoutParams(look.px(48f), look.px(48f)))
    }
}

/** One row of the page. It is built once and bound again only when its [PersonItem] changed. */
internal interface PersonRowView {
    fun accepts(item: PersonItem): Boolean
    fun bind(item: PersonItem)
}

/** The state of the path: a title in the colour of the state, and what is known below it. */
internal class PersonStatusRow(context: Context, private val look: Look) : LinearLayout(context), PersonRowView {
    private val title = look.personTitle()
    private val lines = LinearLayout(context).apply { orientation = VERTICAL }

    init {
        id = R.id.person_status
        orientation = VERTICAL
        setPadding(look.px(20f), look.px(2f), look.px(20f), 0)
        addView(title)
        addView(lines)
        isFocusable = true
    }

    override fun accepts(item: PersonItem) = item is PersonItem.Status

    override fun bind(item: PersonItem) {
        item as PersonItem.Status
        title.personPut(item.title)
        title.setTextColor(look.personColor(item.tone))
        while (lines.childCount > item.lines.size) lines.removeViewAt(lines.childCount - 1)
        item.lines.forEachIndexed { index, (text, tone) ->
            val line = lines.getChildAt(index) as? TextView ?: look.personRunning(look.soft).also {
                it.setPadding(0, look.px(1f), 0, 0)
                lines.addView(it)
            }
            line.personPut(text)
            line.setTextColor(look.personColor(tone))
            line.typeface = if (tone == PersonTone.ATTENTION) look.semibold else look.text
        }
        contentDescription = item.description
    }
}

/**
 * One stop on the way. The line runs down at x = 34 through every leg; this phone and the person are filled dots,
 * each device in between an open ring. The dot sits in the middle of the first line of the title.
 */
internal class PersonLegView(context: Context, private val look: Look) : LinearLayout(context) {
    private val paint = Paint(Paint.ANTI_ALIAS_FLAG)
    private val title = look.personTitle()
    private val linkIcon = ImageView(context).apply { importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO }
    private val linkText = look.personRunning(look.soft)
    private val link = LinearLayout(context).apply {
        gravity = Gravity.CENTER_VERTICAL
        addView(linkIcon, LayoutParams(look.px(17f), look.px(17f)).apply { marginEnd = look.px(6f) })
        addView(linkText)
    }
    private val note = look.personRunning(look.soft)
    private val column = LinearLayout(context).apply {
        orientation = VERTICAL
        addView(title)
        addView(link)
        addView(note)
    }
    private var leg: PersonLeg? = null

    init {
        setWillNotDraw(false)
        addView(column, LayoutParams(0, WRAP_CONTENT, 1f).apply { marginStart = look.px(GUTTER) })
        isFocusable = true
    }

    fun show(next: PersonLeg) {
        leg = next
        title.personPut(next.title)
        linkText.personPut(next.linkText)
        link.visibility = if (next.linkText == null) GONE else VISIBLE
        linkIcon.setImageResource(when (next.link) {
            PersonLeg.Link.BLUETOOTH -> R.drawable.ic_bt
            PersonLeg.Link.WIFI -> R.drawable.ic_wifi
            else -> R.drawable.ic_net
        })
        linkIcon.imageTintList = ColorStateList.valueOf(look.soft)
        note.personPut(next.note)
        // The person stands a little apart from the last device; every other stop keeps room below it.
        val last = next.kind == PersonLeg.Kind.PERSON
        setPadding(0, if (last) look.px(6f) else 0, 0, if (last) 0 else look.px(22f))
        contentDescription = listOf(next.title, next.linkText, next.note).filter { !it.isNullOrBlank() }.joinToString(". ")
        invalidate()
    }

    override fun onDraw(canvas: Canvas) {
        val shown = leg ?: return
        val x = look.dp(TRUNK_X)
        val dot = column.top + title.top + title.lineHeight / 2f
        paint.strokeCap = Paint.Cap.ROUND
        paint.style = Paint.Style.STROKE
        paint.strokeWidth = look.dp(3f)
        paint.color = look.live
        when (shown.kind) {
            PersonLeg.Kind.PHONE -> canvas.drawLine(x, dot, x, height.toFloat() + look.dp(2f), paint)
            PersonLeg.Kind.DEVICES -> canvas.drawLine(x, -look.dp(2f), x, height.toFloat() + look.dp(2f), paint)
            PersonLeg.Kind.PERSON -> canvas.drawLine(x, -look.dp(2f), x, dot, paint)
        }
        if (shown.kind == PersonLeg.Kind.DEVICES) {
            // A stop that may not be there has no ring: only the line runs past it.
            for (ring in 0 until shown.rings) {
                val y = dot + ring * look.dp(RING_STEP)
                if (ring > 0 && y > height - look.dp(8f)) break
                paint.style = Paint.Style.FILL
                paint.color = look.ground
                canvas.drawCircle(x, y, look.dp(6f), paint)
                paint.style = Paint.Style.STROKE
                paint.strokeWidth = look.dp(2.8f)
                paint.color = look.live
                canvas.drawCircle(x, y, look.dp(6f), paint)
            }
        } else {
            paint.style = Paint.Style.FILL
            paint.color = look.live
            canvas.drawCircle(x, dot, look.dp(7.5f), paint)
        }
    }

    companion object {
        const val GUTTER = 66f
        const val TRUNK_X = 34f
        const val RING_STEP = 20f
    }
}

internal class PersonRouteRow(context: Context, private val look: Look) : LinearLayout(context), PersonRowView {
    init {
        id = R.id.person_route
        orientation = VERTICAL
        setPadding(0, look.px(14f), look.px(20f), 0)
    }

    override fun accepts(item: PersonItem) = item is PersonItem.Route

    override fun bind(item: PersonItem) {
        item as PersonItem.Route
        while (childCount > item.legs.size) removeViewAt(childCount - 1)
        item.legs.forEachIndexed { index, leg ->
            val view = getChildAt(index) as? PersonLegView ?: PersonLegView(context, look).also { addView(it, LayoutParams(MATCH_PARENT, WRAP_CONTENT)) }
            view.show(leg)
        }
    }
}

/** A wide button with an icon before its label, the two centred together. */
internal class PersonWideButton(context: Context, private val look: Look, icon: Int) : LinearLayout(context) {
    private val image = ImageView(context)
    val label = look.label(16f, look.onLive, look.semibold).apply { letterSpacing = -0.008f }

    init {
        gravity = Gravity.CENTER
        minimumHeight = look.px(48f)
        setPadding(look.px(18f), look.px(4f), look.px(18f), look.px(4f))
        isClickable = true
        isFocusable = true
        background = look.personPressed(look.personRounded(look.live))
        image.setImageResource(icon)
        image.imageTintList = ColorStateList.valueOf(look.onLive)
        image.importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO
        addView(image, LayoutParams(look.px(20f), look.px(20f)).apply { marginEnd = look.px(9f) })
        label.gravity = Gravity.CENTER
        addView(label, LayoutParams(WRAP_CONTENT, WRAP_CONTENT))
    }

    override fun onInitializeAccessibilityNodeInfo(info: AccessibilityNodeInfo) {
        super.onInitializeAccessibilityNodeInfo(info)
        info.className = "android.widget.Button"
    }
}

internal class PersonWriteRow(context: Context, look: Look, private val actions: PersonActions) : LinearLayout(context), PersonRowView {
    private val button = PersonWideButton(context, look, R.drawable.ic_person_write).apply { id = R.id.person_write }

    init {
        setPadding(look.px(20f), look.px(14f), look.px(20f), 0)
        addView(button, LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        button.setOnClickListener { actions.run(PersonAction.WRITE) }
    }

    override fun accepts(item: PersonItem) = item is PersonItem.Write

    override fun bind(item: PersonItem) {
        item as PersonItem.Write
        button.label.personPut(item.label)
        button.contentDescription = item.label
    }
}

/** E-148 V: the Pages row under Write: title, a second line when known, and the arrow that opens "Pages by …". */
internal class PersonPagesRow(context: Context, private val look: Look, private val actions: PersonActions) : LinearLayout(context), PersonRowView {
    private val title = look.personTitle(16.5f)
    private val line = look.personRunning(look.soft)
    private var item: PersonItem.Pages? = null

    init {
        id = R.id.person_pages
        gravity = Gravity.CENTER_VERTICAL
        minimumHeight = look.px(60f)
        setPadding(look.px(20f), look.px(8f), look.px(16f), look.px(8f))
        background = look.personPressed(null)
        isClickable = true
        isFocusable = true
        val column = LinearLayout(context).apply { orientation = VERTICAL; addView(title); addView(line) }
        addView(column, LayoutParams(0, WRAP_CONTENT, 1f))
        addView(ImageView(context).apply {
            setImageResource(R.drawable.ic_person_open)
            imageTintList = ColorStateList.valueOf(look.soft)
            importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO
        }, LayoutParams(look.px(20f), look.px(20f)))
        setOnClickListener { actions.run(PersonAction.PAGES) }
    }

    override fun accepts(item: PersonItem) = item is PersonItem.Pages

    override fun bind(item: PersonItem) {
        item as PersonItem.Pages
        this.item = item
        title.personPut(item.label)
        line.personPut(item.line)
        contentDescription = listOfNotNull(item.label, item.line).joinToString(", ")
    }
}

/**
 * The groups of the safety code in columns, three when they fit, otherwise two or one: with the largest text on a
 * small phone a group is never broken.
 */
internal class PersonCodeGrid(context: Context, private val look: Look) : ViewGroup(context) {
    private var columns = 3
    private val widths = IntArray(3)

    fun show(groups: List<String>) {
        while (childCount > groups.size) removeViewAt(childCount - 1)
        groups.forEachIndexed { index, group ->
            val view = getChildAt(index) as? TextView ?: look.label(19f, look.ink, look.semibold).also {
                it.letterSpacing = 0.03f
                it.maxLines = 1
                it.importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO
                addView(it)
            }
            view.personPut(group)
        }
    }

    override fun onMeasure(widthSpec: Int, heightSpec: Int) {
        val width = MeasureSpec.getSize(widthSpec)
        val unbounded = MeasureSpec.makeMeasureSpec(0, MeasureSpec.UNSPECIFIED)
        var widest = 0
        var tallest = 0
        for (index in 0 until childCount) {
            val child = getChildAt(index)
            child.measure(unbounded, unbounded)
            widest = maxOf(widest, child.measuredWidth)
            tallest = maxOf(tallest, child.measuredHeight)
        }
        val gap = look.px(COLUMN_GAP)
        columns = (3 downTo 1).firstOrNull { it * widest + (it - 1) * gap <= width - paddingLeft - paddingRight } ?: 1
        val rows = if (childCount == 0) 0 else (childCount + columns - 1) / columns
        val height = paddingTop + paddingBottom + rows * tallest + (rows - 1).coerceAtLeast(0) * look.px(ROW_GAP)
        setMeasuredDimension(width, resolveSize(height, heightSpec))
    }

    override fun onLayout(changed: Boolean, left: Int, top: Int, right: Int, bottom: Int) {
        // Every column is as wide as the widest group of its column, as in the design's grid of max-content columns.
        widths.fill(0)
        for (index in 0 until childCount) widths[index % columns] = maxOf(widths[index % columns], getChildAt(index).measuredWidth)
        val rtl = layoutDirection == LAYOUT_DIRECTION_RTL
        var y = paddingTop
        for (start in 0 until childCount step columns) {
            var x = 0
            var tallest = 0
            for (column in 0 until columns) {
                val child = getChildAt(start + column) ?: break
                val from = if (rtl) right - left - paddingRight - x - child.measuredWidth else paddingLeft + x
                child.layout(from, y, from + child.measuredWidth, y + child.measuredHeight)
                x += widths[column] + look.px(COLUMN_GAP)
                tallest = maxOf(tallest, child.measuredHeight)
            }
            y += tallest + look.px(ROW_GAP)
        }
    }

    private companion object {
        const val COLUMN_GAP = 22f
        const val ROW_GAP = 2f
    }
}

/** The facts start apart from what is above them, each with a line on top. */
private fun LinearLayout.personFactTop(look: Look, gapAbove: Float) {
    orientation = LinearLayout.VERTICAL
    setPadding(0, look.px(gapAbove), 0, 0)
    addView(look.personRule(context), LinearLayout.LayoutParams(MATCH_PARENT, 1.coerceAtLeast(look.px(1f))))
}

internal class PersonCodeRow(context: Context, look: Look) : LinearLayout(context), PersonRowView {
    private val title = look.personTitle()
    private val grid = PersonCodeGrid(context, look)
    private val text = look.personRunning(look.soft)
    private val body = LinearLayout(context).apply {
        id = R.id.person_code
        orientation = VERTICAL
        setPadding(look.px(20f), look.px(13f), look.px(20f), look.px(13f))
        addView(title)
        grid.setPadding(0, look.px(3f), 0, look.px(4f))
        addView(grid, LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        addView(text)
        isFocusable = true
    }

    init {
        personFactTop(look, 16f)
        addView(body, LayoutParams(MATCH_PARENT, WRAP_CONTENT))
    }

    override fun accepts(item: PersonItem) = item is PersonItem.Code

    override fun bind(item: PersonItem) {
        item as PersonItem.Code
        title.personPut(item.title)
        grid.show(item.groups)
        grid.visibility = if (item.groups.isEmpty()) GONE else VISIBLE
        text.personPut(item.text)
        body.contentDescription = item.description
    }
}

internal class PersonFactRow(context: Context, look: Look) : LinearLayout(context), PersonRowView {
    private val title = look.personTitle()
    private val text = look.personRunning(look.soft)
    private val body = LinearLayout(context).apply {
        orientation = VERTICAL
        setPadding(look.px(20f), look.px(13f), look.px(20f), look.px(13f))
        addView(title)
        addView(text, LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { topMargin = look.px(1f) })
        isFocusable = true
    }

    init {
        personFactTop(look, 0f)
        addView(body, LayoutParams(MATCH_PARENT, WRAP_CONTENT))
    }

    override fun accepts(item: PersonItem) = item is PersonItem.Fact

    override fun bind(item: PersonItem) {
        item as PersonItem.Fact
        body.id = when (item.key) {
            "keys" -> R.id.person_keys
            "apps" -> R.id.person_apps
            else -> View.NO_ID
        }
        title.personPut(item.title)
        text.personPut(item.text)
        body.contentDescription = item.title + ". " + item.text
    }
}

internal class PersonNoteRow(context: Context, private val look: Look) : LinearLayout(context), PersonRowView {
    private val text = look.personRunning(look.soft)

    init {
        setPadding(look.px(20f), 0, look.px(20f), look.px(12f))
        addView(text)
        text.isFocusable = true
    }

    override fun accepts(item: PersonItem) = item is PersonItem.Note

    override fun bind(item: PersonItem) {
        item as PersonItem.Note
        text.personPut(item.text)
        text.setTextColor(look.personColor(item.tone))
        text.typeface = if (item.tone == PersonTone.ATTENTION) look.semibold else look.text
    }
}

/** D-142 quiet safety-code mark row: status text and a Check button while unchecked. */
internal class PersonSafetyCodeRow(context: Context, look: Look, private val actions: PersonActions) : LinearLayout(context), PersonRowView {
    private val text = look.personRunning(look.soft).apply { id = R.id.person_safety_code }
    private val button = look.label(16f, look.wait, look.semibold).apply {
        id = R.id.person_safety_check
        letterSpacing = -0.008f
        gravity = Gravity.CENTER_VERTICAL
        minimumHeight = look.px(48f)
        minWidth = look.px(48f)
        setPadding(look.px(12f), 0, look.px(20f), 0)
        background = look.personPressed(null)
        isClickable = true
        isFocusable = true
    }
    private var item: PersonItem.SafetyCodeMark? = null

    init {
        orientation = HORIZONTAL
        gravity = Gravity.CENTER_VERTICAL
        setPadding(look.px(20f), 0, 0, look.px(10f))
        addView(text, LayoutParams(0, WRAP_CONTENT, 1f))
        addView(button, LayoutParams(WRAP_CONTENT, WRAP_CONTENT))
        button.setOnClickListener { item?.action?.let { actions.run(it) } }
    }

    override fun accepts(item: PersonItem) = item is PersonItem.SafetyCodeMark

    override fun bind(item: PersonItem) {
        item as PersonItem.SafetyCodeMark
        this.item = item
        text.personPut(item.text)
        button.personPut(item.button)
        button.contentDescription = item.button
        button.visibility = if (item.button == null) GONE else VISIBLE
    }
}

/** Something that waits for the owner, as on the Network screen: one sentence and one button. */
internal class PersonNeedRow(context: Context, look: Look, private val actions: PersonActions) : LinearLayout(context), PersonRowView {
    private val text = look.personRunning(look.ink)
    private val button = look.label(16f, look.onWait, look.semibold).apply { letterSpacing = -0.008f }
    private var item: PersonItem.Need? = null

    init {
        setPadding(look.px(20f), 0, look.px(20f), look.px(12f))
        button.apply {
            id = R.id.person_restart_answer
            gravity = Gravity.CENTER
            minHeight = look.px(48f)
            minWidth = look.px(48f)
            setPadding(look.px(18f), 0, look.px(18f), 0)
            background = look.personPressed(look.personRounded(look.wait))
            isClickable = true
            isFocusable = true
            setOnClickListener { item?.let { actions.run(it.action) } }
        }
        val card = LinearLayout(context).apply {
            orientation = VERTICAL
            background = look.personRounded(look.waitTint)
            setPadding(look.px(16f), look.px(14f), look.px(16f), look.px(14f))
            addView(text)
            addView(button, LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { topMargin = look.px(10f) })
        }
        addView(card, LayoutParams(MATCH_PARENT, WRAP_CONTENT))
    }

    override fun accepts(item: PersonItem) = item is PersonItem.Need

    override fun bind(item: PersonItem) {
        item as PersonItem.Need
        this.item = item
        text.personPut(item.text)
        button.personPut(item.button)
        button.contentDescription = item.button
    }
}

/**
 * The internet card under "Write to …" (D-95, picture 8): a plain row when the chat is on, otherwise a
 * grey card with the globe tile, its title and text, and one small button. Built once per state kind and
 * rebound in place, so a refresh neither flickers nor moves the button under a finger; a second tap
 * within a second is turned away by the page, not by disabling here (a cancelled Turn on sheet must
 * leave the button usable).
 */
internal class PersonInternetRow(context: Context, private val look: Look, private val actions: PersonActions) : LinearLayout(context), PersonRowView {
    private var item: PersonItem.InternetCard? = null
    private val plainTitle = look.personTitle()
    private val plainText = look.personRunning(look.live, font = look.semibold)
    private val plainButton = look.label(16f, look.wait, look.semibold).apply {
        id = R.id.person_internet_plain_button
        letterSpacing = -0.008f
        gravity = Gravity.CENTER_VERTICAL
        minimumHeight = look.px(48f)
        minWidth = look.px(48f)
        setPadding(look.px(12f), 0, 0, 0)
        background = look.personPressed(null)
        isClickable = true
        isFocusable = true
        setOnClickListener { item?.action?.let { actions.run(it) } }
    }
    private val plainRow = LinearLayout(context).apply {
        orientation = HORIZONTAL
        gravity = Gravity.CENTER_VERTICAL
        val words = LinearLayout(context).apply { orientation = VERTICAL; addView(plainTitle); addView(plainText) }
        addView(words, LayoutParams(0, WRAP_CONTENT, 1f))
        addView(plainButton, LayoutParams(WRAP_CONTENT, WRAP_CONTENT))
    }
    private val cardTitle = look.personTitle()
    private val cardText = look.personRunning(look.soft)
    private val cardButton = look.internetFilledButton(context, "") { item?.action?.let { actions.run(it) } }.apply {
        id = R.id.person_internet_button
    }
    private val card = LinearLayout(context).apply {
        orientation = VERTICAL
        background = look.personRounded(look.bar)
        setPadding(look.px(16f), look.px(14f), look.px(16f), look.px(14f))
        val top = LinearLayout(context).apply {
            orientation = HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            val tile = LinearLayout(context).apply {
                gravity = Gravity.CENTER
                background = look.personRounded(look.tint, 10f)
                addView(ImageView(context).apply {
                    setImageResource(R.drawable.ic_internet)
                    imageTintList = ColorStateList.valueOf(look.live)
                    importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO
                }, LayoutParams(look.px(22f), look.px(22f)))
            }
            val words = LinearLayout(context).apply { orientation = VERTICAL; addView(cardTitle); addView(cardText) }
            addView(tile, LayoutParams(look.px(40f), look.px(40f)).apply { marginEnd = look.px(12f) })
            addView(words, LayoutParams(0, WRAP_CONTENT, 1f))
        }
        addView(top)
        addView(cardButton, LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { topMargin = look.px(10f) })
    }

    init {
        id = R.id.person_internet_card
        orientation = VERTICAL
        addView(plainRow)
        addView(card)
    }

    override fun accepts(item: PersonItem) = item is PersonItem.InternetCard

    override fun bind(item: PersonItem) {
        item as PersonItem.InternetCard
        this.item = item
        plainRow.visibility = if (item.plain) VISIBLE else GONE
        card.visibility = if (item.plain) GONE else VISIBLE
        setPadding(if (item.plain) look.px(20f) else look.px(20f), look.px(14f), look.px(20f), 0)
        if (item.plain) {
            plainTitle.personPut(item.title)
            plainText.personPut(item.text)
            plainButton.personPut(item.button)
            plainButton.contentDescription = item.button
            plainButton.visibility = if (item.button == null) GONE else VISIBLE
        } else {
            cardTitle.personPut(item.title)
            cardText.personPut(item.text)
            cardButton.text = item.button.orEmpty()
            cardButton.contentDescription = item.button
            cardButton.visibility = if (item.button == null) GONE else VISIBLE
        }
    }
}

/** The strict choice, under the keys. */
/**
 * The strict choice, under the keys. The whole row is one switch for TalkBack, read once with its state; the state is
 * the node's, so it can change after the tap, and then TalkBack says the new one.
 */
internal class PersonStrictRow(context: Context, look: Look, private val actions: PersonActions) : LinearLayout(context), PersonRowView {
    private val title = look.personTitle(16f).apply { importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO }
    private val text = look.personRunning(look.soft).apply { importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO }
    private val switch = PillSwitch(context, look).apply { importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO }
    private var on: Boolean? = null

    init {
        id = R.id.person_strict
        gravity = Gravity.CENTER_VERTICAL
        setPadding(look.px(20f), 0, look.px(20f), look.px(10f))
        val column = LinearLayout(context).apply { orientation = VERTICAL; addView(title); addView(text) }
        addView(column, LayoutParams(0, WRAP_CONTENT, 1f).apply { marginEnd = look.px(18f) })
        addView(switch)
        isClickable = true
        isFocusable = true
        background = look.personPressed(null)
        setOnClickListener { on?.let { actions.setStrict(!it) } }
        switch.onToggle = { actions.setStrict(it) }
    }

    override fun accepts(item: PersonItem) = item is PersonItem.Strict

    override fun bind(item: PersonItem) {
        item as PersonItem.Strict
        val changed = on != null && on != item.on
        on = item.on
        title.personPut(item.title)
        text.personPut(item.text)
        switch.checked = item.on
        contentDescription = item.title + ". " + item.text
        // From Android 11 a new state description is said by itself; before, it is announced.
        if (Build.VERSION.SDK_INT >= 30) stateDescription = item.state
        else if (changed) @Suppress("DEPRECATION") announceForAccessibility(item.state)
    }

    @Suppress("DEPRECATION") // The checked state with three values needs Android 16.
    override fun onInitializeAccessibilityNodeInfo(info: AccessibilityNodeInfo) {
        super.onInitializeAccessibilityNodeInfo(info)
        info.className = "android.widget.Switch"
        info.isCheckable = true
        info.isChecked = on == true
    }
}

/** Block or unblock: a text button in the colour of what it does, with room for a finger. */
internal class PersonBlockRow(context: Context, private val look: Look, private val actions: PersonActions) : LinearLayout(context), PersonRowView {
    private val button = look.label(16f, look.wait, look.semibold).apply {
        id = R.id.person_block
        letterSpacing = -0.008f
        gravity = Gravity.CENTER_VERTICAL
        minHeight = look.px(48f)
        setPadding(look.px(20f), 0, look.px(20f), 0)
        background = look.personPressed(null)
        isClickable = true
        isFocusable = true
    }
    private var item: PersonItem.Block? = null

    init {
        personFactTop(look, 0f)
        addView(button, LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { setMargins(0, look.px(2f), 0, look.px(2f)) })
        button.setOnClickListener { item?.let { actions.run(it.action) } }
    }

    override fun accepts(item: PersonItem) = item is PersonItem.Block

    override fun bind(item: PersonItem) {
        item as PersonItem.Block
        this.item = item
        button.personPut(item.label)
        button.setTextColor(if (item.action == PersonAction.UNBLOCK) look.live else look.wait)
        button.contentDescription = item.label
    }
}

/** Keeps the rows in order and touches a row only when its content changed, so that nothing flickers or loses focus. */
internal class PersonRowList(private val container: ViewGroup, private val look: Look, private val actions: PersonActions) {
    private val rows = LinkedHashMap<String, Pair<View, PersonItem>>()

    private fun create(item: PersonItem): View = when (item) {
        is PersonItem.Status -> PersonStatusRow(container.context, look)
        is PersonItem.Route -> PersonRouteRow(container.context, look)
        is PersonItem.Write -> PersonWriteRow(container.context, look, actions)
        is PersonItem.Pages -> PersonPagesRow(container.context, look, actions)
        is PersonItem.InternetCard -> PersonInternetRow(container.context, look, actions)
        is PersonItem.Code -> PersonCodeRow(container.context, look)
        is PersonItem.SafetyCodeMark -> PersonSafetyCodeRow(container.context, look, actions)
        is PersonItem.Fact -> PersonFactRow(container.context, look)
        is PersonItem.Note -> PersonNoteRow(container.context, look)
        is PersonItem.Need -> PersonNeedRow(container.context, look, actions)
        is PersonItem.Strict -> PersonStrictRow(container.context, look, actions)
        is PersonItem.Block -> PersonBlockRow(container.context, look, actions)
    }

    fun show(items: List<PersonItem>) {
        val keep = items.map { it.key }.toSet()
        for (key in rows.keys.toList()) if (key !in keep) container.removeView(rows.remove(key)!!.first)
        items.forEachIndexed { index, item ->
            var entry = rows[item.key]
            if (entry != null && !(entry.first as PersonRowView).accepts(item)) {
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
            if (entry?.second != item) (view as PersonRowView).bind(item)
            rows[item.key] = view to item
        }
    }
}

/** The menu behind the three dots: plain rows in the colours of the page, each one big enough for a finger. */
internal class PersonMenu(private val anchor: View, private val look: Look, private val pick: (PersonAction) -> Unit) {
    private var shown: PopupWindow? = null

    fun show(entries: List<Pair<PersonAction, String>>) {
        shown?.dismiss()
        val context = anchor.context
        val column = LinearLayout(context).apply {
            id = R.id.person_menu
            orientation = LinearLayout.VERTICAL
            setPadding(0, look.px(6f), 0, look.px(6f))
            minimumWidth = look.px(200f)
        }
        val popup = PopupWindow(column, WRAP_CONTENT, WRAP_CONTENT, true)
        for ((action, label) in entries) {
            column.addView(look.personRunning(look.ink, 16f, look.medium).apply {
                id = when (action) {
                    PersonAction.RENAME -> R.id.contact_rename
                    PersonAction.MAILBOX -> R.id.contact_mailbox_drop
                    PersonAction.REPORT -> R.id.contact_report
                    PersonAction.DELETE -> R.id.group_actions_delete_contact
                    else -> View.NO_ID
                }
                text = label
                gravity = Gravity.CENTER_VERTICAL
                minHeight = look.px(48f)
                setPadding(look.px(20f), 0, look.px(24f), 0)
                background = look.personPressed(null)
                isClickable = true
                isFocusable = true
                setOnClickListener { popup.dismiss(); pick(action) }
            }, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        }
        popup.setBackgroundDrawable(look.personRounded(look.bar))
        popup.elevation = look.dp(8f)
        popup.setOnDismissListener { if (shown === popup) shown = null }
        shown = popup
        popup.showAsDropDown(anchor, 0, -anchor.height + look.px(4f), Gravity.END)
    }

    fun dismiss() { shown?.dismiss(); shown = null }
}

/** One row of the list of people: the name, a line below it for the blocked ones, and the arrow that opens the page. */
internal class PersonListRow(context: Context, private val look: Look, private val open: (String) -> Unit) : LinearLayout(context) {
    private val name = look.personTitle()
    private val text = look.personRunning(look.soft)
    private var person: String? = null

    init {
        id = R.id.person_list_row
        gravity = Gravity.CENTER_VERTICAL
        minimumHeight = look.px(60f)
        setPadding(look.px(20f), look.px(8f), look.px(16f), look.px(8f))
        background = look.personPressed(null)
        isClickable = true
        isFocusable = true
        val column = LinearLayout(context).apply { orientation = VERTICAL; addView(name); addView(text) }
        addView(column, LayoutParams(0, WRAP_CONTENT, 1f))
        addView(ImageView(context).apply {
            setImageResource(R.drawable.ic_person_open)
            imageTintList = ColorStateList.valueOf(look.soft)
            importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO
        }, LayoutParams(look.px(20f), look.px(20f)))
        setOnClickListener { person?.let(open) }
    }

    fun bind(item: PersonModel.PeopleItem.Person) {
        person = item.id
        name.personPut(item.name)
        text.personPut(item.text)
        text.setTextColor(if (item.attention) look.wait else look.soft)
        text.typeface = if (item.attention) look.semibold else look.text
        contentDescription = item.description
    }
}

/** A heading with a line above it, as on the Network screen. */
internal fun Look.personListHeading(context: Context, value: String): View = LinearLayout(context).apply {
    orientation = LinearLayout.VERTICAL
    setPadding(0, px(12f), 0, 0)
    addView(personRule(context), LinearLayout.LayoutParams(MATCH_PARENT, 1.coerceAtLeast(px(1f))))
    addView(label(15.5f, ink, semibold).apply {
        text = value
        letterSpacing = -0.012f
        heading(this)
        setPadding(px(20f), px(14f), px(20f), px(4f))
        isFocusable = true
    })
}

internal fun Look.personListNote(context: Context, value: String): View = personRunning(soft).apply {
    text = value
    setPadding(px(20f), px(10f), px(20f), px(6f))
    isFocusable = true
}
