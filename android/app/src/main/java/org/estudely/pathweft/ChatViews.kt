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
import android.os.SystemClock
import android.text.InputType
import android.text.SpannableString
import android.text.Spanned
import android.text.style.ForegroundColorSpan
import android.text.style.UnderlineSpan
import android.util.TypedValue
import android.view.Gravity
import android.view.MotionEvent
import android.view.View
import android.view.ViewGroup
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.view.accessibility.AccessibilityNodeInfo
import android.widget.Button
import android.widget.EditText
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.PopupWindow
import android.widget.TextView
import kotlin.math.ceil

/*
 * The drawing of one chat (D-56, mine/chat-light.png and mine/app.html): the top with the name and the path, the
 * messages, what happened to an own message, the menu and the bar to write. Sizes are those of the design, in dp; text
 * sizes in sp, so that the owner's text size is followed. ChatModel decides what is shown.
 */

/** What a tap in the chat asks for. */
internal interface ChatActions {
    fun toggle(id: String)
    fun report(about: String, id: String)
    /** Puts the text of a message on the clipboard (E-75). */
    fun copy(text: String)
    /** Open one of the message's links (a tap on it, or Open link in its menu), design B. */
    fun openLinks(id: String, links: List<LinkText.Link>)
    fun retract(id: String)
    fun page(older: Boolean)
    /** Go to the first of the earlier messages that arrived above (E-72). */
    fun earlier()
    /** The owner opened and closed the menu of a message: the hint about holding has done its work (E-63). */
    fun held()
}

/** What a click on a message bubble does (design B); pure, so the JVM tests cover every case. */
internal sealed interface ChatTap {
    /** Open the details: the tap a bubble that opens something else has today. */
    object Toggle : ChatTap
    /** Nothing, as the tap did before links. */
    object Nothing : ChatTap
    /** Open these links (one tapped link, or all of the message's for a click without touch). */
    data class Links(val links: List<LinkText.Link>) : ChatTap
}

/**
 * A click with a recent finger lift ([recent]) on a link ([onLink]) opens that link; any other
 * recent tap does what it did today. A click without touch (TalkBack, a keyboard, a switch)
 * toggles a bubble that opens details, and opens the links of one that opens nothing else.
 */
internal fun chatTap(opens: Boolean, links: List<LinkText.Link>, recent: Boolean, onLink: LinkText.Link?): ChatTap = when {
    onLink != null -> ChatTap.Links(listOf(onLink))
    recent -> if (opens) ChatTap.Toggle else ChatTap.Nothing
    opens -> ChatTap.Toggle
    links.isNotEmpty() -> ChatTap.Links(links)
    else -> ChatTap.Nothing
}

private fun Look.rounded(color: Int, radius: Float) = GradientDrawable().apply { cornerRadius = dp(radius); setColor(color) }

private fun Look.press(content: Drawable?): Drawable =
    RippleDrawable(ColorStateList.valueOf((ink and 0x00FFFFFF) or 0x22000000), content, if (content == null) ColorDrawable(0xFFFFFFFF.toInt()) else null)

/** The colours of the chat that the Network screen does not have. */
internal class ChatColors(context: Context) {
    val mine = context.getColor(R.color.pw_chat_mine)
    val theirs = context.getColor(R.color.pw_chat_theirs)
    val mineSoft = context.getColor(R.color.pw_chat_mine_soft)
}

/** Says "button" to TalkBack for a view that is drawn as one. */
private fun View.speaksAsButton() {
    accessibilityDelegate = object : View.AccessibilityDelegate() {
        override fun onInitializeAccessibilityNodeInfo(host: View, info: AccessibilityNodeInfo) {
            super.onInitializeAccessibilityNodeInfo(host, info)
            info.className = Button::class.java.name
        }
    }
}

private fun TextView.show(value: CharSequence?) {
    if (value.isNullOrEmpty()) { visibility = View.GONE; return }
    if (text.toString() != value.toString()) text = value
    visibility = View.VISIBLE
}

/**
 * What is drawn in front of the text below the name: this phone and the person with a ring for each device that is
 * certain to be in between, or one open grey ring without a path, or one dot per member of a group.
 */
internal class ChatPathView(context: Context, private val look: Look) : View(context) {
    private val paint = Paint(Paint.ANTI_ALIAS_FLAG)
    private var line: ChatHeaderLine = ChatHeaderLine.None

    init { importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO }

    fun show(next: ChatHeaderLine) {
        if (next == line) return
        line = next
        requestLayout()
        invalidate()
    }

    private fun widthDp(): Float = when (val shown = line) {
        ChatHeaderLine.None -> 0f
        ChatHeaderLine.Away -> 14f
        is ChatHeaderLine.Path -> 62f
        is ChatHeaderLine.Members -> if (shown.dots.isEmpty()) 0f else 12f * (shown.dots.size - 1) + 10f
    }

