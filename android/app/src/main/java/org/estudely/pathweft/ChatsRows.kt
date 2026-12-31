@file:android.annotation.SuppressLint("ViewConstructor")

package org.estudely.pathweft

import android.content.Context
import android.content.res.ColorStateList
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.drawable.ColorDrawable
import android.graphics.drawable.Drawable
import android.graphics.drawable.GradientDrawable
import android.graphics.drawable.InsetDrawable
import android.graphics.drawable.RippleDrawable
import android.text.TextUtils
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.view.accessibility.AccessibilityNodeInfo
import android.widget.Button
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.TextView

/*
 * The rows of the Chats place and of the group pages, drawn with plain views and the colours of the design
 * (mine/app.html, ".talk"). The pieces that NetworkRows.kt keeps to itself are repeated here in small form.
 */

/** What a tap on the Chats place asks for. */
internal interface ChatsActions {
    fun open(chat: ChatKey, name: String)
    fun run(action: ChatAction)
    fun newGroup()
    fun joinGroup()
    /** Open the Nearby channel (0.3.24); the default does nothing, for tests that draw rows only. */
    fun openNearby() {}
}

internal fun Look.chatShape(color: Int, radius: Float = 12f) = GradientDrawable().apply { cornerRadius = dp(radius); setColor(color) }

internal fun Look.chatRipple(content: Drawable?) =
    RippleDrawable(ColorStateList.valueOf((ink and 0x00FFFFFF) or 0x22000000), content, if (content == null) ColorDrawable(0xFFFFFFFF.toInt()) else null)

/** A button of the design: quiet (bar colour), go (path colour) or fix (attention colour); at least 48 dp high. */
internal fun Look.chatButton(context: Context, style: ButtonStyle): Button = Button(context).apply {
    val (fill, text) = when (style) {
        ButtonStyle.QUIET -> bar to ink
        ButtonStyle.GO -> live to onLive
        ButtonStyle.FIX -> wait to onWait
    }
    isAllCaps = false
    stateListAnimator = null
    background = chatRipple(chatShape(fill))
    setTextColor(text)
    typeface = semibold
    setTextSize(android.util.TypedValue.COMPLEX_UNIT_SP, 16f)
    minHeight = px(48f)
    minimumHeight = px(48f)
    minWidth = 0
    minimumWidth = 0
    setPadding(px(18f), 0, px(18f), 0)
    gravity = Gravity.CENTER
}

internal fun Look.chatDivider(context: Context) = View(context).apply {
    setBackgroundColor(line)
    layoutParams = LinearLayout.LayoutParams(MATCH_PARENT, 1.coerceAtLeast(px(1f)))
}

internal fun TextView.showText(value: CharSequence?) {
    if (value.isNullOrEmpty()) { visibility = View.GONE; return }
    if (text.toString() != value.toString()) text = value
    visibility = View.VISIBLE
}

internal fun Button.showLabel(label: String?) {
    if (label == null) { visibility = View.GONE; return }
    if (text.toString() != label) text = label
    visibility = View.VISIBLE
}

/**
 * The "New chat" button at the top: the path colour, a plus and the label. The visible pill is 44 dp high as in the
 * design; the touch area is 48. Where the title and the label do not both fit, only the plus stays (its spoken name
 * stays the same).
 */
internal class HeaderButton(context: Context, private val look: Look, label: Int, icon: Int) : LinearLayout(context) {
    private val image = ImageView(context)
    val name: TextView = look.label(16f, look.onLive, look.semibold)

    init {
        gravity = Gravity.CENTER
        minimumHeight = look.px(48f)
        setPadding(look.px(13f), 0, look.px(16f), 0)
        isClickable = true
        isFocusable = true
        background = look.chatRipple(InsetDrawable(look.chatShape(look.live), 0, look.px(2f), 0, look.px(2f)))
        image.setImageResource(icon)
        image.imageTintList = ColorStateList.valueOf(look.onLive)
        image.importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO
        addView(image, LayoutParams(look.px(19f), look.px(19f)))
        name.setText(label)
        name.maxLines = 1
        addView(name, LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { marginStart = look.px(9f) })
        contentDescription = context.getString(label)
    }

