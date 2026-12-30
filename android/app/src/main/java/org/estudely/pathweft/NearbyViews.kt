@file:android.annotation.SuppressLint("ViewConstructor")

package org.estudely.pathweft

import android.app.Activity
import android.app.Dialog
import android.graphics.Typeface
import android.text.InputType
import android.view.Gravity
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.view.accessibility.AccessibilityNodeInfo
import android.widget.Button
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import kotlin.math.min

/*
 * The drawing of Nearby (docs/nearby-mockups.html): square signs for strangers, plain-text messages (never
 * LinkSheets, never links), and the sheets for a person, blocking, reporting, the first message and the rules.
 * At 200% text the sheets are full pages that scroll, with the button row fixed below the scrolling part.
 */

/** What a tap or a sheet in Nearby asks the activity for. */
internal interface NearbyActions {
    fun openPerson(line: NearbyMessageLine)
    fun copy(text: String)
    /** Fetch what a report may contain, then show the report sheet. */
    fun report(line: NearbyMessageLine)
    /** Block [author]; [done] says whether it worked, on the caller's thread. */
    fun block(author: String, done: (Boolean) -> Unit)
    /** Keep a block to offer when the person comes back from the mail step of a report. */
    fun stashPendingBlock(line: NearbyMessageLine) {}
    /** Open the blocking sheet for this message (with its confirmation), as the person sheet does. */
    fun confirmBlock(line: NearbyMessageLine)
    /** Agree to the rules and take [name]; the error is null on success. */
    fun agreeRules(name: String, done: (NearbyError?) -> Unit)
    /** Change only the name (the day key stays); the error is null on success. */
    fun changeName(name: String, done: (NearbyError?) -> Unit)
    fun openTerms()
    fun seenNewDay()
    /** Hand a finished report over (NearbyReports); [done] says whether it was handed over. */
    fun sendReport(report: NearbyReport, extra: String, blockAfter: Boolean, mailStarted: () -> Unit, done: (Boolean) -> Unit)
    /** The look-alike warning for [name] against the owner's contacts, or null (design B). */
    fun contactWarning(name: String): String?
    /** Start "Ask to chat" for [line] (or open the name step first when no name is set today). */
    fun askToChat(line: NearbyMessageLine) {}
    /** Open the Agreed sheet / chat for an agreed ask row. */
    fun openAgreedAsk(row: NearbyAskRow) {}
    /** Dismiss an ended ask row from the person sheet. */
    fun dismissAsk(id: String, done: (Boolean) -> Unit) { done(false) }
    /** Whether Ask to chat is supported by the running node (for TalkBack actions on message rows). */
    fun asksSupported(): Boolean = false
}

/** Does nothing: a screen that needs only some of the actions delegates the rest to this. */
internal object NearbyNoActions : NearbyActions {
    override fun openPerson(line: NearbyMessageLine) = Unit
    override fun copy(text: String) = Unit
    override fun report(line: NearbyMessageLine) = Unit
    override fun confirmBlock(line: NearbyMessageLine) = Unit
    override fun block(author: String, done: (Boolean) -> Unit) = done(false)
    override fun agreeRules(name: String, done: (NearbyError?) -> Unit) = Unit
    override fun changeName(name: String, done: (NearbyError?) -> Unit) = Unit
    override fun openTerms() = Unit
    override fun seenNewDay() = Unit
    override fun sendReport(report: NearbyReport, extra: String, blockAfter: Boolean, mailStarted: () -> Unit,
                            done: (Boolean) -> Unit) = done(false)
    override fun contactWarning(name: String): String? = null
}

/** Every sheet an activity opened, with its resize hook so orientation changes keep it fitted. */
private val nearbyDialogs = java.util.WeakHashMap<Activity, MutableList<Pair<Dialog, () -> Unit>>>()

internal fun Activity.trackNearbyDialog(dialog: Dialog, resize: () -> Unit = {}) {
    synchronized(nearbyDialogs) {
        val list = nearbyDialogs.getOrPut(this) { mutableListOf() }
        list.add(dialog to resize)
    }
}

internal fun Activity.resizeNearbyDialogs() {
    val tracked = synchronized(nearbyDialogs) { nearbyDialogs[this]?.toList().orEmpty() }
    tracked.forEach { (dialog, resize) -> if (dialog.isShowing) runCatching { resize() } }
}

internal fun Activity.dismissNearbyDialogs() {
    val tracked = synchronized(nearbyDialogs) { nearbyDialogs.remove(this).orEmpty() }
    tracked.forEach { runCatching { it.first.dismiss() } }
}

internal fun lookSheetButton(context: android.content.Context, look: Look, style: ButtonStyle, label: Int): Button =
    look.chatButton(context, style).apply { setText(label) }