    override fun onMeasure(widthSpec: Int, heightSpec: Int) {
        val width = look.px(widthDp())
        setMeasuredDimension(width, if (width == 0) 0 else look.px(14f))
    }

    private fun x(dp: Float) = if (layoutDirection == LAYOUT_DIRECTION_RTL) width - look.dp(dp) else look.dp(dp)

    private fun ring(x: Float, y: Float, radius: Float, stroke: Float, color: Int, canvas: Canvas) {
        paint.style = Paint.Style.FILL
        paint.color = look.ground
        canvas.drawCircle(x, y, look.dp(radius), paint)
        paint.style = Paint.Style.STROKE
        paint.strokeWidth = look.dp(stroke)
        paint.color = color
        canvas.drawCircle(x, y, look.dp(radius), paint)
    }

    private fun dot(x: Float, y: Float, radius: Float, canvas: Canvas) {
        paint.style = Paint.Style.FILL
        paint.color = look.live
        canvas.drawCircle(x, y, look.dp(radius), paint)
    }

    override fun onDraw(canvas: Canvas) {
        val y = look.dp(7f)
        when (val shown = line) {
            ChatHeaderLine.None -> Unit
            ChatHeaderLine.Away -> ring(x(7f), y, 5f, 2.2f, look.none, canvas)
            is ChatHeaderLine.Path -> {
                paint.style = Paint.Style.STROKE
                paint.strokeWidth = look.dp(2.6f)
                paint.strokeCap = Paint.Cap.ROUND
                paint.color = look.live
                canvas.drawLine(x(6f), y, x(56f), y, paint)
                dot(x(6f), y, 5f, canvas)
                dot(x(56f), y, 5f, canvas)
                for (index in 1..shown.rings) ring(x(6f + 50f * index / (shown.rings + 1)), y, 4.2f, 2.4f, look.live, canvas)
            }
            is ChatHeaderLine.Members -> shown.dots.forEachIndexed { index, inReach ->
                val x = x(5f + 12f * index)
                if (inReach) dot(x, y, 4.8f, canvas) else ring(x, y, 3.9f, 2f, look.none, canvas)
            }
        }
    }
}

/** The top: back, the name with the path below it, and the menu. */
internal class ChatHeaderView(context: Context, private val look: Look) : LinearLayout(context) {
    val back = ImageView(context)
    val menu = ImageView(context)
    private val title = look.label(23f, look.ink, look.bold)
    private val line = ChatPathView(context, look)
    private val text = look.label(14.5f, look.soft)
    private val about = LinearLayout(context)
    private var shown: ChatHeader? = null

    init {
        id = R.id.chat_header
        gravity = Gravity.CENTER_VERTICAL
        minimumHeight = look.px(66f)
        setPadding(look.px(4f), look.px(4f), look.px(4f), look.px(4f))
        for ((view, icon, name, viewId) in listOf(
            Quad(back, R.drawable.ic_chat_back, R.string.chat_screen_back, R.id.chat_back),
            Quad(menu, R.drawable.ic_chat_more, R.string.chat_screen_menu, R.id.chat_menu),
        )) {
            view.id = viewId
            view.setImageResource(icon)
            view.imageTintList = ColorStateList.valueOf(look.ink)
            view.scaleType = ImageView.ScaleType.CENTER
            view.background = look.press(null)
            view.contentDescription = context.getString(name)
            view.isClickable = true
            view.isFocusable = true
            view.speaksAsButton()
        }
        title.letterSpacing = -0.035f
        title.maxLines = 2
        title.ellipsize = android.text.TextUtils.TruncateAt.END
        about.orientation = VERTICAL
        about.isFocusable = true
        about.addView(title)
        val row = LinearLayout(context).apply { gravity = Gravity.CENTER_VERTICAL }
        row.addView(line, LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { marginEnd = look.px(9f) })
        row.addView(text, LayoutParams(0, WRAP_CONTENT, 1f))
        about.addView(row, LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = look.px(2f) })
        addView(back, LayoutParams(look.px(48f), look.px(48f)))
        addView(about, LayoutParams(0, WRAP_CONTENT, 1f).apply { marginEnd = look.px(4f) })
        addView(menu, LayoutParams(look.px(48f), look.px(48f)))
    }

    private data class Quad(val view: ImageView, val icon: Int, val name: Int, val id: Int)

    fun bind(header: ChatHeader) {
        if (header == shown) return
        shown = header
        title.show(header.title)
        line.show(header.line)
        val drawn = header.line != ChatHeaderLine.None && (header.line as? ChatHeaderLine.Members)?.dots?.isEmpty() != true
        line.layoutParams = (line.layoutParams as LayoutParams).apply { marginEnd = if (drawn) look.px(9f) else 0 }
        text.show(header.text)
        (text.parent as View).visibility = if (header.text == null && header.line == ChatHeaderLine.None) GONE else VISIBLE
        about.contentDescription = header.description
        if (android.os.Build.VERSION.SDK_INT >= 28) about.isAccessibilityHeading = true
    }
}