    /** Only the plus, for a narrow screen with large text. */
    fun iconOnly(only: Boolean) {
        name.visibility = if (only) GONE else VISIBLE
        setPadding(look.px(if (only) 14f else 13f), 0, look.px(if (only) 14f else 16f), 0)
    }

    override fun onInitializeAccessibilityNodeInfo(info: AccessibilityNodeInfo) {
        super.onInitializeAccessibilityNodeInfo(info)
        info.className = "android.widget.Button"
    }
}

/**
 * Who a chat reaches, before its name: a filled dot in reach, an empty ring without a path; for a group one small dot
 * per other member, the ones in reach first, and "3 of 12" when there are too many. The design's column starts
 * [INSET] dp inside this view, so that three dots can reach a little past it as in the picture.
 */
internal class DotsView(context: Context, private val look: Look) : View(context) {
    private val paint = Paint(Paint.ANTI_ALIAS_FLAG)
    private val label = Paint(Paint.ANTI_ALIAS_FLAG).apply { typeface = look.bold; textAlign = Paint.Align.CENTER }
    private var dots: Dots = Dots.None

    init { importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO }

    fun show(next: Dots) {
        if (next == dots) return
        dots = next
        invalidate()
    }

    override fun onMeasure(widthSpec: Int, heightSpec: Int) =
        setMeasuredDimension(look.px(WIDTH), getDefaultSize(look.px(30f), heightSpec))

    private fun dot(canvas: Canvas, x: Float, y: Float, filled: Boolean, big: Boolean) {
        if (filled) {
            paint.style = Paint.Style.FILL
            paint.color = look.live
            canvas.drawCircle(x, y, look.dp(if (big) 7.5f else 4.8f), paint)
        } else {
            val radius = look.dp(if (big) 6.5f else 3.9f)
            paint.style = Paint.Style.FILL
            paint.color = look.ground
            canvas.drawCircle(x, y, radius, paint)
            paint.style = Paint.Style.STROKE
            paint.strokeWidth = look.dp(if (big) 2.4f else 2f)
            paint.color = look.none
            canvas.drawCircle(x, y, radius, paint)
        }
    }

    override fun onDraw(canvas: Canvas) {
        val y = height / 2f
        fun x(design: Float) = look.dp(INSET + design)
        when (val shown = dots) {
            Dots.None -> Unit
            is Dots.Person -> dot(canvas, x(13f), y, shown.inReach, big = true)
            is Dots.Members -> {
                // One row of up to three (as drawn: 2, 14 and 26 dp), or three above two.
                val rows = if (shown.total <= 3) listOf(shown.total) else listOf(shown.total - shown.total / 2, shown.total / 2)
                var index = 0
                rows.forEachIndexed { row, count ->
                    val rowY = if (rows.size == 1) y else y + look.dp(if (row == 0) -6f else 6f)
                    val first = 14f - (count - 1) * 6f
                    for (column in 0 until count) {
                        dot(canvas, x(first + column * 12f), rowY, index < shown.inReach, big = false)
                        index++
                    }
                }
            }
            is Dots.Count -> {
                label.color = if (shown.inReach > 0) look.live else look.soft
                val room = look.dp(WIDTH - 4f)
                var size = look.dp(13f) * resources.configuration.fontScale.coerceIn(1f, 1.3f)
                val words = shown.text.split(' ', limit = 2)
                // One line where it fits, else the number above the rest; smaller until it fits.
                var lines = listOf(shown.text)
                while (true) {
                    label.textSize = size
                    lines = if (label.measureText(shown.text) <= room || words.size < 2) listOf(shown.text) else words
                    if (lines.all { label.measureText(it) <= room } || size <= look.dp(8f)) break
                    size -= look.dp(0.5f)
                }
                val step = label.fontSpacing * 0.92f
                val top = y - step * (lines.size - 1) / 2f - (label.ascent() + label.descent()) / 2f
                lines.forEachIndexed { index, line -> canvas.drawText(line, x(14f), top + index * step, label) }
            }
        }
    }

