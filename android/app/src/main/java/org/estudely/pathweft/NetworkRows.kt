@file:android.annotation.SuppressLint("ViewConstructor")

package org.estudely.pathweft

import android.content.Context
import android.content.res.ColorStateList
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.drawable.ColorDrawable
import android.graphics.drawable.GradientDrawable
import android.graphics.drawable.RippleDrawable
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.widget.Button
import android.widget.FrameLayout
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.TextView

/** What a tap on the Network screen asks for. */
internal interface NetworkActions {
    fun run(action: Action)
    fun openMap()
    fun openPerson(id: String)
    fun writeTo(id: String, name: String)
    fun addPerson()
    fun showMyCard()
    fun setRelay(on: Boolean)
}

/** One row of the screen. It is built once and bound again only when its [Item] changed. */
internal interface RowView {
    fun accepts(item: Item): Boolean
    fun bind(item: Item)
}

internal enum class ButtonStyle { QUIET, GO, FIX }

internal fun Look.shape(color: Int, radius: Float = 12f) = GradientDrawable().apply { cornerRadius = dp(radius); setColor(color) }

internal fun Look.ripple(content: android.graphics.drawable.Drawable?) =
    RippleDrawable(ColorStateList.valueOf((ink and 0x00FFFFFF) or 0x22000000), content, if (content == null) ColorDrawable(0xFFFFFFFF.toInt()) else null)

internal fun Look.button(context: Context, style: ButtonStyle): Button = Button(context).apply {
    val (fill, ink) = when (style) {
        ButtonStyle.QUIET -> bar to this@button.ink
        ButtonStyle.GO -> live to onLive
        ButtonStyle.FIX -> wait to onWait
    }
    isAllCaps = false
    stateListAnimator = null
    background = ripple(shape(fill))
    setTextColor(ink)
    typeface = semibold
    setTextSize(android.util.TypedValue.COMPLEX_UNIT_SP, 16f)
    minHeight = px(48f)
    minimumHeight = px(48f)
    minWidth = 0
    minimumWidth = 0
    setPadding(px(18f), 0, px(18f), 0)
    gravity = Gravity.CENTER
}

internal fun Look.divider(context: Context) = View(context).apply {
    setBackgroundColor(line)
    layoutParams = LinearLayout.LayoutParams(MATCH_PARENT, 1.coerceAtLeast(px(1f)))
}

private fun TextView.show(value: CharSequence?) {
    if (value.isNullOrEmpty()) { visibility = View.GONE; return }
    if (text.toString() != value.toString()) text = value
    visibility = View.VISIBLE
}

private fun Button.show(label: String?) {
    if (label == null) { visibility = View.GONE; return }
    if (text.toString() != label) text = label
    visibility = View.VISIBLE
}

internal class MapLinkRow(context: Context, look: Look, actions: NetworkActions) : LinearLayout(context), RowView {
    private val label = look.label(16f, look.ink, look.semibold)

    init {
        id = R.id.network_map
        gravity = Gravity.CENTER_VERTICAL
        setPadding(look.px(20f), look.px(6f), look.px(20f), look.px(6f))
        minimumHeight = look.px(48f)
        background = look.ripple(null)
        addView(ImageView(context).apply {
            setImageResource(R.drawable.ic_map)
            setColorFilter(look.live)
            background = look.shape(look.tint)
            val inset = look.px(6f)
            setPadding(inset, inset, inset, inset)
        }, LayoutParams(look.px(36f), look.px(36f)).apply { marginEnd = look.px(12f) })
        addView(label)
        setOnClickListener { actions.openMap() }
    }

    override fun getAccessibilityClassName() = Button::class.java.name
    override fun accepts(item: Item) = item is Item.MapLink
    override fun bind(item: Item) { label.text = (item as Item.MapLink).label }
}

/** Something that waits for the owner: one sentence and one button. */
internal class NeedRow(context: Context, private val look: Look, private val actions: NetworkActions) : LinearLayout(context), RowView {
    private val text = look.label(15.5f, look.ink)
    private val button = look.button(context, ButtonStyle.FIX)
    private var item: Item.Need? = null