/**
 * A sheet from the bottom of the screen: at most 560 dp wide. Its buttons are measured first and stand
 * above the keyboard; its text scrolls in what is left. The window is as large as the screen, and the
 * sheet keeps clear of the bars and the keyboard by itself, as the Nearby screen does ([padForBars]).
 * Android does not make a lower window smaller when the keyboard opens, so that the keyboard covered the
 * buttons (a tester's phone, 0.3.26), and now and then it leaves a large one as it was too.
 */
internal fun Activity.nearbySheet(look: Look, buttons: List<Button>, fill: (LinearLayout) -> Unit): Dialog {
    val column = LinearLayout(this).apply {
        orientation = LinearLayout.VERTICAL
        setPadding(look.px(20f), look.px(16f), look.px(20f), look.px(8f))
    }
    fill(column)
    val scroll = ScrollView(this).apply {
        id = R.id.nearby_sheet_scroll
        addView(column)
    }
    val bar = ButtonBar(this).apply { buttons.forEach { addView(it) } }
    val sheet = LinearLayout(this).apply {
        orientation = LinearLayout.VERTICAL
        background = look.chatShape(look.bar, 16f)
        isClickable = true // a tap on the sheet is not a tap beside it
        importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
        // With this weight the text gives way when the height is short, never the bar.
        addView(scroll, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT, 1f))
        addView(bar, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
    }
    val dialog = Dialog(this)
    val room = object : android.widget.FrameLayout(this) {
        // Some of the page stays in sight above the sheet.
        override fun measureChildWithMargins(child: View, widthSpec: Int, widthUsed: Int, heightSpec: Int, heightUsed: Int) =
            super.measureChildWithMargins(child, widthSpec, widthUsed, heightSpec,
                heightUsed + (MeasureSpec.getSize(heightSpec) - paddingTop - paddingBottom) * 8 / 100)
    }.apply {
        importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
        setOnClickListener { dialog.cancel() }
        val width = min(resources.displayMetrics.widthPixels, look.px(NearbyModel.LANDSCAPE_MAX_DP.toFloat()))
        addView(sheet, android.widget.FrameLayout.LayoutParams(width, WRAP_CONTENT, Gravity.BOTTOM or Gravity.CENTER_HORIZONTAL))
    }
    room.padForBars(keyboard = true)
    dialog.setContentView(room)
    dialog.window?.apply {
        setLayout(MATCH_PARENT, MATCH_PARENT)
        if (android.os.Build.VERSION.SDK_INT >= 30) {
            @Suppress("DEPRECATION") // the default on newer Android versions
            setDecorFitsSystemWindows(false)
            attributes = attributes.apply { fitInsetsTypes = 0 }
        }
        @Suppress("DEPRECATION") // the way that works for a dialog on every Android version
        setSoftInputMode(android.view.WindowManager.LayoutParams.SOFT_INPUT_ADJUST_RESIZE)
        setBackgroundDrawable(android.graphics.drawable.ColorDrawable(0x00000000))
    }
    trackNearbyDialog(dialog)
    return dialog
}

internal fun Look.sheetTitle(context: android.content.Context, text: String): TextView =
    label(20f, ink, bold).apply {
        // Titles are shown unchanged (names were cleaned when read) and are never cut to a name's length.
        this.text = text
        lookHeading(this)
        setPadding(0, 0, 0, px(6f))
    }

internal fun Look.lookHeading(view: TextView) { heading(view) }

/**
 * The 4 signs in their own chip: monospace, soft, on the line colour. A name can never fake them,
 * because the chip always stands apart from the name and is never part of its text.
 */
internal fun Look.signsChip(context: android.content.Context, signs: String, title: Boolean = false): TextView =
    label(if (title) 17f else 13.5f, soft, android.graphics.Typeface.MONOSPACE).apply {
        text = signs
        maxLines = 1
        background = chatShape(line, 6f)
        setPadding(px(8f), px(3f), px(8f), px(4f))
        // In a message row the row's own description already speaks the signs; in a title the chip is read.
        if (!title) importantForAccessibility = android.view.View.IMPORTANT_FOR_ACCESSIBILITY_NO
    }

/** The 4 signs as a chip inside running text, so a title wraps as one sentence around them. */
private class SignsSpan(private val look: Look, private val size: Float) : android.text.style.ReplacementSpan() {
    private fun chipPaint(paint: android.graphics.Paint) = android.graphics.Paint(paint).apply {
        textSize = paint.textSize * size
        typeface = android.graphics.Typeface.MONOSPACE
    }

    override fun getSize(paint: android.graphics.Paint, text: CharSequence, start: Int, end: Int,
                         fm: android.graphics.Paint.FontMetricsInt?): Int {
        fm?.let { paint.getFontMetricsInt(it) }
        return (chipPaint(paint).measureText(text, start, end) + 2 * look.px(8f)).toInt()
    }