    companion object {
        /** The design's column starts this far inside the view. */
        const val INSET = 6f
        const val WIDTH = 42f
    }
}

/** One chat: who it reaches, the name and the last message, the time and what is open or unread. */
internal class ChatRow(context: Context, private val look: Look, private val actions: ChatsActions) : LinearLayout(context), ChatsRowView {
    private val dots = DotsView(context, look).apply { id = R.id.inbox_dots }
    private val name = look.label(17.5f, look.ink, look.semibold).apply { maxLines = 1; ellipsize = TextUtils.TruncateAt.END }
    private val preview = look.label(15.5f, look.soft).apply { maxLines = 1; ellipsize = TextUtils.TruncateAt.END }
    private val time = look.label(TIME_SP, look.soft).apply { gravity = Gravity.END }
    private val state = look.label(TIME_SP, look.live, look.semibold).apply { id = R.id.inbox_state; gravity = Gravity.END }
    private val badge = look.label(13f, look.onLive, look.bold).apply {
        id = R.id.inbox_unread
        gravity = Gravity.CENTER
        minWidth = look.px(22f)
        minHeight = look.px(22f)
        setPadding(look.px(6f), 0, look.px(6f), 0)
        background = look.chatShape(look.live, 11f)
    }
    private val side = ChatsSideColumn(context)
    private var item: ChatsItem.Chat? = null
    /** The room the time and the state were last fitted to; -1 makes the next measure fit them again. */
    private var fittedTo = -1

    init {
        id = R.id.inbox_row
        gravity = Gravity.CENTER_VERTICAL
        minimumHeight = look.px(74f)
        setPadding(look.px(20f - DotsView.INSET), look.px(8f), look.px(20f), look.px(8f))
        background = look.chatRipple(null)
        isClickable = true
        isFocusable = true
        setOnClickListener { item?.let { actions.open(it.chat, it.name) } }
        addView(dots, LayoutParams(WRAP_CONTENT, MATCH_PARENT).apply { marginEnd = look.px(62f - 20f + DotsView.INSET - DotsView.WIDTH) })
        val column = LinearLayout(context).apply {
            orientation = VERTICAL
            // Explicitly only as wide as the name (and its muted bell): the bell sits right after the name, not
            // at the far end of the column. The column itself is still bounded by its share of the row, so a
            // long name is cut before the bell. Gravity and text direction stay the defaults, so a name in the
            // other direction aligns exactly as before.
            addView(name, LayoutParams(WRAP_CONTENT, WRAP_CONTENT))
            addView(preview, LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { topMargin = look.px(1f) })
        }
        addView(column, LayoutParams(0, WRAP_CONTENT, 1f))
        side.apply {
            orientation = VERTICAL
            gravity = Gravity.END
            addView(time, LayoutParams(WRAP_CONTENT, WRAP_CONTENT))
            addView(state, LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { topMargin = look.px(3f) })
            addView(badge, LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { topMargin = look.px(3f) })
        }
        addView(side, LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { marginStart = look.px(12f) })
    }

    /** The time and the state get at most [ChatsModel.SIDE_SHARE] of the row, so that large text leaves room for the name. */
    override fun onMeasure(widthSpec: Int, heightSpec: Int) {
        if (MeasureSpec.getMode(widthSpec) != MeasureSpec.UNSPECIFIED) {
            val room = (ChatsModel.SIDE_SHARE * (MeasureSpec.getSize(widthSpec) - paddingLeft - paddingRight)).toInt()
            if (room != fittedTo) {
                fittedTo = room
                side.cap = room
                fit(time, TIME_SP, room)
                fit(state, TIME_SP, room)
            }
        }
        super.onMeasure(widthSpec, heightSpec)
    }