    init {
        setPadding(look.px(14f), look.px(8f), look.px(14f), 0)
        val card = LinearLayout(context).apply {
            orientation = VERTICAL
            background = look.shape(look.waitTint)
            setPadding(look.px(16f), look.px(14f), look.px(16f), look.px(14f))
            addView(text)
            addView(button, LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { topMargin = look.px(10f) })
        }
        addView(card, LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        button.setOnClickListener { item?.let { actions.run(it.button.action) } }
    }

    override fun accepts(item: Item) = item is Item.Need
    override fun bind(item: Item) {
        item as Item.Need
        this.item = item
        text.show(item.text)
        button.show(item.button.label)
    }
}

/** A connection: its icon and name, with the people reached through it drawn below. */
internal class ConnectionRow(context: Context, private val look: Look, private val actions: NetworkActions) : LinearLayout(context), RowView {
    private val iconBox = FrameLayout(context)
    private val icon = ImageView(context).apply { importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO }
    private val title = look.label(17.5f, look.ink, look.semibold)
    private val text = look.label(15.5f, look.soft)
    private val head = LinearLayout(context)
    private val button = look.button(context, ButtonStyle.FIX)
    private val paint = Paint(Paint.ANTI_ALIAS_FLAG)
    private var item: Item.Connection? = null

    init {
        orientation = VERTICAL
        setWillNotDraw(false)
        head.gravity = Gravity.CENTER_VERTICAL
        head.minimumHeight = look.px(58f)
        head.setPadding(look.px(14f), look.px(5f), look.px(20f), look.px(5f))
        iconBox.addView(icon, FrameLayout.LayoutParams(look.px(22f), look.px(22f), Gravity.CENTER))
        head.addView(iconBox, LayoutParams(look.px(40f), look.px(40f)))
        val column = LinearLayout(context).apply {
            orientation = VERTICAL
            addView(title)
            addView(text)
        }
        head.addView(column, LayoutParams(0, WRAP_CONTENT, 1f).apply { marginStart = look.px(14f) })
        addView(head, LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        addView(button, LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { setMargins(look.px(68f), look.px(4f), look.px(20f), look.px(8f)) })
        button.setOnClickListener { item?.button?.let { actions.run(it.action) } }
        head.isFocusable = true
    }

    override fun accepts(item: Item) = item is Item.Connection

    override fun bind(item: Item) {
        item as Item.Connection
        this.item = item
        val (background, tint) = when (item.state) {
            Item.Connection.State.LIVE -> look.tint to look.live
            Item.Connection.State.IDLE -> look.bar to look.soft
            Item.Connection.State.BAD -> look.waitTint to look.wait
        }
        head.setOnClickListener(null)
        head.isClickable = false
        if (item.kind == Item.Connection.Kind.INTERNET) head.setOnClickListener { actions.run(Action.INTERNET_SETTINGS) }
        iconBox.background = look.shape(background)
        icon.setImageResource(when {
            item.kind == Item.Connection.Kind.BLUETOOTH && item.button?.action == Action.TURN_ON_BLUETOOTH -> R.drawable.ic_bt_off
            item.kind == Item.Connection.Kind.BLUETOOTH -> R.drawable.ic_bt
            item.kind == Item.Connection.Kind.WIFI -> R.drawable.ic_wifi
            else -> R.drawable.ic_net
        })
        icon.imageTintList = ColorStateList.valueOf(tint)
        title.show(item.title)
        text.show(item.text)
        head.contentDescription = (listOf(item.title) + item.text.split("\n"))
            .map { it.trim().trimEnd('.') }
            .filter { it.isNotEmpty() }
            .joinToString(". ")
        button.show(item.button?.label)
        invalidate()
    }

    /** The trunk of the people below starts at the icon. */
    override fun onDraw(canvas: Canvas) {
        if (item?.hasPeople != true) return
        paint.style = Paint.Style.STROKE
        paint.strokeWidth = look.dp(3f)
        paint.strokeCap = Paint.Cap.ROUND
        paint.color = look.live
        val x = look.dp(BranchView.TRUNK_X)
        canvas.drawLine(x, head.top + iconBox.bottom.toFloat(), x, height.toFloat(), paint)
    }
}

/** One person: the line from their connection, the name, what is known, and the speech bubble. */
internal class PersonRow(context: Context, private val look: Look, private val actions: NetworkActions) : LinearLayout(context), RowView {
    private val branch = BranchView(context, look)
    private val name = look.label(17.5f, look.ink, look.semibold)
    private val text = look.label(15.5f, look.soft)
    private val looking = look.label(15.5f, look.soft)
    private val waiting = look.label(15.5f, look.wait, look.semibold)
    private val chat = ImageView(context)
    private var item: Item.Person? = null