    override fun draw(canvas: android.graphics.Canvas, text: CharSequence, start: Int, end: Int, x: Float,
                      top: Int, y: Int, bottom: Int, paint: android.graphics.Paint) {
        val chip = chipPaint(paint)
        val width = chip.measureText(text, start, end) + 2 * look.px(8f)
        val back = android.graphics.Paint(android.graphics.Paint.ANTI_ALIAS_FLAG).apply { color = look.line }
        val radius = look.px(6f).toFloat()
        canvas.drawRoundRect(x, y + chip.ascent() - look.px(2f), x + width, y + chip.descent() + look.px(2f),
            radius, radius, back)
        chip.color = look.soft
        canvas.drawText(text, start, end, x + look.px(8f), y.toFloat(), chip)
    }
}

/**
 * A title around a person's name and 4 signs (e.g. "Kite K7QD asks to chat"): one text, so the name,
 * the signs and the words follow each other with normal spaces and wrap together. A name is never cut.
 * The signs stand in their own chip, which a name can never fake.
 */
internal fun Look.signsText(context: android.content.Context, template: String, name: String, signs: String): TextView {
    val (shownName, shownSigns) = NearbySafe.signsTitle(name, signs)
    val built = android.text.SpannableStringBuilder()
    built.append(template.substringBefore("\u0001")).append(NearbySafe.wrapped(shownName))
    if (shownSigns.isNotEmpty()) {
        built.append(template.substringAfter("\u0001").substringBefore("\u0002"))
        val from = built.length
        built.append(shownSigns)
        built.setSpan(SignsSpan(this, 0.85f), from, built.length, android.text.Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
    }
    built.append(template.substringAfter("\u0002"))
    return label(20f, ink, bold).apply {
        text = built
        setLineSpacing(0f, 1.1f)
        lookHeading(this)
        setPadding(0, 0, 0, px(6f))
    }
}

/** A person's name and signs as a title. */
internal fun Look.personTitle(context: android.content.Context, name: String, signs: String): TextView =
    signsText(context, "\u0001 \u0002", name, signs)

internal fun Look.sheetText(context: android.content.Context, text: String, color: Int = soft, size: Float = 15.5f): TextView =
    label(size, color).apply {
        this.text = text
        setLineSpacing(0f, 1.1f)
        setPadding(0, px(4f), 0, px(4f))
    }

/** Shows what is wrong and scrolls to it: with the keyboard open it can stand outside the text in sight. */
private fun TextView.say(problem: String) {
    text = problem
    visibility = View.VISIBLE
    post { requestRectangleOnScreen(android.graphics.Rect(0, 0, width, height)) }
}

internal fun nameField(activity: Activity, look: Look, initial: String, hint: String): EditText =
    EditText(activity).apply {
        id = R.id.nearby_name_field
        background = look.chatShape(look.ground, 12f)
        setPadding(look.px(15f), look.px(12f), look.px(15f), look.px(12f))
        minHeight = look.px(50f)
        setTextSize(android.util.TypedValue.COMPLEX_UNIT_SP, 16.5f)
        typeface = look.text
        setTextColor(look.ink)
        setHintTextColor(look.soft)
        inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_CAP_SENTENCES
        // A long name wraps instead of running out of the field.
        setHorizontallyScrolling(false)
        maxLines = 3
        setText(initial)
        setHint(hint)
        setSelection(initial.length)
    }

/** The square sign of a stranger: never the round dot of a contact. */
private fun squareAvatar(context: android.content.Context, look: Look, name: String): TextView =
    look.label(17f, look.ink, look.bold).apply {
        background = look.chatShape(look.tint, 8f)
        gravity = Gravity.CENTER
        text = name.codePoints().limit(1).mapToObj { String(Character.toChars(it)).uppercase() }
            .findFirst().orElse("?")
        importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
    }

/**
 * The line above someone's message: avatar, name, signs, time. When the name does not fit beside the
 * signs and the time (large text, narrow phone), it gets its own line and they go under it, so
 * neither the name nor the signs are ever cut.
 */
internal class NearbyHead(
    context: android.content.Context, private val look: Look,
    private val avatar: View, private val name: TextView, private val chip: View?, private val time: TextView,
) : android.view.ViewGroup(context) {
    private val avatarSize = look.px(38f)
    private val nameGap = look.px(10f)
    private val timeGap = look.px(if (chip != null) 10f else 8f)
    private val chipGap = look.px(8f)
    private var stacked = false
    /** The time under the signs too, when even those two do not fit side by side. */
    private var timeBelow = false

    init {
        addView(avatar); addView(name); chip?.let { addView(it) }; addView(time)
    }

    override fun onMeasure(widthSpec: Int, heightSpec: Int) {
        val width = MeasureSpec.getSize(widthSpec)
        val free = MeasureSpec.makeMeasureSpec(0, MeasureSpec.UNSPECIFIED)
        avatar.measure(MeasureSpec.makeMeasureSpec(avatarSize, MeasureSpec.EXACTLY),
            MeasureSpec.makeMeasureSpec(avatarSize, MeasureSpec.EXACTLY))
        name.measure(free, free)
        chip?.measure(free, free)
        time.measure(free, free)
        val room = (width - avatarSize - nameGap).coerceAtLeast(0)
        val chipWide = chip?.let { it.measuredWidth } ?: 0
        val rest = (if (chip != null) chipGap + chipWide else 0) + timeGap + time.measuredWidth
        stacked = name.measuredWidth + rest > room
        val height = if (!stacked) {
            maxOf(avatarSize, name.measuredHeight, chip?.measuredHeight ?: 0, time.measuredHeight)
        } else {
            val atMost = MeasureSpec.makeMeasureSpec(room, MeasureSpec.AT_MOST)
            name.measure(atMost, free)
            time.measure(atMost, free)
            timeBelow = chip != null && chipWide + timeGap + time.measuredWidth > room
            val second = if (timeBelow) (chip?.measuredHeight ?: 0) + time.measuredHeight
                else maxOf(chip?.measuredHeight ?: 0, time.measuredHeight)
            maxOf(avatarSize, name.measuredHeight + second)
        }
        setMeasuredDimension(width, height)
    }

    override fun onLayout(changed: Boolean, l: Int, t: Int, r: Int, b: Int) {
        val width = r - l
        val height = b - t
        val rtl = layoutDirection == View.LAYOUT_DIRECTION_RTL
        // [start] counts from the reading side.
        fun place(view: View, start: Int, top: Int) {
            val left = if (rtl) width - start - view.measuredWidth else start
            view.layout(left, top, left + view.measuredWidth, top + view.measuredHeight)
        }
        fun centred(view: View) = (height - view.measuredHeight) / 2
        var start = avatarSize + nameGap
        if (!stacked) {
            place(avatar, 0, centred(avatar))
            place(name, start, centred(name))
            // Signs and time stand at the end of the line.
            var end = width - time.measuredWidth
            place(time, end, centred(time))
            chip?.let { end -= timeGap + it.measuredWidth; place(it, end, centred(it)) }
        } else {
            place(avatar, 0, 0)
            place(name, start, 0)
            val second = name.measuredHeight
            chip?.let { place(it, start, second) }
            if (chip == null) place(time, start, second)
            else if (timeBelow) place(time, start, second + chip.measuredHeight)
            else {
                start += chip.measuredWidth + timeGap
                place(time, start, second + (chip.measuredHeight - time.measuredHeight) / 2)
            }
        }
    }
}

/**
 * One Nearby message, as one stop for TalkBack. The text is plain text: no links are made of it here.
 * A tap on someone else's message opens their person sheet; holding offers Copy and Report.
 */
internal class NearbyMessageRow(
    context: android.content.Context, private val look: Look, private val colors: ChatColors,
    private val actions: NearbyActions,
) : LinearLayout(context) {
    private val avatar = squareAvatar(context, look, "")
    private val body = look.label(16.5f, look.ink).apply { setLineSpacing(0f, 1.05f) }
    private val small = look.label(13f, look.soft)
    private var line: NearbyMessageLine? = null
    private var menu: android.widget.PopupWindow? = null

    init {
        id = R.id.nearby_row
        orientation = VERTICAL
        setPadding(look.px(14f), look.px(8f), look.px(14f), look.px(8f))
        body.setTextIsSelectable(false)
        accessibilityDelegate = object : View.AccessibilityDelegate() {
            override fun onInitializeAccessibilityNodeInfo(host: View, info: AccessibilityNodeInfo) {
                super.onInitializeAccessibilityNodeInfo(host, info)
                val shown = line ?: return
                if (!shown.own) info.addAction(AccessibilityNodeInfo.AccessibilityAction(
                    AccessibilityNodeInfo.ACTION_CLICK, context.getString(R.string.nearby_open_person)))
                info.addAction(AccessibilityNodeInfo.AccessibilityAction(
                    AccessibilityNodeInfo.ACTION_LONG_CLICK, context.getString(R.string.chat_screen_options)))
                // Copy, Report and Block as direct TalkBack actions, not only behind the long-press menu.
                info.addAction(AccessibilityNodeInfo.AccessibilityAction(
                    R.id.nearby_copy, context.getString(R.string.nearby_copy)))
                if (shown.canReport) {
                    if (actions.asksSupported()) {
                        info.addAction(AccessibilityNodeInfo.AccessibilityAction(
                            R.id.nearby_action_ask, context.getString(R.string.nearby_ask_to_chat)))
                    }
                    info.addAction(AccessibilityNodeInfo.AccessibilityAction(
                        R.id.nearby_report, context.getString(R.string.nearby_report)))
                    info.addAction(AccessibilityNodeInfo.AccessibilityAction(
                        R.id.nearby_action_block, context.getString(R.string.nearby_block)))
                }
            }

            override fun performAccessibilityAction(host: View, action: Int, args: android.os.Bundle?): Boolean {
                val shown = line ?: return super.performAccessibilityAction(host, action, args)
                return when (action) {
                    R.id.nearby_copy -> { actions.copy(shown.copyText); true }
                    R.id.nearby_action_ask -> if (shown.canReport && actions.asksSupported()) {
                        actions.askToChat(shown); true
                    } else super.performAccessibilityAction(host, action, args)
                    R.id.nearby_report -> if (shown.canReport) { actions.report(shown); true }
                        else super.performAccessibilityAction(host, action, args)
                    R.id.nearby_action_block -> if (shown.canReport) { actions.confirmBlock(shown); true }
                        else super.performAccessibilityAction(host, action, args)
                    else -> super.performAccessibilityAction(host, action, args)
                }
            }
        }
    }

    override fun onDetachedFromWindow() {
        menu?.dismiss(); menu = null
        super.onDetachedFromWindow()
    }

    fun bind(next: NearbyMessageLine) {
        line = next
        removeAllViews()
        // The row is bound again when its line changes: these two still sit in the bubble made last time.
        for (kept in listOf(body, small)) (kept.parent as? android.view.ViewGroup)?.removeView(kept)
        if (next.own) {
            val bubble = LinearLayout(context).apply {
                orientation = VERTICAL
                background = look.chatShape(colors.mine, 14f)
                setPadding(look.px(13f), look.px(9f), look.px(13f), look.px(8f))
                addView(body, LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT))
                addView(small, LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { topMargin = look.px(2f) })
            }
            body.text = next.text
            body.setTextColor(look.ink)
            small.text = next.small
            small.setTextColor(if (next.passedOn) look.live else colors.mineSoft)
            small.typeface = if (next.passedOn) look.semibold else look.text
            addView(bubble, LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { gravity = Gravity.END })
            setOnClickListener(null)
            isClickable = false
            background = null
        } else {
            val mine = next
            val who = look.label(15.5f, look.ink, look.semibold).apply {
                text = NearbySafe.wrapped(mine.authorName.orEmpty())
            }
            val head = NearbyHead(context, look,
                squareAvatar(context, look, mine.authorName.orEmpty()), who,
                if (mine.signs.isNotEmpty()) look.signsChip(context, mine.signs) else null,
                look.label(13.5f, look.soft).apply { text = mine.small })
            val column = LinearLayout(context).apply {
                orientation = VERTICAL
                setPadding(look.px(48f), look.px(2f), 0, 0)
                body.text = mine.text
                body.setTextColor(look.ink)
                addView(body, LayoutParams(MATCH_PARENT, WRAP_CONTENT))
                mine.sameName?.let { same ->
                    addView(look.label(13.5f, look.wait, look.semibold).apply { text = same },
                        LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { topMargin = look.px(3f) })
                }
            }
            addView(head, LayoutParams(MATCH_PARENT, WRAP_CONTENT))
            addView(column)
            isClickable = true
            setOnClickListener { line?.let { actions.openPerson(it) } }
            background = look.chatRipple(null)
        }
        isFocusable = true
        contentDescription = next.description
        setOnLongClickListener { options() }
    }

    private fun options(): Boolean {
        val shown = line ?: return false
        val entries = mutableListOf<Triple<Int, Int, () -> Unit>>(
            Triple(R.id.nearby_copy, R.string.nearby_copy) { actions.copy(shown.copyText) })
        if (shown.canReport) entries += Triple(R.id.nearby_report, R.string.nearby_report) { actions.report(shown) }
        menu = showChatMenu(this, look, entries)
        return true
    }
}