    /** Lines break between words; a single word wider than [room] gets just small enough to fit, never broken inside. */
    private fun fit(text: TextView, sp: Float, room: Int) {
        val wanted = android.util.TypedValue.applyDimension(android.util.TypedValue.COMPLEX_UNIT_SP, sp, resources.displayMetrics)
        val paint = Paint(text.paint).apply { textSize = wanted }
        val widest = text.text.split(' ', '\n').maxOfOrNull { paint.measureText(it) } ?: 0f
        val size = ChatsModel.sideTextSize(wanted, widest, room)
        if (text.textSize != size) text.setTextSize(android.util.TypedValue.COMPLEX_UNIT_PX, size)
    }

    override fun accepts(item: ChatsItem) = item is ChatsItem.Chat

    override fun bind(item: ChatsItem) {
        item as ChatsItem.Chat
        this.item = item
        dots.show(item.dots)
        name.showText(item.name)
        name.typeface = if (item.fresh) look.bold else look.semibold
        preview.showText(item.preview)
        preview.setTextColor(if (item.fresh) look.ink else look.soft)
        preview.typeface = if (item.fresh) look.semibold else look.text
        time.showText(item.time)
        state.showText(item.state)
        fittedTo = -1 // Other words may need another size.
        state.setTextColor(when (item.stateInk) { Ink.LIVE -> look.live; Ink.WAIT -> look.wait; Ink.SOFT -> look.soft })
        badge.showText(item.unread)
        // A muted chat: the crossed-out bell (pw_soft, 16 dp growing with the text size) as the name's end
        // drawable, so a long name is cut before the bell; and the count grey on pw_line instead of the path
        // colour. Both are reset here, so a row reused for another chat never keeps them.
        if (item.muted) {
            val size = (look.px(16f) * resources.configuration.fontScale).toInt().coerceAtLeast(look.px(16f))
            context.getDrawable(R.drawable.ic_chats_muted)?.mutate()?.apply {
                setBounds(0, 0, size, size)
                setTint(look.soft)
                name.setCompoundDrawablesRelative(null, null, this, null)
            }
            name.compoundDrawablePadding = look.px(6f)
            badge.setTextColor(look.soft)
            badge.background = look.chatShape(look.line, 11f)
        } else {
            name.setCompoundDrawablesRelative(null, null, null, null)
            name.compoundDrawablePadding = 0
            badge.setTextColor(look.onLive)
            badge.background = look.chatShape(look.live, 11f)
        }
        contentDescription = item.description
    }
}

/**
 * The fixed first row: Nearby (0.3.24, section F). A square sign, never a contact's round dot; the count
 * is grey on the line colour and never joins the badge. It does not sort among the chats.
 */
internal class NearbyChatRow(context: Context, private val look: Look, private val actions: ChatsActions) : LinearLayout(context), ChatsRowView {
    private val sign = look.label(17f, look.ink, look.bold).apply {
        gravity = Gravity.CENTER
        background = look.chatShape(look.tint, 8f)
        text = "N"
        importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO
    }
    private val name = look.label(17.5f, look.ink, look.semibold).apply { maxLines = 1 }
    private val preview = look.label(15.5f, look.soft).apply { maxLines = 1; ellipsize = TextUtils.TruncateAt.END }
    private val time = look.label(TIME_SP, look.soft).apply { gravity = Gravity.END }
    private val count = look.label(13f, look.soft, look.bold).apply {
        gravity = Gravity.CENTER
        minWidth = look.px(22f)
        minHeight = look.px(22f)
        setPadding(look.px(6f), 0, look.px(6f), 0)
        background = look.chatShape(look.line, 11f)
    }
    private var item: ChatsItem.Nearby? = null

