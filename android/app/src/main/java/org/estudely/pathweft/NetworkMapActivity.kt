package org.estudely.pathweft

import android.app.Activity
import android.content.Intent
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.text.TextUtils
import android.text.format.DateFormat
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
    private val texts by lazy { MapResourceTexts(resources) }
    private val network by lazy { ResourceTexts(resources) }
    private val cards = CardScan(this)
    private val dialogs by lazy { ContactDialogs(this) { cards.scan(ScannerActivity.KIND_CONTACT) } }
    private val handler = Handler(Looper.getMainLooper())
    private var generation = 0
    private var loading = false
    private var reply: NetworkReply? = null
    private var contacts: List<Contact>? = null
    private var shown: NetworkMapScreen? = null
    private var selected: MapNode? = null
    private lateinit var map: NetworkMapView
    private lateinit var subtitle: TextView
    private lateinit var hint: TextView
    private lateinit var add: LinearLayout
    private lateinit var tray: LinearLayout
    private lateinit var toggle: Button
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
        subtitle = look.label(14f, look.soft).apply { setSingleLine(); ellipsize = TextUtils.TruncateAt.END }
        bar.addView(column().apply {
            addView(look.label(23f, look.ink, look.bold).apply {
                text = texts.text(MapMsg.TITLE)
                look.heading(this)
            })
            addView(subtitle)
        }, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f))
        val recenter = button(texts.text(MapMsg.RECENTER)) { map.recenter() }.apply {
            id = R.id.network_map_recenter
            visibility = View.GONE
            background = look.ripple(look.shape(look.tint))
            setTextColor(look.live)
            setPadding(look.px(14f), 0, look.px(14f), 0)
        }
        bar.addView(recenter, LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { marginStart = look.px(8f) })
        body.addView(bar, MATCH_PARENT, WRAP_CONTENT)
        body.addView(look.divider(this))
        hint = look.label(15f, look.soft).apply {
            gravity = Gravity.CENTER
            setPadding(look.px(16f), look.px(10f), look.px(16f), look.px(6f))
        }
        body.addView(hint, MATCH_PARENT, WRAP_CONTENT)
        map = NetworkMapView(this, look).apply {
            onSelect = ::inspect
            onViewportChanged = { moved -> recenter.visibility = if (moved) View.VISIBLE else View.GONE }
        }
        body.addView(map, LinearLayout.LayoutParams(MATCH_PARENT, 0, 1f))
        add = column().apply {
            gravity = Gravity.CENTER
            visibility = View.GONE
            setPadding(look.px(20f), look.px(12f), look.px(20f), look.px(16f))
            addView(look.label(15f, look.soft).apply {
                text = network.text(Msg.NOBODY_ADDED)
                gravity = Gravity.CENTER
                setPadding(0, 0, 0, look.px(10f))
            })
            addView(button(network.text(Msg.ADD_PERSON), ButtonStyle.GO) { dialogs.showAdd() })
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
        toggle = button("") { scroll.visibility = if (scroll.visibility == View.VISIBLE) View.GONE else View.VISIBLE }.apply {
            id = R.id.network_map_tray_toggle
            gravity = Gravity.CENTER_VERTICAL or Gravity.START
            setPadding(look.px(20f), 0, look.px(20f), 0)
        }
        tray.addView(toggle, MATCH_PARENT, WRAP_CONTENT)
        tray.addView(scroll)
        body.addView(tray, MATCH_PARENT, WRAP_CONTENT)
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
    }

    private fun page(id: String, name: String) = startActivity(Intent(this, PersonActivity::class.java)
        .putExtra(PersonActivity.EXTRA_CONTACT, id).putExtra(PersonActivity.EXTRA_NAME, name))

    private fun inspect(node: MapNode?) {
        if (selected == node) return
        val opening = selected == null
        selected = node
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
            addView(button(texts.text(MapMsg.CLOSE)) { inspect(null) })
        })
        content.addView(look.label(16f, look.soft).apply {
            text = node.detail
            setPadding(0, look.px(4f), 0, look.px(10f))
        })
        node.contact?.let { id ->
            content.addView(LinearLayout(this).apply {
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
        card.scrollTo(0, 0)
        if (opening) {
            card.translationY = look.dp(140f)
            card.animate().translationY(0f).setDuration(250).start()
        }
    }

    private fun show() {
        val saved = try { JSONObject(NodeController.settings()).optBoolean("relay", true) } catch (_: Exception) { true }
        val screen = NetworkMapModel.build(NetworkInput(running = NodeController.running, reply = reply,
            contacts = contacts, relayOn = saved, nowMs = System.currentTimeMillis(),
            times = NetworkTimes(ZoneId.systemDefault(), Locale.getDefault(), DateFormat.is24HourFormat(this))), texts, network)
        if (shown == screen) return
        subtitle.text = screen.status
        hint.text = screen.hint
        hint.visibility = if (screen.hint == null) View.GONE else View.VISIBLE
        add.visibility = if (screen.addPerson) View.VISIBLE else View.GONE
        map.show(screen.graph)
        if (screen.tray != shown?.tray) {
            tray.visibility = if (screen.tray.isEmpty()) View.GONE else View.VISIBLE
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
        selected?.let { old ->
            if (old.members.isEmpty()) inspect((screen.graph.nodes + screen.graph.me).find { it.id == old.id })
            else if (shown?.graph?.nodes != screen.graph.nodes) inspect(null)
        }
        shown = screen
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
                    reply = reply?.let { old -> old.copy(people = old.people.filter { it.id in allowed }) }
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
        poll.run()
    }

    override fun onPause() {
        generation++
        handler.removeCallbacks(poll)
        loading = false
        super.onPause()
    }

    @Deprecated("Plain Activity result API")
    override fun onActivityResult(code: Int, resultCode: Int, data: Intent?) {
        @Suppress("DEPRECATION") super.onActivityResult(code, resultCode, data)
        cards.onActivityResult(code, resultCode, data) { _, card -> dialogs.check(card) }
    }

    override fun onRequestPermissionsResult(code: Int, permissions: Array<out String>, results: IntArray) {
        super.onRequestPermissionsResult(code, permissions, results)
        cards.onPermissionResult(code, results)
    }
}