internal fun nearbyErrorText(texts: NearbyTexts, error: NearbyError?): String = when (error) {
    // A bad name from the node is not a length problem (the sheet checks the length first):
    // the plain words, unless the name really is the wrong length.
    NearbyError.BAD_NAME, NearbyError.RESERVED_NAME ->
        texts.text(NearbySafe.badNameText(error, lengthWrong = false))
    NearbyError.BLOCK_FULL -> texts.text(NearbyMsg.BLOCK_FULL)
    else -> texts.text(NearbyMsg.TRY_AGAIN)
}

/** The person sheet: who this may be, Ask to chat (or its state when supported), and Block / Report separately. */
internal fun Activity.showNearbyPerson(
    look: Look,
    texts: NearbyTexts,
    line: NearbyMessageLine,
    actions: NearbyActions,
    askView: PersonAskView = PersonAskView.Hidden,
): Dialog {
    val name = NearbySafe.name(line.authorName.orEmpty(), texts.text(NearbyMsg.SOMEONE))
    val signs = line.signs
    lateinit var dialog: Dialog
    val buttons = mutableListOf<Button>()
    var askButton: Button? = null
    var openChatButton: Button? = null
    var dismissButton: Button? = null
    when (askView) {
        PersonAskView.CanAsk -> {
            askButton = lookSheetButton(this, look, ButtonStyle.GO, R.string.nearby_ask_to_chat).apply {
                id = R.id.nearby_ask_button
            }
            buttons += askButton
        }
        is PersonAskView.Status -> {
            if (askView.canOpenChat) {
                openChatButton = lookSheetButton(this, look, ButtonStyle.GO, R.string.nearby_ask_open_chat).apply {
                    id = R.id.nearby_ask_open_chat
                }
                buttons += openChatButton
            }
            if (askView.canDismiss) {
                dismissButton = lookSheetButton(this, look, ButtonStyle.QUIET, R.string.nearby_ask_dismiss).apply {
                    id = R.id.nearby_ask_dismiss
                }
                buttons += dismissButton
            }
        }
        PersonAskView.Hidden, PersonAskView.AsksOff -> Unit
    }
    val block = lookSheetButton(this, look, ButtonStyle.FIX, R.string.nearby_block)
    val report = lookSheetButton(this, look, ButtonStyle.QUIET, R.string.nearby_report)
    buttons += block
    buttons += report
    dialog = nearbySheet(look, buttons) { column ->
        column.addView(look.personTitle(this, name, signs))
        actions.contactWarning(name)?.let { column.addView(look.sheetText(this, it, look.wait)) }
        column.addView(look.sheetText(this, texts.text(NearbyMsg.PERSON_INTRO)))
        line.sameName?.let { column.addView(look.sheetText(this, it, look.wait, 14f)) }
        when (askView) {
            is PersonAskView.Status -> column.addView(look.sheetText(this, askView.text,
                if (askView.canOpenChat) look.live else look.ink, 15.5f).apply {
                id = R.id.nearby_ask_state
                typeface = look.semibold
            })
            PersonAskView.AsksOff -> column.addView(look.sheetText(this, texts.text(NearbyMsg.ASKS_OFF_NOTE), look.soft, 14.5f).apply {
                id = R.id.nearby_ask_state
            })
            PersonAskView.Hidden, PersonAskView.CanAsk -> Unit
        }
    }
    askButton?.setOnClickListener { dialog.dismiss(); actions.askToChat(line) }
    openChatButton?.setOnClickListener {
        dialog.dismiss()
        if (askView is PersonAskView.Status) actions.openAgreedAsk(askView.row)
    }
    dismissButton?.setOnClickListener {
        if (askView is PersonAskView.Status) {
            dismissButton.isEnabled = false
            actions.dismissAsk(askView.row.id) { ok ->
                runOnUiThread {
                    if (ok) dialog.dismiss() else dismissButton.isEnabled = true
                }
            }
        }
    }
    block.setOnClickListener { dialog.dismiss(); showNearbyBlock(look, texts, line, actions) {} }
    report.setOnClickListener { dialog.dismiss(); actions.report(line) }
    dialog.show()
    return dialog
}

