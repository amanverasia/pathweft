package org.estudely.pathweft

import android.app.Activity
import android.bluetooth.BluetoothManager
import android.content.Intent
import android.graphics.drawable.GradientDrawable
import android.graphics.drawable.InsetDrawable
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import android.text.SpannableStringBuilder
import android.text.Spanned
import android.text.TextUtils
import android.text.format.DateFormat
import android.text.style.ForegroundColorSpan
import android.view.MotionEvent
import android.view.Gravity
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.widget.*
import org.json.JSONObject
import java.time.ZoneId
import java.util.Locale
import java.util.concurrent.RejectedExecutionException

class NetworkMapActivity : Activity() {
    private val look by lazy { Look(this) }
    private val start = StartFlow(this) {}
    private val texts by lazy { MapResourceTexts(resources) }
    private val network by lazy { ResourceTexts(resources) }
    private val handler = Handler(Looper.getMainLooper())
    private var generation = 0
    private var loading = false
    private var reply: NetworkReply? = null
    private var contacts: List<Contact>? = null
    private var shown: NetworkMapScreen? = null
    private var selected: MapNode? = null
    private var showList = false
    private var viewportMoved = false
    /** A card to open again once its person is in an answer: after a rotation, or after coming back to this screen. */
    private var pending: Pair<String, List<String>>? = null
    private var renderedList: List<MapListRow>? = null
    private lateinit var map: NetworkMapView
    private lateinit var listScroll: ScrollView
    private lateinit var listColumn: LinearLayout
    private lateinit var subtitle: TextView
    private lateinit var add: LinearLayout
    private lateinit var tray: LinearLayout
    /** Over the bottom of the screen: the line about the latest message, and the tray below it. */
    private lateinit var bottom: LinearLayout
    private lateinit var latest: LinearLayout
    private lateinit var latestText: TextView
    private var latestShown: String? = null
    /** An answer has come since the screen was opened. */
    private var answered = false
    private lateinit var toggle: Button
    private lateinit var modeButton: Button
    private lateinit var recenterButton: Button
    private lateinit var chips: LinearLayout
    private lateinit var card: ScrollView

