@file:android.annotation.SuppressLint("ViewConstructor")

package org.estudely.pathweft

import android.app.Activity
import android.content.Context
import android.content.res.ColorStateList
import android.text.TextUtils
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.widget.Button
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView

/*
 * The pages above the Chats place: "Groups" and one group. The design draws such pages for a person and an app
 * (mine/app.html, ".head"): a back arrow, the name, and the content below, without the four places.
 */

/** The parts of a page that its activity fills in. */
internal class PageFrame(val title: TextView, val content: LinearLayout, val scroll: ScrollView)

/**
 * A page: the back arrow and the [title] at the top, then [contentId]'s column, which scrolls. With [keyboard] the
 * page also keeps clear of the keyboard, for a page with a text field. Use the theme `PathweftNetworkTheme`.
 */
internal fun Activity.pageScreen(look: Look, title: String, contentId: Int, keyboard: Boolean = false): PageFrame {
    val back = ImageView(this).apply {
        id = R.id.page_back
        setImageResource(R.drawable.ic_chats_back)
        imageTintList = ColorStateList.valueOf(look.ink)
        scaleType = ImageView.ScaleType.CENTER
        background = look.chatRipple(null)
        contentDescription = getString(R.string.group_page_back)
        isClickable = true
        isFocusable = true
        setOnClickListener { finish() }
    }
    val name = look.label(23f, look.ink, look.bold).apply { text = title; look.heading(this) }
    val head = LinearLayout(this).apply {
        gravity = Gravity.CENTER_VERTICAL
        minimumHeight = look.px(60f)
        setPadding(look.px(4f), 0, look.px(20f), 0)
        addView(back, LinearLayout.LayoutParams(look.px(48f), look.px(48f)))
        addView(name, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f).apply { marginStart = look.px(8f) })
    }
    val content = LinearLayout(this).apply {
        id = contentId
        orientation = LinearLayout.VERTICAL
        setPadding(0, 0, 0, look.px(24f))
    }
    val scroll = ScrollView(this).apply { addView(content); isFillViewport = true }
    val root = LinearLayout(this).apply {
        orientation = LinearLayout.VERTICAL
        setBackgroundColor(look.ground)
        addView(head)
        addView(scroll, LinearLayout.LayoutParams(MATCH_PARENT, 0, 1f))
    }
    setScreen(root, keyboard = keyboard)
    return PageFrame(name, content, scroll)
}

/** A heading with a line above it, as "No path right now" on the Network screen. */
internal fun Look.pageHeading(context: Context, text: Int, line: Boolean = true): View = LinearLayout(context).apply {
    orientation = LinearLayout.VERTICAL
    setPadding(0, px(if (line) 14f else 4f), 0, 0)
    if (line) addView(chatDivider(context))
    addView(label(15.5f, ink, semibold).apply {
        setText(text)
        heading(this)
        setPadding(px(20f), px(14f), px(20f), px(4f))
    })
}

/** A soft sentence with the page's margins. */
internal fun Look.pageNote(context: Context, text: CharSequence = "", id: Int = View.NO_ID, size: Float = 15.5f): TextView =
    label(size, soft).apply {
        if (id != View.NO_ID) this.id = id
        this.text = text
        setPadding(px(20f), px(4f), px(20f), px(4f))
        setLineSpacing(0f, 1.1f)
    }

/** A row of the page that is built once and bound again only when its line changed. */
internal class KeyedRows<T>(
    private val container: ViewGroup,
    private val key: (T) -> String,
    private val create: () -> View,
    private val bind: (View, T) -> Unit,
) {
    private val rows = LinkedHashMap<String, Pair<View, T>>()

    /** The row shown for [key], if there is one. */
    fun view(key: String): View? = rows[key]?.first

    fun show(items: List<T>) {
        val keep = items.map(key).toSet()
        for (old in rows.keys.toList()) if (old !in keep) container.removeView(rows.remove(old)!!.first)
        items.forEachIndexed { index, item ->
            val entry = rows[key(item)]
            val view = entry?.first ?: create().also { container.addView(it, index, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT)) }
            if (container.getChildAt(index) !== view) {
                container.removeView(view)
                container.addView(view, index, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
            }
            if (entry?.second != item) bind(view, item)
            rows[key(item)] = view to item
        }
    }
}

/** One invitation: the group in bold, its state in soft lines, and "Review" when the owner can decide it here. */
internal class InvitationRow(context: Context, private val look: Look, review: (InvitationLine) -> Unit) : LinearLayout(context) {
    private val title = look.label(17.5f, look.ink, look.semibold)
    private val lines = look.label(15.5f, look.soft).apply { setLineSpacing(0f, 1.1f) }
    private val button: Button = look.chatButton(context, ButtonStyle.FIX).apply { setText(R.string.chats_review) }
    private var line: InvitationLine? = null

    init {
        id = R.id.group_invitation_row
        orientation = VERTICAL
        setPadding(look.px(20f), look.px(10f), look.px(20f), look.px(10f))
        isFocusable = true
        addView(title)
        addView(lines)
        addView(button, LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { topMargin = look.px(8f) })
        button.setOnClickListener { line?.let(review) }
    }

    fun bind(next: InvitationLine) {
        line = next
        title.showText(next.title)
        lines.showText(next.lines.joinToString("\n"))
        button.visibility = if (next.canDecide) VISIBLE else GONE
        contentDescription = next.description
    }
}