private fun Activity.blockTitleRow(look: Look, texts: NearbyTexts, name: String, signs: String): TextView {
    val (shownName, shownSigns) = NearbySafe.signsTitle(name, signs)
    return look.signsText(this, texts.text(NearbyMsg.BLOCK_TITLE, "\u0001", "\u0002"), name, signs).apply {
        contentDescription = texts.text(NearbyMsg.BLOCK_TITLE, shownName, shownSigns)
    }
}

/** Blocking one day key, with what it does and does not do said plainly. */
internal fun Activity.showNearbyBlock(
    look: Look, texts: NearbyTexts, name: String, signs: String, author: String,
    actions: NearbyActions, done: (Boolean) -> Unit,
): Dialog {
    lateinit var dialog: Dialog
    val block = lookSheetButton(this, look, ButtonStyle.FIX, R.string.nearby_block)
    val cancel = lookSheetButton(this, look, ButtonStyle.QUIET, R.string.nearby_cancel)
    dialog = nearbySheet(look, listOf(cancel, block)) { column ->
        column.addView(blockTitleRow(look, texts, name, signs))
        column.addView(look.sheetText(this, texts.text(NearbyMsg.BLOCK_TEXT_1)))
        column.addView(look.sheetText(this, texts.text(NearbyMsg.BLOCK_TEXT_2)))
    }
    cancel.setOnClickListener { dialog.dismiss(); done(false) }
    block.setOnClickListener {
        actions.block(author) { ok ->
            runOnUiThread {
                if (ok) dialog.dismiss()
                done(ok)
            }
        }
    }
    dialog.show()
    return dialog
}