    private fun column() = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
    private fun button(label: String, style: ButtonStyle = ButtonStyle.QUIET, action: () -> Unit) =
        look.button(this, style).apply {
            text = label
            setOnClickListener { action() }
        }

    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        NodeController.initialize(this)
        showList = state?.getBoolean("map_list") ?: run {
            val talkBack = getSystemService(android.view.accessibility.AccessibilityManager::class.java)
                ?.isTouchExplorationEnabled == true
            NetworkMapModel.startsWithList(talkBack, resources.configuration.fontScale, resources.configuration.screenHeightDp)
        }
        pending = state?.getString("map_selected")?.let { it to state.getStringArrayList("map_members").orEmpty() }
        val root = FrameLayout(this).apply {
            id = R.id.network_map_screen
            setBackgroundColor(look.ground)
        }
        val body = column()
        root.addView(body, MATCH_PARENT, MATCH_PARENT)
        val bar = LinearLayout(this).apply {
            gravity = Gravity.CENTER_VERTICAL
            setBackgroundColor(look.bar)
            setPadding(0, look.px(8f), look.px(12f), look.px(8f))
        }
        bar.addView(ImageButton(this).apply {
            setImageResource(R.drawable.ic_person_back)
            setColorFilter(look.ink)
            background = look.ripple(null)
            contentDescription = getString(R.string.person_back)
            setOnClickListener { finish() }
        }, look.px(56f), look.px(52f))
        subtitle = look.label(14f, look.soft).apply {
            maxLines = 2
            ellipsize = TextUtils.TruncateAt.END
        }
        bar.addView(column().apply {
            addView(look.label(23f, look.ink, look.bold).apply {
                text = texts.text(MapMsg.TITLE)
                look.heading(this)
            })
            addView(subtitle)
        }, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f))
        recenterButton = button(texts.text(MapMsg.RECENTER)) { map.recenter() }.apply {
            id = R.id.network_map_recenter
            visibility = View.GONE
            background = look.ripple(look.shape(look.tint))
            setTextColor(look.live)
            setPadding(look.px(14f), 0, look.px(14f), 0)
        }
        modeButton = button("") { showList = !showList; applyMode() }.apply {
            id = R.id.network_map_mode
            background = look.ripple(look.shape(look.tint))
            setTextColor(look.live)
            setPadding(look.px(12f), 0, look.px(14f), 0)
            compoundDrawablePadding = look.px(6f)
        }
        bar.addView(modeButton, LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { marginStart = look.px(8f) })
        body.addView(bar, MATCH_PARENT, WRAP_CONTENT)
        body.addView(look.divider(this))
        map = NetworkMapView(this, look).apply {
            onSelect = { node -> pending = null; inspect(node) }
            onViewportChanged = { moved ->
                viewportMoved = moved
                recenterButton.visibility = if (moved && !showList) View.VISIBLE else View.GONE
            }
        }
        body.addView(map, LinearLayout.LayoutParams(MATCH_PARENT, 0, 1f))
        listColumn = column().apply { setPadding(look.px(16f), look.px(10f), look.px(16f), look.px(20f)) }
        listScroll = ScrollView(this).apply {
            id = R.id.network_map_list
            visibility = View.GONE
            addView(listColumn)
        }
        body.addView(listScroll, LinearLayout.LayoutParams(MATCH_PARENT, 0, 1f))
        add = column().apply {
            gravity = Gravity.CENTER
            visibility = View.GONE
            setPadding(look.px(20f), look.px(12f), look.px(20f), look.px(16f))
            addView(button(network.text(Msg.ADD_PERSON), ButtonStyle.GO) { startActivity(Intent(this@NetworkMapActivity, AddPersonActivity::class.java)) })
        }
        body.addView(add)
        tray = column().apply {
            id = R.id.network_map_tray
            setBackgroundColor(look.bar)
            visibility = View.GONE
            addView(look.divider(this@NetworkMapActivity))
        }
        val scroll = HorizontalScrollView(this).apply { visibility = View.GONE }
        chips = LinearLayout(this).apply { setPadding(look.px(14f), look.px(4f), look.px(14f), look.px(12f)) }
        scroll.addView(chips)
        toggle = button("") {
            val open = scroll.visibility != View.VISIBLE
            scroll.visibility = if (open) View.VISIBLE else View.GONE
            trayChevron(open)
        }.apply {
            id = R.id.network_map_tray_toggle
            gravity = Gravity.CENTER_VERTICAL or Gravity.START
            setPadding(look.px(20f), 0, look.px(20f), 0)
            compoundDrawablePadding = look.px(6f)
        }
        trayChevron(false)
        tray.addView(toggle, MATCH_PARENT, WRAP_CONTENT)
        tray.addView(scroll)
        // The tray bar lies over the bottom of the map (the card lies over the tray when open),
        // so the map keeps the full height of the screen.
        latestText = look.label(14f, look.ink).apply {
            id = R.id.network_map_latest
            maxLines = 4
            ellipsize = TextUtils.TruncateAt.END
            setPadding(look.px(20f), look.px(8f), look.px(20f), look.px(8f))
        }
        latest = column().apply {
            setBackgroundColor(look.bar)
            visibility = View.GONE
            addView(look.divider(this@NetworkMapActivity))
            addView(latestText, MATCH_PARENT, WRAP_CONTENT)
        }
        // Whoever stands under the line is not opened by a tap on its words.
        bottom = object : LinearLayout(this) {
            override fun onTouchEvent(event: MotionEvent) = true
        }.apply {
            id = R.id.network_map_bottom
            orientation = LinearLayout.VERTICAL
            addView(latest, MATCH_PARENT, WRAP_CONTENT)
            addView(tray, MATCH_PARENT, WRAP_CONTENT)
        }
        root.addView(bottom, FrameLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT, Gravity.BOTTOM))
        root.addView(recenterButton, FrameLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT, Gravity.BOTTOM or Gravity.END).apply {
            marginEnd = look.px(12f)
            bottomMargin = look.px(12f)
        })
        bottom.addOnLayoutChangeListener { _, _, _, _, _, _, _, _, _ -> updateRecenter() }
        card = object : ScrollView(this) {
            override fun onMeasure(widthMeasureSpec: Int, heightMeasureSpec: Int) {
                super.onMeasure(widthMeasureSpec, MeasureSpec.makeMeasureSpec(
                    MeasureSpec.getSize(heightMeasureSpec) * 2 / 3, MeasureSpec.AT_MOST))
            }
        }.apply {
            id = R.id.network_map_card
            visibility = View.GONE
            setBackgroundColor(look.bar)
            elevation = look.dp(10f)
        }
        root.addView(card, FrameLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT, Gravity.BOTTOM))
        setScreen(root)
        applyMode()
    }

    /** "Center map" stands just above the tray, whatever its height, and the map and the list bring people above it. */
    private fun updateRecenter() {
        val params = recenterButton.layoutParams as FrameLayout.LayoutParams
        val height = bottom.height
        map.trayDp = height / look.density
        val below = look.px(20f) + height
        if (listColumn.paddingBottom != below) listColumn.post {
            listColumn.setPadding(look.px(16f), look.px(10f), look.px(16f), below)
        }
        val margin = look.px(12f) + height
        if (params.bottomMargin == margin) return
        params.bottomMargin = margin
        recenterButton.post { recenterButton.layoutParams = params }
    }

    private fun trayChevron(open: Boolean) {
        if (!::toggle.isInitialized) return
        val icon = getDrawable(if (open) R.drawable.ic_map_tray_down else R.drawable.ic_map_tray_up)?.mutate()
        icon?.setTint(look.soft)
        icon?.setBounds(0, 0, look.px(18f), look.px(18f))
        toggle.setCompoundDrawablesRelative(null, null, icon, null)
    }

    override fun onSaveInstanceState(outState: Bundle) {
        super.onSaveInstanceState(outState)
        outState.putBoolean("map_list", showList)
        (selected?.let(::keep) ?: pending)?.let { (id, members) ->
            outState.putString("map_selected", id)
            outState.putStringArrayList("map_members", ArrayList(members))
        }
    }

    private fun applyMode() {
        if (!::modeButton.isInitialized) return
        map.visibility = if (showList) View.GONE else View.VISIBLE
        listScroll.visibility = if (showList) View.VISIBLE else View.GONE
        recenterButton.visibility = if (!showList && viewportMoved) View.VISIBLE else View.GONE
        val label = texts.text(if (showList) MapMsg.PICTURE else MapMsg.LIST)
        val iconRes = if (showList) R.drawable.ic_map else R.drawable.ic_map_list
        modeButton.text = label
        val icon = getDrawable(iconRes)?.mutate()
        icon?.setTint(look.live)
        icon?.setBounds(0, 0, look.px(18f), look.px(18f))
        modeButton.setCompoundDrawablesRelative(icon, null, null, null)
        if (::tray.isInitialized && !showList) {
            tray.visibility = if (shown?.tray.isNullOrEmpty()) View.GONE else View.VISIBLE
        } else if (::tray.isInitialized) {
            tray.visibility = View.GONE
        }
        if (showList) shown?.let { renderList(it) } else if (selected != null) showMarked()
    }

    private fun avatar(letter: String, kind: MapListKind, section: MapListSection): TextView {
        val fill: Int
        val strokeColor: Int?
        val textColor: Int
        when {
            kind == MapListKind.TRAY -> { fill = look.tint; strokeColor = null; textColor = look.ink }
            section == MapListSection.INTERNET -> { fill = 0; strokeColor = look.sky; textColor = look.sky }
            else -> { fill = look.live; strokeColor = null; textColor = look.onLive }
        }
        return look.label(17f, textColor, look.semibold).apply {
            gravity = Gravity.CENTER
            minWidth = look.px(40f)
            minHeight = look.px(40f)
            text = letter
            background = GradientDrawable().apply {
                shape = GradientDrawable.OVAL
                setColor(fill)
                strokeColor?.let { setStroke(look.px(2f), it, look.dp(5f), look.dp(4f)) }
            }
        }
    }

    private class RowViews(val root: View, val title: TextView?, val linesColumn: LinearLayout?)

    private val listRowViews = mutableMapOf<String, RowViews>()

    private fun createRowViews(row: MapListRow): RowViews = when (row.kind) {
        MapListKind.HEADING -> {
            val color = when (row.section) {
                MapListSection.NEAR -> look.live
                MapListSection.INTERNET -> look.sky
                else -> look.soft
            }
            val label = look.label(15f, color, look.semibold).apply {
                look.heading(this)
                setPadding(0, look.px(14f), 0, look.px(8f))
            }
            RowViews(label, label, null)
        }
        MapListKind.TEXT -> {
            val holder = column()
            val titleView = look.label(17f, look.ink, look.semibold).apply {
                look.heading(this)
                setPadding(0, look.px(14f), 0, look.px(4f))
            }
            holder.addView(titleView)
            val lines = column()
            holder.addView(lines)
            RowViews(holder, titleView, lines)
        }
        MapListKind.UNKNOWN -> {
            val label = look.label(14f, look.soft).apply {
                setPadding(look.px(56f), look.px(8f), 0, look.px(8f))
            }
            RowViews(label, label, null)
        }
        else -> {
            val holder = LinearLayout(this).apply {
                gravity = Gravity.CENTER_VERTICAL
                background = look.ripple(null)
                setPadding(0, look.px(8f), look.px(8f), look.px(8f))
                isFocusable = true
            }
            val textsColumn = column()
            val titleView = look.label(17f, look.ink, look.medium)
            textsColumn.addView(titleView)
            val lines = column()
            textsColumn.addView(lines)
            holder.addView(textsColumn, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f))
            RowViews(holder, titleView, lines)
        }
    }

    private fun updateRowViews(views: RowViews, row: MapListRow) {
        views.title?.text = row.title
        views.title?.visibility = if (row.kind == MapListKind.TEXT && row.title.isBlank()) View.GONE else View.VISIBLE
        val lines = views.linesColumn
        if (lines != null) {
            val holder = views.root as? LinearLayout
            when (row.kind) {
                MapListKind.PERSON -> {
                    val node = row.node ?: return
                    views.root.contentDescription = node.description
                    views.root.setOnClickListener { pending = null; inspect(node) }
                    var avatar = holder?.getChildAt(0) as? TextView
                    if (avatar?.tag != "avatar") {
                        avatar = avatar(mapInitial(node.name), row.kind, row.section)
                        if (node.id == "me") {
                            avatar.background = look.shape(look.tint, 20f)
                            avatar.foreground = getDrawable(R.drawable.ic_map_phone)?.mutate()?.apply { setTint(look.live) }
                                ?.let { InsetDrawable(it, look.px(10f)) }
                        }
                        avatar.tag = "avatar"
                        holder?.addView(avatar, 0, LinearLayout.LayoutParams(look.px(40f), look.px(40f)).apply { marginEnd = look.px(16f) })
                    }
                    avatar?.text = if (node.id == "me") "" else mapInitial(node.name)
                }
                MapListKind.TRAY -> {
                    val person = row.trayPerson ?: return
                    views.root.contentDescription = person.description
                    views.root.setOnClickListener { pending = null; page(person.id, person.name) }
                    var avatar = holder?.getChildAt(0) as? TextView
                    if (avatar?.tag != "avatar") {
                        avatar = avatar(mapInitial(person.name), row.kind, row.section)
                        avatar.tag = "avatar"
                        holder?.addView(avatar, 0, LinearLayout.LayoutParams(look.px(40f), look.px(40f)).apply { marginEnd = look.px(16f) })
                    }
                    avatar?.text = mapInitial(person.name)
                }
                else -> Unit
            }
            while (lines.childCount > row.lines.size) lines.removeViewAt(lines.childCount - 1)
            while (lines.childCount < row.lines.size) {
                lines.addView(look.label(14f, look.soft).apply { setPadding(0, look.px(2f), 0, look.px(2f)) })
            }
            for (i in row.lines.indices) (lines.getChildAt(i) as TextView).text = row.lines[i]
        }
    }

    private fun renderList(screen: NetworkMapScreen) {
        if (renderedList == screen.list) return
        renderedList = screen.list
        val keys = screen.list.map { it.key }
        for (gone in listRowViews.keys - keys.toSet()) listColumn.removeView(listRowViews.remove(gone)!!.root)
        // A row that is in its place is never taken out, or TalkBack would lose its place in the list.
        screen.list.forEachIndexed { index, row ->
            val views = listRowViews.getOrPut(keys[index]) { createRowViews(row) }
            updateRowViews(views, row)
            if (listColumn.getChildAt(index) !== views.root) {
                listColumn.removeView(views.root)
                listColumn.addView(views.root, index)
            }
        }
    }

    private fun keep(node: MapNode) = node.id to node.members.map { it.id }

    private fun page(id: String, name: String) = startActivity(Intent(this, PersonActivity::class.java)
        .putExtra(PersonActivity.EXTRA_CONTACT, id).putExtra(PersonActivity.EXTRA_NAME, name))

    private fun inspect(node: MapNode?) {
        if (selected == node) return
        val before = selected
        selected = node
        map.mark(node?.id)
        card.removeAllViews()
        if (node == null) {
            card.visibility = View.GONE
            return
        }
        val wrapper = column().apply { addView(look.divider(this@NetworkMapActivity)) }
        val content = column().apply { setPadding(look.px(20f), look.px(12f), look.px(20f), look.px(16f)) }
        content.addView(LinearLayout(this).apply {
            gravity = Gravity.CENTER_VERTICAL
            addView(look.label(21f, look.ink, look.bold).apply { text = node.name; look.heading(this) },
                LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f))
            addView(button(texts.text(MapMsg.CLOSE)) { pending = null; inspect(null) })
        })
        var detail = node.detail
        if (node.contact != null) {
            val parent = node.parent?.let { id -> shown?.graph?.nodes?.find { it.id == id } }
            content.addView(MapChainView(this, look, node, parent), LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply {
                topMargin = look.px(8f)
                bottomMargin = look.px(8f)
            })
            // How the person is reached, first and stronger; by internet the whole text is about that.
            if (node.place != MapPlace.INTERNET) {
                content.addView(look.label(16f, look.ink, look.semibold).apply { text = detail.substringBefore("\n") })
                detail = detail.substringAfter("\n", "")
            }
        }
        content.addView(look.label(16f, look.soft).apply {
            text = detail
            visibility = if (detail.isEmpty()) View.GONE else View.VISIBLE
            setPadding(0, look.px(4f), 0, 0)
        })
        node.contact?.let { id ->
            content.addView(LinearLayout(this).apply {
                setPadding(0, look.px(12f), 0, 0)
                addView(button(texts.text(MapMsg.WRITE), ButtonStyle.GO) {
                    startActivity(Intent(this@NetworkMapActivity, GroupChatActivity::class.java)
                        .putExtra(GroupChatActivity.EXTRA_CONTACT, id).putExtra("name", node.name))
                })
                addView(button(texts.text(MapMsg.PAGE)) { page(id, node.name) }.apply {
                    background = look.ripple(look.shape(look.tint))
                    setTextColor(look.live)
                }, LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { marginStart = look.px(10f) })
            })
        }
        node.members.forEach { member ->
            content.addView(button(member.name) { inspect(member) }.apply {
                background = look.ripple(look.shape(look.ground))
                gravity = Gravity.CENTER_VERTICAL or Gravity.START
            }, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = look.px(6f) })
        }
        wrapper.addView(content)
        card.addView(wrapper)
        card.visibility = View.VISIBLE
        // A card that only got newer words stays where it is, and so does the picture.
        if (before?.id == node.id) return
        card.scrollTo(0, 0)
        showMarked()
        if (before == null) {
            card.translationY = look.dp(140f)
            card.animate().translationY(0f).setDuration(250).start()
        }
    }

    /** Moves the picture so that the person of the open card stands above the card. */
    private fun showMarked() {
        card.post {
            val node = selected ?: return@post
            if (!showList) map.ensureVisible(node.id, (card.top - (map.parent as View).top - map.top) / look.density)
        }
    }

    /** Only what the map's sentence about looking nearby needs. */
    private fun bluetoothInput() = BluetoothInput(
        adapter = if (getSystemService(BluetoothManager::class.java)?.adapter?.isEnabled == true)
            BluetoothInput.Adapter.ON else BluetoothInput.Adapter.OFF,
        missingPermission = start.missingBluetoothPermissions(central = false).isNotEmpty(),
        listening = NodeController.snapshot.optJSONObject("bluetooth")?.optBoolean("listening") == true,
    )

    /** The dots and the line about the latest message. Called again with the same answer it changes nothing. */
    private fun showMoves(screen: NetworkMapScreen) {
        val now = System.currentTimeMillis()
        val moves = (if (BuildConfig.DEBUG) pictureMoves else null) ?: reply?.moves.orEmpty()
        val animations = Settings.Global.getFloat(contentResolver, Settings.Global.ANIMATOR_DURATION_SCALE, 1f) != 0f
        val names = contacts.orEmpty().associate { it.id to it.name } + screen.graph.nodes.flatMap { it.members + it }
            .filter { it.contact != null }.associate { it.id to it.name }
        val update = NetworkMoves.shared.update(moves, now, animations && !showList, { names[it].orEmpty() }, MoveResourceTexts(resources))
        map.run(update.dots)
        if (BuildConfig.DEBUG) pictureDot?.let { part -> moves.firstOrNull()?.let { map.hold(it, part) } }

        val move = update.latest
        val words = update.text
        // What happened while this screen was away is there to read, but not said aloud.
        val say = move != null && update.isNew && (answered || MoveTracker.isFresh(move, now))
        if (reply != null || moves.isNotEmpty()) answered = true
        if (move == null || words == null || screen.addPerson) {
            latest.visibility = View.GONE
            latestShown = null
            return
        }
        val time = NetworkModel.Clock(NetworkTimes(ZoneId.systemDefault(), Locale.getDefault(), DateFormat.is24HourFormat(this)),
            now, network).short(move.atMs)
        val line = "$time  $words"
        latest.visibility = View.VISIBLE
        // Not a live region: that would also be said again for a new name, or when the list opens.
        if (say) @Suppress("DEPRECATION") latestText.announceForAccessibility(line)
        if (line == latestShown) return
        latestShown = line
        latestText.text = SpannableStringBuilder(line).apply {
            setSpan(ForegroundColorSpan(look.soft), 0, time.length, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
        }
    }

    private fun show() {
        val saved = try { JSONObject(NodeController.settings()).optBoolean("relay", true) } catch (_: Exception) { true }
        val running = NodeController.running
        val screen = (if (BuildConfig.DEBUG) pictureScreen else null) ?: NetworkMapModel.build(NetworkInput(running = running, reply = reply,
            internet = NodeController.internet,
            internetText = internetLabel(NodeController.internet),
            bluetooth = bluetoothInput(),
            lan = if (running) LanInput.parse(NodeController.snapshot) else LanInput(),
            wifiAware = if (running) WifiAwareInput.parse(NodeController.snapshot) else WifiAwareInput(),
            wifiDirect = if (running) WifiDirectInput.parse(NodeController.snapshot) else WifiDirectInput(),
            contacts = contacts, relayOn = saved, nowMs = System.currentTimeMillis(),
            times = NetworkTimes(ZoneId.systemDefault(), Locale.getDefault(), DateFormat.is24HourFormat(this))), texts, network)
        showScreen(screen)
        // After the picture, so that a dot runs on the lines of the same answer.
        showMoves(screen)
    }

    private fun showScreen(screen: NetworkMapScreen) {
        if (shown == screen) {
            restoreCard(screen)
            return
        }
        subtitle.text = screen.status
        add.visibility = if (screen.addPerson) View.VISIBLE else View.GONE
        map.show(screen.graph)
        if (screen.tray != shown?.tray) {
            toggle.text = texts.text(MapMsg.TRAY, screen.tray.size)
            chips.removeAllViews()
            for (person in screen.tray) {
                val status = listOfNotNull(person.looking, person.text, person.waiting).joinToString(" · ")
                val chip = button(listOf(person.name, status).joinToString("\n")) { page(person.id, person.name) }.apply {
                    background = look.ripple(look.shape(look.ground))
                    setPadding(look.px(14f), look.px(6f), look.px(14f), look.px(6f))
                }
                chips.addView(chip, LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { marginEnd = look.px(8f) })
            }
        }
        tray.visibility = if (!showList && screen.tray.isNotEmpty()) View.VISIBLE else View.GONE
        if (showList) renderList(screen)
        shown = screen
        selected?.let { old ->
            val (id, members) = keep(old)
            val now = NetworkMapModel.find(screen.graph, id, members)
            // Before the first answer nobody is on the map; the card comes back with them.
            if (now == null && reply == null && NodeController.running) pending = keep(old)
            inspect(now)
        }
        restoreCard(screen)
    }

    private fun restoreCard(screen: NetworkMapScreen) {
        val (id, members) = pending ?: return
        NetworkMapModel.find(screen.graph, id, members)?.let { inspect(it) }
        // Done after the first full answer, found or not; any tap ends it sooner.
        if (reply != null && contacts != null) pending = null
    }

    private val poll = object : Runnable {
        override fun run() {
            NodeController.poll()
            handler.postDelayed(this, 2_000L)
            if (loading) return
            val seq = generation
            loading = true
            if (!NodeController.running) reply = null
            show()
            fun finishRead(people: List<Contact>?) = runOnUiThread {
                if (generation != seq) return@runOnUiThread
                if (people != null) {
                    contacts = people
                    // A failed refresh must not keep a forgotten or newly blocked contact on screen.
                    val allowed = people.map { it.id }.toSet()
                    reply = reply?.let { old -> old.copy(people = old.people.filter { it.id in allowed },
                        moves = old.moves.filter { it.contact in allowed }) }
                }
                if (!NodeController.running) {
                    loading = false
                    reply = null
                    show()
                } else NodeController.loadNetwork { answer ->
                    runOnUiThread {
                        if (seq == generation) {
                            loading = false
                            if (answer != null && NodeController.running) reply = NetworkReply.parse(answer)
                            show()
                        }
                    }
                }
            }
            try {
                GroupsScreen.loadPinned(this@NetworkMapActivity) { pinned ->
                    if (pinned == null) return@loadPinned finishRead(null)
                    try {
                        NodeController.submit("contact_blocks") { blocks ->
                            if (!blocks.optBoolean("ok")) return@submit finishRead(null)
                            val blocked = ContactBlocks.parseBlockedIds(blocks)
                            finishRead(pinned.ids.filter { it !in blocked }.map { Contact(it, pinned.names[it]) })
                        }
                    } catch (_: RejectedExecutionException) { finishRead(null) }
                }
            } catch (_: RejectedExecutionException) { finishRead(null) }
        }
    }

    override fun onResume() {
        super.onResume()
        generation++
        // A block or removal on the person page can invalidate the entire previous snapshot.
        reply = null
        contacts = null
        answered = false
        poll.run()
    }

    override fun onPause() {
        generation++
        handler.removeCallbacks(poll)
        loading = false
        map.stopDots()
        super.onPause()
    }

    companion object {
        /** Pictures in tests: the screen to show instead of the node's answer. */
        @Volatile internal var pictureScreen: NetworkMapScreen? = null
        /** Tests: the messages and confirmations to show with it, newest first. */
        @Volatile internal var pictureMoves: List<NetworkMove>? = null
        /** Pictures in tests: the dot of the newest of them stands still after this part of its way. */
        @Volatile internal var pictureDot: Float? = null
    }
}