    init {
        gravity = Gravity.CENTER_VERTICAL
        minimumHeight = look.px(60f)
        // No room above or below the row itself: the line of the branch has to run through the whole height.
        setPadding(0, 0, look.px(10f), 0)
        background = look.ripple(null)
        isClickable = true
        isFocusable = true
        setOnClickListener { item?.let { actions.openPerson(it.id) } }
        addView(branch, LayoutParams(WRAP_CONTENT, MATCH_PARENT))
        val column = LinearLayout(context).apply {
            orientation = VERTICAL
            setPadding(0, look.px(9f), 0, look.px(9f))
            addView(name)
            addView(text)
            addView(looking)
            addView(waiting)
        }
        addView(column, LayoutParams(0, WRAP_CONTENT, 1f))
        chat.setImageResource(R.drawable.ic_chat)
        chat.imageTintList = ColorStateList.valueOf(look.soft)
        chat.scaleType = ImageView.ScaleType.CENTER
        chat.background = look.ripple(null)
        chat.setOnClickListener { item?.let { actions.writeTo(it.id, it.name) } }
        addView(chat, LayoutParams(look.px(48f), look.px(48f)))
    }

    override fun accepts(item: Item) = item is Item.Person

    override fun bind(item: Item) {
        item as Item.Person
        this.item = item
        branch.show(item.line)
        name.show(item.name)
        text.show(item.text)
        looking.show(item.looking)
        waiting.show(item.waiting)
        contentDescription = item.description
        chat.contentDescription = item.writeDescription
    }
}

internal class HeadingRow(context: Context, private val look: Look) : LinearLayout(context), RowView {
    private val text = look.label(15.5f, look.ink, look.semibold)

    init {
        orientation = VERTICAL
        addView(look.divider(context))
        text.setPadding(look.px(20f), look.px(14f), look.px(20f), look.px(4f))
        addView(text)
        text.isFocusable = true
    }

    override fun accepts(item: Item) = item is Item.Heading

    override fun bind(item: Item) {
        item as Item.Heading
        setPadding(0, look.px(if (item.key == "lately") 16f else 12f), 0, 0)
        text.show(item.text)
        look.heading(text)
    }
}

internal class NoteRow(context: Context, private val look: Look, private val actions: NetworkActions) : LinearLayout(context), RowView {
    private val text = look.label(15.5f, look.soft)
    private val button = look.button(context, ButtonStyle.QUIET)
    private var item: Item.Note? = null

    init {
        orientation = VERTICAL
        setPadding(look.px(20f), look.px(10f), look.px(20f), 0)
        addView(text)
        addView(button, LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { topMargin = look.px(10f) })
        button.setOnClickListener { item?.button?.let { actions.run(it.action) } }
    }

    override fun accepts(item: Item) = item is Item.Note

    override fun bind(item: Item) {
        item as Item.Note
        this.item = item
        text.show(item.text)
        button.show(item.button?.label)
    }
}

/** A button with an icon in front of its label, the two centred together. */
internal class ActionButton(context: Context, private val look: Look, label: Int, icon: Int) : LinearLayout(context) {
    private val image = ImageView(context)
    private val name = look.label(16f, look.ink, look.semibold)