internal fun Activity.showNearbyBlock(
    look: Look, texts: NearbyTexts, line: NearbyMessageLine, actions: NearbyActions, done: (Boolean) -> Unit,
): Dialog = showNearbyBlock(
    look, texts, NearbySafe.name(line.authorName.orEmpty(), texts.text(NearbyMsg.SOMEONE)), line.signs, line.author, actions, done)

/** The report sheet: what we get, what we cannot do, and the two ways to send it. Handing over is NearbyReports. */
internal fun Activity.showNearbyReport(
    look: Look, texts: NearbyTexts, line: NearbyMessageLine, report: NearbyReport, actions: NearbyActions,
): Dialog {
    lateinit var dialog: Dialog
    val send = lookSheetButton(this, look, ButtonStyle.GO, R.string.nearby_send_report)
    val sendBlock = lookSheetButton(this, look, ButtonStyle.FIX, R.string.nearby_report_and_block)
    val cancel = lookSheetButton(this, look, ButtonStyle.QUIET, R.string.nearby_cancel)
    val extra = EditText(this).apply {
        id = R.id.nearby_report_field
        background = look.chatShape(look.ground, 12f)
        setPadding(look.px(15f), look.px(12f), look.px(15f), look.px(12f))
        minHeight = look.px(50f)
        setTextSize(android.util.TypedValue.COMPLEX_UNIT_SP, 16.5f)
        typeface = look.text
        setTextColor(look.ink)
        setHintTextColor(look.soft)
        inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_MULTI_LINE
        maxLines = 4
        // Far more than anybody types; a pasted book would be too much to hand to a mail app.
        filters = arrayOf(android.text.InputFilter.LengthFilter(4_000))
        setHint(texts.text(NearbyMsg.REPORT_HINT))
    }
    dialog = nearbySheet(look, listOf(cancel, send, sendBlock)) { column ->
        column.addView(look.sheetTitle(this, texts.text(NearbyMsg.REPORT_TITLE)))
        column.addView(look.personTitle(this, report.name.ifEmpty { texts.text(NearbyMsg.SOMEONE) }, report.signs))
        column.addView(look.sheetText(this, report.text, look.ink, 16f))
        // By mail we also get the sender's address and versions; the in-app report does not.
        column.addView(look.sheetText(this, texts.text(
            if (NearbyReports.connector != null) NearbyMsg.REPORT_INTRO else NearbyMsg.REPORT_INTRO_MAIL)))
        column.addView(extra, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = look.px(8f) })
        column.addView(look.sheetText(this, texts.text(NearbyMsg.REPORT_HELP)))
    }
    var handing = false
    fun handed(blockAfter: Boolean) {
        if (handing) return // a second tap must not hand the report over twice
        handing = true
        send.isEnabled = false
        sendBlock.isEnabled = false
        // By mail the block is kept only once the mail app really opens (not on Cancel).
        val mailStarted = { if (blockAfter) actions.stashPendingBlock(line) }
        actions.sendReport(report, extra.text.toString(), blockAfter, mailStarted) { ok ->
            runOnUiThread {
                handing = false
                send.isEnabled = true
                sendBlock.isEnabled = true
                if (!ok) {
                    // Nothing was handed over (no mail app): offer the block at once instead.
                    if (blockAfter) {
                        dialog.dismiss()
                        val note = extra.text.toString()
                        val sheet = showNearbyBlock(look, texts, line, actions) {}
                        // However the block sheet ends, the person learns that no report went out.
                        if (NearbyReports.connector == null) sheet.setOnDismissListener {
                            if (!isDestroyed && !isFinishing) {
                                val clock = NearbyClock(java.time.ZoneId.systemDefault(),
                                    android.text.format.DateFormat.is24HourFormat(this))
                                NearbyReports.notSent(this, report, note,
                                    report.writtenAtMs?.let { clock.time(it) }.orEmpty())
                            }
                        }
                    }
                    return@runOnUiThread
                }
                dialog.dismiss()
                if (blockAfter) {
                    // In-app report: block now. By mail: when the person comes back from the
                    // mail step (the activity offers it once, also after recreation).
                    if (NearbyReports.connector != null) showNearbyBlock(look, texts, line, actions) {}
                }
            }
        }
    }
    cancel.setOnClickListener { dialog.dismiss() }
    send.setOnClickListener { handed(false) }
    sendBlock.setOnClickListener { handed(true) }
    dialog.show()
    return dialog
}