/** One row of the list of messages. It is built once and bound again only when its [ChatItem] changed. */
internal interface ChatRowView {
    fun accepts(item: ChatItem): Boolean
    fun bind(item: ChatItem)
}

/** How much of the width a message may take: more with large text, so that a few words still fit on a line. */
private fun View.share(): Float = if (resources.configuration.fontScale >= 1.3f) 0.9f else 0.8f

/** One message: own ones at the end in their colour, the others at the start. */
internal class ChatSayRow(
    context: Context, private val look: Look, private val colors: ChatColors, private val actions: ChatActions,
) : ViewGroup(context), ChatRowView {
    private val bubble = LinearLayout(context)
    private val author = look.label(13.5f, look.soft, look.semibold)
    private val warnings = look.label(13.5f, look.wait, look.semibold)
    val body: TextView = look.label(16.5f, look.ink)
    private val small = look.label(13f, look.soft)
    var item: ChatItem.Say? = null
        private set
    /** The menu of the held message, once it was held. */
    private var menu: PopupWindow? = null
    /** Where the finger was lifted last, in body coordinates, and when (design B). */
    private var liftX = 0f
    private var liftY = 0f
    private var liftAt = 0L
    private var hasLift = false

    init {
        bubble.orientation = LinearLayout.VERTICAL
        bubble.setPadding(look.px(13f), look.px(9f), look.px(13f), look.px(8f))
        body.id = R.id.group_chat_row
        body.setLineSpacing(0f, 1.03f)
        author.setPadding(0, 0, 0, look.px(2f))
        warnings.setPadding(0, 0, 0, look.px(3f))
        // Each line as wide as its own text: with the default MATCH_PARENT of a LinearLayout that wraps its content, the
        // bubble would take the width of the narrowest line and cut the text below its first line.
        bubble.addView(author, LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT))
        bubble.addView(warnings, LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT))
        bubble.addView(body, LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT))
        bubble.addView(small, LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { topMargin = look.px(1f) })
        addView(bubble)
        bubble.isFocusable = true
        // The text view stays passive (no LinkMovementMethod): the bubble remembers where the
        // finger was lifted, and a click within 500 ms on a link opens that link instead of what
        // the tap does today. Holding is untouched, also on a link. A click with no recent lift
        // (TalkBack, a keyboard, a switch) on a bubble that opens nothing else opens its links.
        bubble.setOnTouchListener { _, event ->
            when (event.actionMasked) {
                MotionEvent.ACTION_UP -> {
                    liftX = event.x - body.left
                    liftY = event.y - body.top
                    liftAt = SystemClock.uptimeMillis()
                    hasLift = true
                }
                MotionEvent.ACTION_CANCEL -> hasLift = false
            }
            false
        }
        bubble.setOnClickListener {
            val shown = item ?: return@setOnClickListener
            val recent = hasLift && SystemClock.uptimeMillis() - liftAt <= 500
            val link = if (recent) linkAt(liftX, liftY, shown) else null
            hasLift = false
            when (val tap = chatTap(shown.opens, shown.links, recent, link)) {
                is ChatTap.Links -> actions.openLinks(shown.id, tap.links)
                ChatTap.Toggle -> actions.toggle(shown.id)
                ChatTap.Nothing -> Unit
            }
        }
        bubble.setOnLongClickListener { options() }
        bubble.accessibilityDelegate = object : View.AccessibilityDelegate() {
            override fun onInitializeAccessibilityNodeInfo(host: View, info: AccessibilityNodeInfo) {
                super.onInitializeAccessibilityNodeInfo(host, info)
                val shown = item ?: return
                shown.tapName?.let { info.addAction(AccessibilityNodeInfo.AccessibilityAction(AccessibilityNodeInfo.ACTION_CLICK, it)) }
                // TalkBack reads it after "Double-tap and hold to": it names the menu, not one of its rows.
                if (shown.options.isNotEmpty()) info.addAction(AccessibilityNodeInfo.AccessibilityAction(
                    AccessibilityNodeInfo.ACTION_LONG_CLICK, context.getString(R.string.chat_screen_options)))
            }
        }
    }

    override fun accepts(item: ChatItem) = item is ChatItem.Say

    /**
     * A row taken out of the list (a newer page, a failed read, a send that goes to the newest page) or a screen that
     * closes takes the menu of its message along. Otherwise the menu would stay next to another message, Report would
     * find nothing, and a retraction would no longer close it (E-75 review L1).
     */
    override fun onDetachedFromWindow() {
        menu?.dismiss()
        menu = null
        hasLift = false
        super.onDetachedFromWindow()
    }

    /** The link at a lifted finger, in body coordinates; null beside (or beyond) every link. */
    private fun linkAt(x: Float, y: Float, shown: ChatItem.Say): LinkText.Link? {
        val layout = body.layout ?: return null
        if (x < 0f || y < 0f || x > body.width || y > body.height) return null
        val line = layout.getLineForVertical(y.toInt().coerceIn(0, layout.height - 1))
        // Blank space at a line's end (right-to-left lines, or the end of a wrapped link) is beside the link.
        if (x < layout.getLineLeft(line) || x > layout.getLineRight(line)) return null
        val offset = layout.getOffsetForHorizontal(line, x)
        return shown.links.firstOrNull { link ->
            offset in link.start until link.end ||
                offset == link.end && offset > link.start && run {
                    val edge = layout.getPrimaryHorizontal(offset)
                    if (layout.isRtlCharAt(offset - 1)) x > edge else x < edge
                }
        }
    }

    /** Holding a message opens its menu (E-75): Copy for a message with text, Report for someone else's message. */
    private fun options(): Boolean {
        val shown = item?.takeIf { it.options.isNotEmpty() } ?: return false
        menu = showChatMenu(bubble, look, chatSayMenu(shown.options, actions::copy, actions::openLinks, actions::report) { item },
            if (shown.mine) Gravity.END else Gravity.START)
        // The hint goes once the menu closes, so the held message does not move under it (E-63).
        menu?.setOnDismissListener { actions.held() }
        return true
    }

    override fun bind(item: ChatItem) {
        item as ChatItem.Say
        val before = this.item
        this.item = item
        // A reused row starts clean: no remembered finger position from the last message.
        hasLift = false
        // A message retracted while its menu is open has nothing left to copy or report: the menu goes.
        if (before != null && before.options != item.options) menu?.dismiss()
        if (before == null || before.mine != item.mine || before.opens != item.opens ||
            before.links.isEmpty() != item.links.isEmpty()) {
            val fill = look.rounded(if (item.mine) colors.mine else colors.theirs, 14f)
            bubble.background = if (item.opens || item.links.isNotEmpty()) look.press(fill) else fill
            small.id = if (item.mine) R.id.chat_delivery else NO_ID
        }
        author.show(item.author)
        warnings.show(item.warnings.joinToString("\n"))
        // Links underlined in the path colour (plain spans; colour is not the only sign). The text
        // is set afresh on every bind, so a reused row never keeps the last message's spans.
        body.text = if (item.links.isEmpty()) item.text else SpannableString(item.text).apply {
            for (link in item.links) {
                setSpan(ForegroundColorSpan(look.live), link.start, link.end, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
                setSpan(UnderlineSpan(), link.start, link.end, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
            }
        }
        body.visibility = if (item.text.isEmpty()) View.GONE else View.VISIBLE
        body.setTextColor(if (item.retracted) look.soft else look.ink)
        small.show(item.small)
        small.setTextColor(when {
            !item.mine -> look.soft
            item.tone == ChatTone.LIVE -> look.live
            item.tone == ChatTone.ATTENTION -> look.wait
            else -> colors.mineSoft
        })
        small.typeface = if (item.mine && item.tone != ChatTone.SOFT) look.semibold else look.text
        bubble.isClickable = item.opens || item.links.isNotEmpty()
        bubble.isLongClickable = item.options.isNotEmpty()
        bubble.contentDescription = item.description
        if (before?.mine != item.mine) requestLayout()
    }

    override fun onMeasure(widthSpec: Int, heightSpec: Int) {
        val width = MeasureSpec.getSize(widthSpec)
        bubble.measure(MeasureSpec.makeMeasureSpec((width * share()).toInt(), MeasureSpec.AT_MOST),
            MeasureSpec.makeMeasureSpec(0, MeasureSpec.UNSPECIFIED))
        setMeasuredDimension(width, bubble.measuredHeight)
    }

    override fun onLayout(changed: Boolean, left: Int, top: Int, right: Int, bottom: Int) {
        val atEnd = (item?.mine == true) != (layoutDirection == LAYOUT_DIRECTION_RTL)
        val x = if (atEnd) right - left - bubble.measuredWidth else 0
        bubble.layout(x, 0, x + bubble.measuredWidth, bubble.measuredHeight)
    }
}

/**
 * One step of what happened: the dot on the line, the time and what happened. The line is drawn through the row. When
 * the frame is narrow for its times (a small phone, large text), the time stands above the text instead of beside it.
 */
internal class ChatStepView(context: Context, private val look: Look) : LinearLayout(context) {
    private val paint = Paint(Paint.ANTI_ALIAS_FLAG)
    private val time = look.label(14.5f, look.soft)
    private val column = LinearLayout(context)
    private val text = look.label(14.5f, look.ink)
    private val detail = look.label(13.5f, look.soft)
    private var step: ChatStep? = null
    private var stacked = false

    init {
        setWillNotDraw(false)
        minimumHeight = look.px(27f)
        setPaddingRelative(look.px(22f), 0, 0, look.px(4f))
        addView(time, LayoutParams(WRAP_CONTENT, WRAP_CONTENT))
        column.orientation = VERTICAL
        column.addView(text)
        column.addView(detail, LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { topMargin = look.px(1f) })
        addView(column, LayoutParams(0, WRAP_CONTENT, 1f))
        text.setLineSpacing(0f, 1.05f)
        isFocusable = true
    }

    fun bind(next: ChatStep, timeWidth: Int, stack: Boolean) {
        step = next
        if (stack != stacked) {
            stacked = stack
            (time.parent as ViewGroup).removeView(time)
            if (stack) column.addView(time, 0, LayoutParams(WRAP_CONTENT, WRAP_CONTENT))
            else addView(time, 0, LayoutParams(WRAP_CONTENT, WRAP_CONTENT))
        }
        time.text = next.time.orEmpty()
        if (stack) {
            time.visibility = if (next.time == null) GONE else VISIBLE
        } else {
            time.visibility = if (timeWidth == 0) GONE else VISIBLE
            time.layoutParams = (time.layoutParams as LayoutParams).apply { width = timeWidth }
        }
        text.text = next.text
        detail.show(next.detail)
        contentDescription = listOfNotNull(next.time, next.text, next.detail).joinToString(", ")
        invalidate()
    }

    override fun onDraw(canvas: Canvas) {
        val shown = step ?: return
        val rtl = layoutDirection == LAYOUT_DIRECTION_RTL
        val x = if (rtl) width - look.dp(6f) else look.dp(6f)
        // The dot stands at the middle of the first line: the time's when it is above the text.
        val first = if (stacked && time.visibility == VISIBLE) time else text
        val lines = first.layout
        val y = column.top + first.top + first.totalPaddingTop +
            if (lines != null && lines.lineCount > 0) (lines.getLineTop(0) + lines.getLineBottom(0)) / 2f else first.textSize / 2
        paint.strokeCap = Paint.Cap.BUTT
        if (shown.joinAbove || shown.joinBelow) {
            paint.style = Paint.Style.STROKE
            paint.strokeWidth = look.dp(2.4f)
            paint.color = look.live
            canvas.drawLine(x, if (shown.joinAbove) 0f else y, x, if (shown.joinBelow) height.toFloat() else y, paint)
        }
        val ring = when (shown.dot) {
            ChatDot.FILLED -> {
                paint.style = Paint.Style.FILL
                paint.color = look.live
                canvas.drawCircle(x, y, look.dp(5f), paint)
                return
            }
            ChatDot.NONE -> return
            ChatDot.RING_LIVE -> look.live
            ChatDot.RING_WAIT -> look.wait
            ChatDot.RING_NONE -> look.none
        }
        paint.style = Paint.Style.FILL
        paint.color = look.ground
        canvas.drawCircle(x, y, look.dp(4f), paint)
        paint.style = Paint.Style.STROKE
        paint.strokeWidth = look.dp(2.2f)
        paint.color = ring
        canvas.drawCircle(x, y, look.dp(4f), paint)
    }
}

/** What happened to a message, below it: a frame in the path colour with the steps, a footer and Retract. */
internal class ChatTraceRow(context: Context, private val look: Look, private val actions: ChatActions) : ViewGroup(context), ChatRowView {
    private val panel = LinearLayout(context)
    private val steps = LinearLayout(context)
    private val divider = View(context)
    private val footer = look.label(13.5f, look.soft)
    private val retract = look.label(16f, look.wait, look.semibold)
    private var item: ChatItem.Trace? = null

    init {
        panel.id = R.id.chat_trace
        panel.orientation = LinearLayout.VERTICAL
        panel.background = GradientDrawable().apply {
            cornerRadius = look.dp(14f)
            setStroke(look.px(1.5f).coerceAtLeast(1), look.live)
        }
        panel.setPadding(look.px(13f), look.px(11f), look.px(13f), look.px(8f))
        steps.orientation = LinearLayout.VERTICAL
        panel.addView(steps)
        divider.setBackgroundColor(look.line)
        panel.addView(divider, LinearLayout.LayoutParams(MATCH_PARENT, look.px(1f).coerceAtLeast(1)).apply { topMargin = look.px(2f) })
        footer.setPadding(0, look.px(7f), 0, look.px(2f))
        footer.setLineSpacing(0f, 1.05f)
        footer.isFocusable = true
        panel.addView(footer)
        retract.id = R.id.group_chat_retract
        retract.setText(R.string.group_chat_retract)
        retract.gravity = Gravity.CENTER
        retract.minHeight = look.px(48f)
        retract.minWidth = look.px(48f)
        retract.setPadding(look.px(12f), 0, look.px(12f), 0)
        retract.background = look.press(null)
        retract.isClickable = true
        retract.isFocusable = true
        retract.speaksAsButton()
        retract.setOnClickListener { item?.let { actions.retract(it.id) } }
        // The word ends where the texts above end; its touch area reaches into the frame's margin.
        panel.addView(retract, LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { gravity = Gravity.END; marginEnd = -look.px(12f) })
        addView(panel)
    }

    private companion object {
        val DIGIT = Regex("[0-9]")
    }

    override fun accepts(item: ChatItem) = item is ChatItem.Trace

    override fun bind(item: ChatItem) {
        item as ChatItem.Trace
        val before = this.item
        this.item = item
        if (before?.steps != item.steps) {
            steps.removeAllViews()
            val probe = look.label(14.5f, look.soft)
            val times = item.steps.mapNotNull { it.time }
            // Every step keeps the same room for its time, so that the texts stand in one column; when that room would
            // take more than a third of the frame, the times stand above their texts. Measured with every digit a 0, so
            // that the room depends on the format of the time and not on its digits.
            val timeWidth = if (times.isEmpty()) 0
                else ceil(times.maxOf { probe.paint.measureText(it.replace(DIGIT, "0")) }).toInt() + look.px(10f)
            val frame = panelWidth(resources.displayMetrics.widthPixels - look.px(28f)) - look.px(26f + 22f)
            val stack = timeWidth * 3 > frame
            for (step in item.steps) steps.addView(ChatStepView(context, look).apply { bind(step, timeWidth, stack) })
        }
        steps.visibility = if (item.steps.isEmpty()) GONE else VISIBLE
        divider.visibility = if (item.steps.isEmpty() || item.footer.isEmpty()) GONE else VISIBLE
        footer.show(item.footer)
        retract.visibility = if (item.retract) VISIBLE else GONE
        // Retract brings its own room: its touch area is 48 dp high.
        panel.setPadding(panel.paddingLeft, panel.paddingTop, panel.paddingRight, look.px(if (item.retract) 2f else 8f))
        if (before?.mine != item.mine) requestLayout()
    }

    /** As wide as the widest message, or all the width when that is narrow: on a small phone and with large text. */
    private fun panelWidth(width: Int) = maxOf((width * 0.8f).toInt(), minOf(width, look.px(300f * resources.configuration.fontScale)))

    override fun onMeasure(widthSpec: Int, heightSpec: Int) {
        val width = MeasureSpec.getSize(widthSpec)
        panel.measure(MeasureSpec.makeMeasureSpec(panelWidth(width), MeasureSpec.EXACTLY), MeasureSpec.makeMeasureSpec(0, MeasureSpec.UNSPECIFIED))
        setMeasuredDimension(width, panel.measuredHeight)
    }

    override fun onLayout(changed: Boolean, left: Int, top: Int, right: Int, bottom: Int) {
        val atEnd = (item?.mine != false) != (layoutDirection == LAYOUT_DIRECTION_RTL)
        val x = if (atEnd) right - left - panel.measuredWidth else 0
        panel.layout(x, 0, x + panel.measuredWidth, panel.measuredHeight)
    }
}

/** "Older messages" at the top of the list, "Newer messages" at its end. */
internal class ChatPageRow(context: Context, private val look: Look, private val actions: ChatActions) : LinearLayout(context), ChatRowView {
    private val button = look.label(15f, look.ink, look.semibold)
    private var older = true

    init {
        gravity = Gravity.CENTER_HORIZONTAL
        button.gravity = Gravity.CENTER
        button.minHeight = look.px(48f)
        button.setPadding(look.px(18f), look.px(4f), look.px(18f), look.px(4f))
        button.background = look.press(look.rounded(look.bar, 12f))
        button.isClickable = true
        button.isFocusable = true
        button.speaksAsButton()
        button.setOnClickListener { actions.page(older) }
        addView(button, LayoutParams(WRAP_CONTENT, WRAP_CONTENT))
    }

    override fun accepts(item: ChatItem) = item is ChatItem.Page

    override fun bind(item: ChatItem) {
        item as ChatItem.Page
        older = item.older
        button.id = if (item.older) R.id.group_chat_older else R.id.group_chat_newer
        button.show(item.label)
        // While another page is read, the buttons are seen to wait, as the old ones were (disabled).
        button.isEnabled = item.enabled
        button.alpha = if (item.enabled) 1f else 0.5f
    }
}

/** "2 earlier messages arrived above", below the newest message (E-72); a tap goes to the first of them. */
internal class ChatEarlierRow(context: Context, look: Look, actions: ChatActions) : LinearLayout(context), ChatRowView {
    private val button = look.label(14.5f, look.ink, look.semibold)

    init {
        gravity = Gravity.CENTER_HORIZONTAL
        button.id = R.id.group_chat_earlier
        button.gravity = Gravity.CENTER
        button.minHeight = look.px(48f)
        button.setPadding(look.px(18f), look.px(4f), look.px(18f), look.px(4f))
        button.background = look.press(look.rounded(look.bar, 12f))
        button.isClickable = true
        button.isFocusable = true
        button.speaksAsButton()
        button.setOnClickListener { actions.earlier() }
        addView(button, LayoutParams(WRAP_CONTENT, WRAP_CONTENT))
    }

    override fun accepts(item: ChatItem) = item is ChatItem.Earlier
    override fun bind(item: ChatItem) { button.show((item as ChatItem.Earlier).text) }
}

internal class ChatNoteRow(context: Context, look: Look) : LinearLayout(context), ChatRowView {
    private val text = look.label(15.5f, look.soft)

    init {
        setPadding(look.px(6f), look.px(10f), look.px(6f), look.px(10f))
        addView(text)
        text.setLineSpacing(0f, 1.05f)
    }

    override fun accepts(item: ChatItem) = item is ChatItem.Note
    override fun bind(item: ChatItem) { text.show((item as ChatItem.Note).text) }
}

/** Keeps the rows in order and touches a row only when its content changed, so that nothing flickers or loses focus. */
internal class ChatRows(
    private val container: LinearLayout, private val look: Look, private val colors: ChatColors, private val actions: ChatActions,
) {
    private val rows = LinkedHashMap<String, Pair<View, ChatItem>>()

    private fun create(item: ChatItem): View = when (item) {
        is ChatItem.Say -> ChatSayRow(container.context, look, colors, actions)
        is ChatItem.Trace -> ChatTraceRow(container.context, look, actions)
        is ChatItem.Page -> ChatPageRow(container.context, look, actions)
        is ChatItem.Note -> ChatNoteRow(container.context, look)
        is ChatItem.Earlier -> ChatEarlierRow(container.context, look, actions)
    }

    /** The room above a row: 6 dp between messages, 5 more where the author changes, and a frame close below its message. */
    private fun gap(item: ChatItem, first: Boolean): Int = when {
        first -> 0
        item is ChatItem.Trace -> look.px(5f)
        item is ChatItem.Say && item.turn -> look.px(11f)
        else -> look.px(6f)
    }

    fun show(items: List<ChatItem>) {
        val keep = items.map { it.key }.toSet()
        for (key in rows.keys.toList()) if (key !in keep) container.removeView(rows.remove(key)!!.first)
        items.forEachIndexed { index, item ->
            var entry = rows[item.key]
            if (entry != null && !(entry.first as ChatRowView).accepts(item)) {
                container.removeView(entry.first)
                entry = null
            }
            val view = entry?.first ?: create(item)
            val params = LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = gap(item, index == 0) }
            if (container.getChildAt(index) !== view) {
                container.removeView(view)
                container.addView(view, index, params)
            } else if ((view.layoutParams as LinearLayout.LayoutParams).topMargin != params.topMargin) {
                view.layoutParams = params
            }
            if (entry?.second != item) (view as ChatRowView).bind(item)
            rows[item.key] = view to item
        }
    }

    fun view(key: String): View? = rows[key]?.first

    /** The text of each message that counts as read once it was seen, with its ID. */
    fun unread(): Map<TextView, String> = rows.values.mapNotNull { (view, item) ->
        if (item is ChatItem.Say && item.unread) (view as ChatSayRow).body to item.id else null
    }.toMap()
}