    init {
        gravity = Gravity.CENTER
        minimumHeight = look.px(48f)
        setPadding(look.px(14f), look.px(4f), look.px(14f), look.px(4f))
        isClickable = true
        isFocusable = true
        image.setImageResource(icon)
        image.importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO
        addView(image, LayoutParams(look.px(20f), look.px(20f)).apply { marginEnd = look.px(9f) })
        name.setText(label)
        name.gravity = Gravity.CENTER
        addView(name, LayoutParams(WRAP_CONTENT, WRAP_CONTENT))
        contentDescription = context.getString(label)
        style(highlighted = false)
    }

    fun style(highlighted: Boolean) {
        val (fill, ink) = if (highlighted) look.live to look.onLive else look.bar to look.ink
        background = look.ripple(look.shape(fill))
        name.setTextColor(ink)
        image.imageTintList = ColorStateList.valueOf(ink)
    }

    override fun onInitializeAccessibilityNodeInfo(info: android.view.accessibility.AccessibilityNodeInfo) {
        super.onInitializeAccessibilityNodeInfo(info)
        info.className = "android.widget.Button"
    }
}

/** "Add a person" and "My card". With nobody added yet the first one is highlighted. */
internal class ActionsRow(context: Context, private val look: Look, private val actions: NetworkActions) : LinearLayout(context), RowView {
    private val add = ActionButton(context, look, R.string.network_add_person, R.drawable.ic_plus)
    private val card = ActionButton(context, look, R.string.network_my_card, R.drawable.ic_card)
    private var highlighted: Boolean? = null

    init {
        setPadding(look.px(20f), look.px(12f), look.px(20f), 0)
        addView(add, LayoutParams(0, WRAP_CONTENT, 1f).apply { marginEnd = look.px(5f) })
        addView(card, LayoutParams(0, WRAP_CONTENT, 1f).apply { marginStart = look.px(5f) })
        add.id = R.id.network_add_person
        card.id = R.id.network_my_card
        add.setOnClickListener { actions.addPerson() }
        card.setOnClickListener { actions.showMyCard() }
    }

    override fun accepts(item: Item) = item is Item.Actions

    override fun bind(item: Item) {
        item as Item.Actions
        if (highlighted == item.highlightFirst) return
        highlighted = item.highlightFirst
        add.style(item.highlightFirst)
    }
}

internal class RelayRow(context: Context, private val look: Look, private val actions: NetworkActions) : LinearLayout(context), RowView {
    private val title = look.label(17.5f, look.ink, look.semibold)
    private val text = look.label(15.5f, look.soft)
    val switch = PillSwitch(context, look)

    init {
        orientation = VERTICAL
        addView(look.divider(context))
        val row = LinearLayout(context).apply {
            gravity = Gravity.CENTER_VERTICAL
            setPadding(look.px(20f), look.px(10f), look.px(20f), look.px(6f))
        }
        val column = LinearLayout(context).apply { orientation = VERTICAL; addView(title); addView(text) }
        row.addView(column, LayoutParams(0, WRAP_CONTENT, 1f).apply { marginEnd = look.px(18f) })
        row.addView(switch)
        addView(row)
        switch.id = R.id.network_relay
        switch.onToggle = { actions.setRelay(it) }
    }

    override fun accepts(item: Item) = item is Item.Relay

    override fun bind(item: Item) {
        item as Item.Relay
        setPadding(0, look.px(16f), 0, 0)
        title.show(item.title)
        text.show(item.text)
        switch.checked = item.on
        switch.contentDescription = item.title + ". " + item.text
    }
}

internal class LogRow(context: Context, private val look: Look) : LinearLayout(context), RowView {
    private val time = look.label(14.5f, look.soft)
    private val text = look.label(14.5f, look.ink)

    init {
        setPadding(look.px(20f), look.px(3f), look.px(20f), 0)
        time.setPadding(0, 0, look.px(8f), 0)
        addView(time, LayoutParams(WRAP_CONTENT, WRAP_CONTENT))
        addView(text, LayoutParams(0, WRAP_CONTENT, 1f))
        isFocusable = true
    }