/** Before the first message (C2): who can read it, the name, and the rules. Agreeing goes through the node. */
internal fun Activity.showNearbyFirst(
    look: Look, texts: NearbyTexts, initialName: String, actions: NearbyActions, done: () -> Unit,
): Dialog {
    lateinit var dialog: Dialog
    val agree = lookSheetButton(this, look, ButtonStyle.GO, R.string.nearby_agree_and_write)
    val notNow = lookSheetButton(this, look, ButtonStyle.QUIET, R.string.nearby_not_now)
    val field = nameField(this, look, initialName, texts.text(NearbyMsg.NAME_HINT))
    val error = look.label(15f, look.wait, look.semibold).apply { visibility = View.GONE }
    dialog = nearbySheet(look, listOf(notNow, agree)) { column ->
        column.addView(look.sheetTitle(this, texts.text(NearbyMsg.BEFORE_YOU_WRITE)))
        column.addView(look.sheetText(this, texts.text(NearbyMsg.EVERYONE_CAN_READ)))
        column.addView(look.label(17.5f, look.ink, look.semibold).apply { text = texts.text(NearbyMsg.YOUR_NAME) })
        column.addView(field, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = look.px(6f) })
        column.addView(look.sheetText(this, texts.text(NearbyMsg.NAME_HELP)))
        column.addView(error, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        for (rule in listOf(NearbyMsg.RULE_1, NearbyMsg.RULE_2, NearbyMsg.RULE_3, NearbyMsg.RULE_4))
            column.addView(look.sheetText(this, texts.text(rule), look.ink))
        column.addView(look.sheetText(this, texts.text(NearbyMsg.DISAPPEAR)))
        val terms = Button(this, null, android.R.attr.borderlessButtonStyle).apply {
            isAllCaps = false
            minHeight = look.px(48f)
            setText(texts.text(NearbyMsg.TERMS_OF_USE))
            setOnClickListener { actions.openTerms() }
        }
        column.addView(terms, LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT))
    }
    notNow.setOnClickListener { dialog.dismiss() }
    var agreeing = false
    agree.setOnClickListener {
        if (agreeing) return@setOnClickListener
        val name = field.text.toString().trim()
        if (name.codePointCount(0, name.length) !in 2..20) {
            error.say(texts.text(NearbyMsg.BAD_NAME_SHORT)); return@setOnClickListener
        }
        if (NearbySafe.nameEndsWithSigns(name)) {
            error.say(texts.text(NearbyMsg.BAD_NAME_RESERVED)); return@setOnClickListener
        }
        agreeing = true
        agree.isEnabled = false
        actions.agreeRules(name) { failure ->
            runOnUiThread {
                if (failure == null) { dialog.dismiss(); done() }
                else {
                    agreeing = false; agree.isEnabled = true
                    error.say(nearbyErrorText(texts, failure))
                }
            }
        }
    }
    dialog.show()
    return dialog
}