/** The bar to write: a note and the length above, the text field and Send. It reaches under the system's own bar. */
internal class ChatWriteBar(context: Context, private val look: Look) : LinearLayout(context) {
    val status = look.label(13.5f, look.soft)
    val count = look.label(13f, look.soft)
    val input = EditText(context)
    val send = Button(context)
    private val notes = LinearLayout(context)

    init {
        id = R.id.chat_write
        orientation = VERTICAL
        setBackgroundColor(look.bar)
        setPadding(look.px(14f), look.px(10f), look.px(12f), look.px(10f))
        status.id = R.id.group_chat_status
        status.accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
        status.setLineSpacing(0f, 1.05f)
        count.id = R.id.chat_count
        count.gravity = Gravity.END
        notes.gravity = Gravity.CENTER_VERTICAL
        notes.addView(status, LayoutParams(0, WRAP_CONTENT, 1f))
        notes.addView(count, LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { marginStart = look.px(10f) })
        addView(notes, LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { bottomMargin = look.px(8f) })
        input.id = R.id.group_chat_input
        input.background = look.rounded(look.ground, 12f)
        input.setPadding(look.px(15f), look.px(12f), look.px(15f), look.px(12f))
        input.minHeight = look.px(50f)
        input.setTextSize(TypedValue.COMPLEX_UNIT_SP, 16.5f)
        input.typeface = look.text
        input.setTextColor(look.ink)
        input.setHintTextColor(look.soft)
        input.inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_CAP_SENTENCES or InputType.TYPE_TEXT_FLAG_MULTI_LINE
        input.maxLines = 4
        input.gravity = Gravity.CENTER_VERTICAL or Gravity.START
        send.id = R.id.group_chat_send
        send.setText(R.string.group_chat_send)
        send.isAllCaps = false
        send.stateListAnimator = null
        send.background = look.press(look.rounded(look.live, 12f))
        send.setTextColor(look.onLive)
        send.typeface = look.semibold
        send.setTextSize(TypedValue.COMPLEX_UNIT_SP, 16f)
        send.minHeight = look.px(50f)
        send.minimumHeight = look.px(50f)
        send.minWidth = 0
        send.minimumWidth = 0
        send.setPadding(look.px(20f), 0, look.px(20f), 0)
        // Send stays at the bottom while the text grows to more lines (not on the first line's baseline).
        val row = LinearLayout(context).apply { gravity = Gravity.BOTTOM; isBaselineAligned = false }
        row.addView(input, LayoutParams(0, WRAP_CONTENT, 1f))
        row.addView(send, LayoutParams(WRAP_CONTENT, look.px(50f)).apply { marginStart = look.px(10f) })
        addView(row, LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        showNotes()
    }

    /** Room at the bottom for the system's own bar, or for the keyboard. */
    fun setBottomInset(inset: Int) = setPadding(paddingLeft, paddingTop, paddingRight, look.px(10f) + inset)

    fun note(text: String, attention: Boolean = false) {
        status.text = text
        status.setTextColor(if (attention) look.wait else look.soft)
        status.typeface = if (attention) look.semibold else look.text
        showNotes()
    }

    fun length(text: String) {
        count.text = text
        showNotes()
    }

    fun enable(on: Boolean) {
        send.isEnabled = on
        send.alpha = if (on) 1f else 0.5f
    }

    private fun showNotes() {
        status.visibility = if (status.text.isNullOrEmpty()) GONE else VISIBLE
        count.visibility = if (count.text.isNullOrEmpty()) GONE else VISIBLE
        notes.visibility = if (status.visibility == GONE && count.visibility == GONE) GONE else VISIBLE
    }
}

/**
 * The menu of a held message (E-75): its rows in the order of [options], each with its view id and text. A row does
 * what the message offers when it is tapped ([now]), so a message that was retracted meanwhile is neither copied nor
 * reported.
 */
internal fun chatSayMenu(
    options: List<ChatOption>, copy: (text: String) -> Unit,
    openLinks: (id: String, links: List<LinkText.Link>) -> Unit,
    report: (about: String, id: String) -> Unit, now: () -> ChatItem.Say?,
): List<Triple<Int, Int, () -> Unit>> =
    options.map { option ->
        when (option) {
            ChatOption.COPY -> Triple(R.id.chat_copy, R.string.chat_screen_copy) { now()?.copyText?.let(copy); Unit }
            ChatOption.OPEN_LINK -> Triple(R.id.chat_open_link, R.string.link_menu) {
                now()?.takeIf { it.links.isNotEmpty() }?.let { openLinks(it.id, it.links) }; Unit
            }
            ChatOption.REPORT -> Triple(R.id.chat_report, R.string.chat_screen_report) {
                now()?.let { say -> say.report?.let { report(it, say.id) } }; Unit
            }
        }
    }

/**
 * The menu at the top, and that of a held message: a few rows of at least 48 dp, in the colours of the screen, below
 * the [side] (Gravity.END or Gravity.START) of its anchor.
 */
internal fun showChatMenu(anchor: View, look: Look, entries: List<Triple<Int, Int, () -> Unit>>, side: Int = Gravity.END): PopupWindow {
    val context = anchor.context
    val list = LinearLayout(context).apply {
        orientation = LinearLayout.VERTICAL
        setPadding(0, look.px(6f), 0, look.px(6f))
    }
    // As wide as the longest label, at least 200 dp, at most the screen: a fixed width lets a label that has to wrap with
    // large text take the height it needs.
    val probe = look.label(16f, look.ink, look.medium)
    val widest = entries.maxOf { probe.paint.measureText(context.getString(it.second)) }
    val width = minOf(context.resources.displayMetrics.widthPixels - look.px(32f), maxOf(look.px(200f), ceil(widest).toInt() + look.px(44f)))
    val popup = PopupWindow(list, width, WRAP_CONTENT, true)
    for ((viewId, label, run) in entries) {
        list.addView(look.label(16f, look.ink, look.medium).apply {
            id = viewId
            setText(label)
            gravity = Gravity.CENTER_VERTICAL
            minHeight = look.px(48f)
            setPadding(look.px(20f), look.px(4f), look.px(24f), look.px(4f))
            background = look.press(null)
            isClickable = true
            isFocusable = true
            speaksAsButton()
            setOnClickListener { popup.dismiss(); run() }
        }, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
    }
    popup.setBackgroundDrawable(look.rounded(look.bar, 12f))
    popup.elevation = look.dp(8f)
    popup.showAsDropDown(anchor, if (side == Gravity.END) -look.px(8f) else 0, -look.px(8f), side)
    return popup
}