    override fun accepts(item: Item) = item is Item.Log

    override fun bind(item: Item) {
        item as Item.Log
        time.minWidth = Math.ceil(time.paint.measureText(item.timeWidth).toDouble()).toInt() + time.paddingEnd
        time.show(item.time)
        text.show(item.text)
        contentDescription = item.time + ", " + item.text
    }
}

/** The four places. The Network screen is the one that is shown; the others open the screens that exist today. */
/** The four places at the bottom. [here] is the place that is shown; [open] goes to another one (see [Places]). */
internal class NavBar(context: Context, private val look: Look, here: Place, private val open: (Place) -> Unit) : LinearLayout(context) {
    enum class Place { NETWORK, CHATS, APPS, SETTINGS }

    private class NavButton(context: Context, private val look: Look, val place: Place, label: Int, icon: Int) : FrameLayout(context) {
        private val image = ImageView(context)
        private val name = look.label(13f, look.soft, look.medium)
        val badge = look.label(12f, look.onLive, look.bold)
        init {
            isClickable = true
            isFocusable = true
            background = look.ripple(null)
            minimumHeight = look.px(58f)
            val column = LinearLayout(context).apply { orientation = VERTICAL; gravity = Gravity.CENTER_HORIZONTAL }
            image.setImageResource(icon)
            image.importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO
            column.addView(image, LinearLayout.LayoutParams(look.px(24f), look.px(24f)))
            name.setText(label)
            name.gravity = Gravity.CENTER
            // With the largest text the labels shrink together until all four fit (see NavBar.onMeasure), rather than
            // break in the middle of a word.
            name.maxLines = 1
            column.addView(name, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = look.px(3f) })
            addView(column, LayoutParams(MATCH_PARENT, MATCH_PARENT, Gravity.CENTER))
            badge.gravity = Gravity.CENTER
            badge.minWidth = look.px(23f)
            badge.minHeight = look.px(23f)
            badge.setPadding(look.px(7f), 0, look.px(7f), 0)
            badge.visibility = GONE
            addView(badge, LayoutParams(WRAP_CONTENT, WRAP_CONTENT))
            setHere(false)
        }

        private val normalPx = name.textSize
        private val smallestPx = android.util.TypedValue.applyDimension(android.util.TypedValue.COMPLEX_UNIT_SP, 8f, resources.displayMetrics)

        /** The largest size, at most the normal one, at which this label fits the width of the button. */
        fun fittingSize(): Float {
            val room = measuredWidth - paddingLeft - paddingRight
            if (room <= 0) return normalPx
            val paint = android.text.TextPaint(name.paint)
            var size = normalPx
            while (size > smallestPx) {
                paint.textSize = size
                if (paint.measureText(name.text.toString()) <= room) return size
                size -= look.dp(0.5f)
            }
            return smallestPx
        }

        /** True when the size changed. */
        fun labelSize(px: Float): Boolean {
            if (name.textSize == px) return false
            name.setTextSize(android.util.TypedValue.COMPLEX_UNIT_PX, px)
            return true
        }

        fun setHere(here: Boolean) {
            val color = if (here) look.live else look.soft
            image.imageTintList = ColorStateList.valueOf(color)
            name.setTextColor(color)
            name.typeface = if (here) look.bold else look.medium
            isSelected = here
        }

        fun setBadge(count: Int, ask: Boolean) {
            val text = if (count > 99) "99+" else count.toString()
            badge.visibility = if (count > 0) VISIBLE else GONE
            if (badge.text.toString() != text) badge.text = text
            badge.setTextColor(if (ask) look.onWait else look.onLive)
            badge.background = GradientDrawable().apply {
                cornerRadius = look.dp(12f)
                setColor(if (ask) look.wait else look.live)
                setStroke(look.px(2f), look.bar)
            }
        }