/** Changing the name here: only the name, the day key (and its limits) stay. */
internal fun Activity.showNearbyNameChange(
    look: Look, texts: NearbyTexts, initialName: String, actions: NearbyActions, done: () -> Unit,
): Dialog {
    lateinit var dialog: Dialog
    val save = lookSheetButton(this, look, ButtonStyle.GO, R.string.nearby_save)
    val cancel = lookSheetButton(this, look, ButtonStyle.QUIET, R.string.nearby_cancel)
    val field = nameField(this, look, initialName, texts.text(NearbyMsg.NAME_HINT))
    val error = look.label(15f, look.wait, look.semibold).apply { visibility = View.GONE }
    dialog = nearbySheet(look, listOf(cancel, save)) { column ->
        column.addView(look.sheetTitle(this, texts.text(NearbyMsg.CHANGE_NAME)))
        column.addView(look.label(17.5f, look.ink, look.semibold).apply { text = texts.text(NearbyMsg.YOUR_NAME) })
        column.addView(field, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = look.px(6f) })
        column.addView(look.sheetText(this, texts.text(NearbyMsg.NAME_HELP)))
        column.addView(error, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
    }
    cancel.setOnClickListener { dialog.dismiss() }
    var saving = false
    save.setOnClickListener {
        if (saving) return@setOnClickListener
        val name = field.text.toString().trim()
        if (name.codePointCount(0, name.length) !in 2..20) {
            error.say(texts.text(NearbyMsg.BAD_NAME_SHORT)); return@setOnClickListener
        }
        if (NearbySafe.nameEndsWithSigns(name)) {
            error.say(texts.text(NearbyMsg.BAD_NAME_RESERVED)); return@setOnClickListener
        }
        saving = true
        save.isEnabled = false
        actions.changeName(name) { failure ->
            runOnUiThread {
                if (failure == null) { dialog.dismiss(); done() }
                else {
                    saving = false; save.isEnabled = true
                    error.say(nearbyErrorText(texts, failure))
                }
            }
        }
    }
    dialog.show()
    return dialog
}

/** The rules (C2) on their own page-line, from Nearby settings. */
internal fun Activity.showNearbyRules(look: Look, texts: NearbyTexts): Dialog {
    val close = lookSheetButton(this, look, ButtonStyle.QUIET, R.string.nearby_cancel)
    val dialog = nearbySheet(look, listOf(close)) { column ->
        column.addView(look.sheetTitle(this, texts.text(NearbyMsg.RULES)))
        for (rule in listOf(NearbyMsg.RULE_1, NearbyMsg.RULE_2, NearbyMsg.RULE_3, NearbyMsg.RULE_4))
            column.addView(look.sheetText(this, texts.text(rule), look.ink))
        column.addView(look.sheetText(this, texts.text(NearbyMsg.DISAPPEAR)))
    }
    close.setOnClickListener { dialog.dismiss() }
    dialog.show()
    return dialog
}