    init {
        id = R.id.inbox_row
        gravity = Gravity.CENTER_VERTICAL
        minimumHeight = look.px(74f)
        setPadding(look.px(20f), look.px(8f), look.px(20f), look.px(8f))
        background = look.chatRipple(null)
        isClickable = true
        isFocusable = true
        setOnClickListener { actions.openNearby() }
        addView(sign, LayoutParams(look.px(38f), look.px(38f)).apply { marginEnd = look.px(12f) })
        val column = LinearLayout(context).apply {
            orientation = VERTICAL
            addView(name, LayoutParams(WRAP_CONTENT, WRAP_CONTENT))
            addView(preview, LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { topMargin = look.px(1f) })
        }
        addView(column, LayoutParams(0, WRAP_CONTENT, 1f))
        val side = LinearLayout(context).apply {
            orientation = VERTICAL
            gravity = Gravity.END
            addView(time, LayoutParams(WRAP_CONTENT, WRAP_CONTENT))
            addView(count, LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { topMargin = look.px(3f) })
        }
        addView(side, LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { marginStart = look.px(12f) })
    }

    override fun accepts(item: ChatsItem) = item is ChatsItem.Nearby

    override fun bind(item: ChatsItem) {
        item as ChatsItem.Nearby
        this.item = item
        name.showText(context.getString(R.string.chats_nearby_title))
        preview.showText(item.preview)
        time.showText(item.time)
        count.showText(item.count)
        contentDescription = item.description
    }
}

/** Something that waits for the owner: one sentence and one button, as on the Network screen. */
internal class ChatNeedRow(context: Context, private val look: Look, private val actions: ChatsActions) : LinearLayout(context), ChatsRowView {
    private val text = look.label(15.5f, look.ink)
    private val button = look.chatButton(context, ButtonStyle.FIX)
    private var item: ChatsItem.Need? = null

    init {
        setPadding(look.px(14f), look.px(8f), look.px(14f), look.px(4f))
        val card = LinearLayout(context).apply {
            orientation = VERTICAL
            background = look.chatShape(look.waitTint)
            setPadding(look.px(16f), look.px(14f), look.px(16f), look.px(14f))
            addView(text)
            addView(button, LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { topMargin = look.px(10f) })
        }
        addView(card, LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        button.setOnClickListener { item?.let { actions.run(it.action) } }
    }

    override fun accepts(item: ChatsItem) = item is ChatsItem.Need

    override fun bind(item: ChatsItem) {
        item as ChatsItem.Need
        this.item = item
        text.showText(item.text)
        button.showLabel(item.button)
        button.id = when (item.action) {
            ChatAction.REVIEW_INVITATIONS -> R.id.inbox_invites
            ChatAction.REVIEW_NEARBY_ASKS -> R.id.inbox_nearby_asks
            else -> View.NO_ID
        }
    }
}

/** A sentence, with a button where there is something to do about it. */
internal class ChatsNoteRow(context: Context, private val look: Look, private val actions: ChatsActions) : LinearLayout(context), ChatsRowView {
    private val text = look.label(15.5f, look.soft).apply { id = R.id.inbox_status }
    private var button: Button? = null
    private var item: ChatsItem.Note? = null

    init {
        orientation = VERTICAL
        setPadding(look.px(20f), look.px(12f), look.px(20f), look.px(4f))
        addView(text)
    }

    override fun accepts(item: ChatsItem) = item is ChatsItem.Note && (item.highlighted == this.item?.highlighted || this.item == null)

    override fun bind(item: ChatsItem) {
        item as ChatsItem.Note
        this.item = item
        text.showText(item.text)
        if (button == null && item.button != null) {
            button = look.chatButton(context, if (item.highlighted) ButtonStyle.GO else ButtonStyle.QUIET).also { made ->
                made.setOnClickListener { this.item?.action?.let { actions.run(it) } }
                addView(made, LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { topMargin = look.px(10f) })
            }
        }
        button?.id = if (item.action == ChatAction.DISMISS_FRESH_NOTICE) R.id.inbox_fresh_dismiss else View.NO_ID
        button?.showLabel(item.button)
    }
}

/** "New group" and "Join a group", below the list: side by side, or one above the other where the labels do not fit. */
internal class ChatActionsRow(context: Context, private val look: Look, actions: ChatsActions) : LinearLayout(context), ChatsRowView {
    private val create = ActionButton(context, look, R.string.chats_new_group, R.drawable.ic_plus).apply { id = R.id.inbox_new_group }
    private val join = ActionButton(context, look, R.string.chats_join_group, R.drawable.ic_card).apply { id = R.id.inbox_groups }
    private var stacked: Boolean? = null