/** One group on this phone: its name, and whether the owner is in it and what waits; a tap opens the group. */
internal class GroupRow(context: Context, private val look: Look, open: (GroupLine) -> Unit) : LinearLayout(context) {
    private val name = look.label(17.5f, look.ink, look.semibold).apply { maxLines = 2; ellipsize = TextUtils.TruncateAt.END }
    private val text = look.label(15.5f, look.soft)
    private var line: GroupLine? = null

    init {
        id = R.id.group_row
        orientation = VERTICAL
        minimumHeight = look.px(60f)
        gravity = Gravity.CENTER_VERTICAL
        setPadding(look.px(20f), look.px(9f), look.px(20f), look.px(9f))
        background = look.chatRipple(null)
        isClickable = true
        isFocusable = true
        addView(name)
        addView(text)
        setOnClickListener { line?.let(open) }
    }

    fun bind(next: GroupLine) {
        line = next
        name.showText(next.name)
        text.showText(next.text)
        text.setTextColor(if (next.attention) look.wait else look.soft)
        text.typeface = if (next.attention) look.semibold else look.text
        contentDescription = next.description
    }
}

/**
 * One member: their dot (in reach or not, none when not known), their name, and what is known about them. With
 * [actions] (E-66) a tap opens something (a contact's page, or what can be done about them), and the three dots at
 * the end open what can be done; TalkBack reads the row as one sentence and says what a double tap does.
 */
internal class MemberRow(context: Context, private val look: Look) : LinearLayout(context) {
    private val dot = DotsView(context, look)
    private val name = look.label(17.5f, look.ink, look.semibold)
    private val text = look.label(15.5f, look.soft)
    private val more = ImageView(context).apply {
        id = R.id.group_actions_member_more
        setImageResource(R.drawable.ic_group_actions_more)
        imageTintList = ColorStateList.valueOf(look.soft)
        scaleType = ImageView.ScaleType.CENTER
        background = look.chatRipple(null)
        isClickable = true
        isFocusable = true
        visibility = GONE
    }
    private var tapName: String? = null
    private var opens: Boolean? = null

    init {
        id = R.id.group_member_row
        gravity = Gravity.CENTER_VERTICAL
        minimumHeight = look.px(60f)
        setPadding(look.px(20f - DotsView.INSET), look.px(8f), look.px(20f), look.px(8f))
        isFocusable = true
        addView(dot, LayoutParams(WRAP_CONTENT, MATCH_PARENT).apply { marginEnd = look.px(62f - 20f + DotsView.INSET - DotsView.WIDTH) })
        val column = LinearLayout(context).apply { orientation = VERTICAL; addView(name); addView(text) }
        addView(column, LayoutParams(0, WRAP_CONTENT, 1f))
        addView(more, LayoutParams(look.px(48f), look.px(48f)).apply { marginStart = look.px(4f) })
        accessibilityDelegate = object : AccessibilityDelegate() {
            override fun onInitializeAccessibilityNodeInfo(host: View, info: android.view.accessibility.AccessibilityNodeInfo) {
                super.onInitializeAccessibilityNodeInfo(host, info)
                tapName?.let { info.addAction(android.view.accessibility.AccessibilityNodeInfo.AccessibilityAction(
                    android.view.accessibility.AccessibilityNodeInfo.ACTION_CLICK, it)) }
            }
        }
    }

    fun bind(line: MemberLine) {
        dot.show(line.dot?.let { Dots.Person(it) } ?: Dots.None)
        name.showText(line.name)
        text.showText(line.text)
        text.setTextColor(if (line.attention) look.wait else look.soft)
        contentDescription = line.description
    }

    /**
     * What a tap on the row does ([open], called [openName] by TalkBack) and what the three dots open ([menu], called
     * [menuName]); null for nothing. The row keeps 48 dp for the dots and the page's margin beside them.
     */
    fun actions(open: (() -> Unit)?, openName: String?, menu: (() -> Unit)?, menuName: String?) {
        tapName = openName.takeIf { open != null }
        if (open != null) setOnClickListener { open() } else setOnClickListener(null)
        isClickable = open != null
        if (opens != (open != null)) {
            opens = open != null
            background = if (open != null) look.chatRipple(null) else null
        }
        more.visibility = if (menu != null) VISIBLE else GONE
        more.contentDescription = menuName
        more.setOnClickListener(menu?.let { action -> OnClickListener { action() } })
        setPadding(paddingLeft, paddingTop, look.px(if (menu != null) 8f else 20f), paddingBottom)
    }
}

/** A fact of the page: its label in bold and the value below it, with a line above, as on the person page. */
internal class FactRow(context: Context, look: Look, label: Int, valueId: Int = View.NO_ID) : LinearLayout(context) {
    val value: TextView = look.label(15.5f, look.soft).apply {
        if (valueId != View.NO_ID) id = valueId
        setLineSpacing(0f, 1.1f)
        setTextIsSelectable(true)
    }

    init {
        orientation = VERTICAL
        addView(look.chatDivider(context))
        val column = LinearLayout(context).apply {
            orientation = VERTICAL
            setPadding(look.px(20f), look.px(13f), look.px(20f), look.px(13f))
            addView(look.label(17.5f, look.ink, look.semibold).apply { setText(label) })
            addView(value)
        }
        addView(column)
    }
}