        // The badge sits 10 dp right of the middle, at the top.
        override fun onLayout(changed: Boolean, left: Int, top: Int, right: Int, bottom: Int) {
            super.onLayout(changed, left, top, right, bottom)
            if (badge.visibility == GONE) return
            val x = (right - left) / 2 + look.px(10f) - look.px(2f)
            val y = look.px(1f) - look.px(2f)
            badge.layout(x, y, x + badge.measuredWidth, y + badge.measuredHeight)
        }
    }

    private val buttons = listOf(
        NavButton(context, look, Place.NETWORK, R.string.network_nav_network, R.drawable.ic_net),
        NavButton(context, look, Place.CHATS, R.string.network_nav_chats, R.drawable.ic_chat),
        NavButton(context, look, Place.APPS, R.string.network_nav_apps, R.drawable.ic_apps),
        NavButton(context, look, Place.SETTINGS, R.string.network_nav_settings, R.drawable.ic_settings),
    )
    private val ids = mapOf(Place.NETWORK to R.id.nav_network, Place.CHATS to R.id.nav_chats, Place.APPS to R.id.nav_apps, Place.SETTINGS to R.id.nav_settings)
    private var shown: List<Any>? = null

    init {
        setBackgroundColor(look.bar)
        setPadding(look.px(6f), look.px(6f), look.px(6f), look.px(6f))
        for (button in buttons) {
            button.id = ids.getValue(button.place)
            button.setOnClickListener { open(button.place) }
            addView(button, LayoutParams(0, WRAP_CONTENT, 1f))
        }
        buttons.first { it.place == here }.setHere(true)
    }

    /** Extra room at the bottom for the system's own navigation bar. */
    fun setBottomInset(inset: Int) = setPadding(paddingLeft, paddingTop, paddingRight, look.px(6f) + inset)

    // The four labels share one size: the largest, at most the normal one, at which every label fits its button.
    override fun onMeasure(widthMeasureSpec: Int, heightMeasureSpec: Int) {
        super.onMeasure(widthMeasureSpec, heightMeasureSpec)
        val size = buttons.minOf { it.fittingSize() }
        var changed = false
        for (button in buttons) changed = button.labelSize(size) || changed
        if (changed) super.onMeasure(widthMeasureSpec, heightMeasureSpec)
    }

    fun show(chats: Int, apps: Int, chatsDescription: String, appsDescription: String) {
        val now = listOf(chats, apps, chatsDescription, appsDescription)
        if (now == shown) return
        shown = now
        buttons[1].setBadge(chats, ask = false)
        buttons[2].setBadge(apps, ask = true)
        buttons[1].contentDescription = chatsDescription
        buttons[2].contentDescription = appsDescription
    }
}

/** Keeps the rows in order and touches a row only when its content changed, so that nothing flickers or loses focus. */
internal class RowList(private val container: ViewGroup, private val look: Look, private val actions: NetworkActions) {
    private val rows = LinkedHashMap<String, Pair<View, Item>>()

    private fun create(item: Item): View = when (item) {
        is Item.Need -> NeedRow(container.context, look, actions)
        is Item.Connection -> ConnectionRow(container.context, look, actions)
        is Item.Person -> PersonRow(container.context, look, actions)
        is Item.Heading -> HeadingRow(container.context, look)
        is Item.Note -> NoteRow(container.context, look, actions)
        is Item.MapLink -> MapLinkRow(container.context, look, actions)
        is Item.Actions -> ActionsRow(container.context, look, actions)
        is Item.Relay -> RelayRow(container.context, look, actions)
        is Item.Log -> LogRow(container.context, look)
    }

    fun show(items: List<Item>) {
        val keep = items.map { it.key }.toSet()
        for (key in rows.keys.toList()) if (key !in keep) container.removeView(rows.remove(key)!!.first)
        items.forEachIndexed { index, item ->
            var entry = rows[item.key]
            if (entry != null && !(entry.first as RowView).accepts(item)) {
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
            if (entry?.second != item) (view as RowView).bind(item)
            rows[item.key] = view to item
        }
    }
}