    init {
        setPadding(look.px(20f), look.px(14f), look.px(20f), look.px(4f))
        addView(create, LayoutParams(0, WRAP_CONTENT, 1f))
        addView(join, LayoutParams(0, WRAP_CONTENT, 1f))
        create.setOnClickListener { actions.newGroup() }
        join.setOnClickListener { actions.joinGroup() }
    }

    override fun onMeasure(widthSpec: Int, heightSpec: Int) {
        val half = (MeasureSpec.getSize(widthSpec) - paddingLeft - paddingRight - look.px(10f)) / 2
        val unlimited = MeasureSpec.makeMeasureSpec(0, MeasureSpec.UNSPECIFIED)
        create.measure(unlimited, unlimited)
        join.measure(unlimited, unlimited)
        val stack = create.measuredWidth > half || join.measuredWidth > half
        if (stack != stacked) {
            stacked = stack
            orientation = if (stack) VERTICAL else HORIZONTAL
            // The parameters are changed in place: no new layout pass is asked for in the middle of this one.
            for ((index, button) in listOf(create, join).withIndex()) (button.layoutParams as LayoutParams).apply {
                width = if (stack) MATCH_PARENT else 0
                weight = if (stack) 0f else 1f
                setMargins(if (stack || index == 0) 0 else look.px(5f), if (stack && index == 1) look.px(10f) else 0,
                    if (stack || index == 1) 0 else look.px(5f), 0)
            }
        }
        super.onMeasure(widthSpec, heightSpec)
    }

    override fun accepts(item: ChatsItem) = item is ChatsItem.Actions
    override fun bind(item: ChatsItem) = Unit
}

/**
 * The right side of a chat row: the time, and the state of the owner's last message or the unread count. It takes at
 * most [cap] pixels, so that with large text the name keeps its room; its texts wrap between words.
 */
internal class ChatsSideColumn(context: Context) : LinearLayout(context) {
    var cap = Int.MAX_VALUE

    override fun onMeasure(widthSpec: Int, heightSpec: Int) {
        val mode = MeasureSpec.getMode(widthSpec)
        val limited = if (mode == MeasureSpec.UNSPECIFIED) MeasureSpec.makeMeasureSpec(cap, MeasureSpec.AT_MOST)
            else MeasureSpec.makeMeasureSpec(minOf(MeasureSpec.getSize(widthSpec), cap), mode)
        super.onMeasure(limited, heightSpec)
    }
}

internal interface ChatsRowView {
    fun accepts(item: ChatsItem): Boolean
    fun bind(item: ChatsItem)
}

/** Keeps the rows in order and touches a row only when its content changed, so that nothing flickers or loses focus. */
internal class ChatRowList(private val container: ViewGroup, private val look: Look, private val actions: ChatsActions) {
    private val rows = LinkedHashMap<String, Pair<View, ChatsItem>>()

    private fun create(item: ChatsItem): View = when (item) {
        is ChatsItem.Nearby -> NearbyChatRow(container.context, look, actions)
        is ChatsItem.Chat -> ChatRow(container.context, look, actions)
        is ChatsItem.Need -> ChatNeedRow(container.context, look, actions)
        is ChatsItem.Note -> ChatsNoteRow(container.context, look, actions)
        is ChatsItem.Actions -> ChatActionsRow(container.context, look, actions)
    }

    fun show(items: List<ChatsItem>) {
        val keep = items.map { it.key }.toSet()
        for (key in rows.keys.toList()) if (key !in keep) container.removeView(rows.remove(key)!!.first)
        items.forEachIndexed { index, item ->
            var entry = rows[item.key]
            if (entry != null && !(entry.first as ChatsRowView).accepts(item)) {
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
            if (entry?.second != item) (view as ChatsRowView).bind(item)
            rows[item.key] = view to item
        }
    }
}

/** The size of the time and of the state on the right of a chat row (mine/app.html, ".talk .side"). */
private const val TIME_SP = 14f
