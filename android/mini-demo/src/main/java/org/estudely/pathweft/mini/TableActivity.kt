package org.estudely.pathweft.mini

import android.app.Activity
import android.content.Intent
import android.graphics.Typeface
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.text.InputType
import android.util.TypedValue
import android.view.Gravity
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.view.WindowInsets
import android.widget.Button
import android.widget.CheckBox
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import android.widget.Toast
import org.estudely.pathweft.client.AccessStatus
import org.estudely.pathweft.client.PathweftClient
import org.estudely.pathweft.client.PathweftClientOptions
import org.estudely.pathweft.client.PathweftError
import org.estudely.pathweft.client.PathweftResult
import org.json.JSONObject
import java.util.concurrent.Executors

/**
 * The Table: start a table, invite approved contacts, join after accepting in Pathweft, see who
 * is here (names posted once over the group), start pages and open them when the page has
 * arrived. The engine is [GroupSync] in [GroupRuntime]; this screen only drives and shows it.
 */
class TableActivity : Activity() {
    private lateinit var sync: GroupSync
    private lateinit var client: PathweftClient
    private val io = Executors.newSingleThreadExecutor()
    private val main = Handler(Looper.getMainLooper())
    private val prefs by lazy { getSharedPreferences("table_prefs", MODE_PRIVATE) }
    private lateinit var look: MiniLook

    private lateinit var root: LinearLayout
    private lateinit var titleView: TextView
    private lateinit var backButton: Button
    private lateinit var refreshButton: Button

    // List screen
    private lateinit var listView: ScrollView
    private lateinit var statusView: TextView
    private lateinit var openPathweftButton: Button
    private lateinit var aliasEdit: EditText
    private lateinit var nameEdit: EditText
    private lateinit var contactsBox: LinearLayout
    private lateinit var startButton: Button
    private lateinit var joinOpenButton: Button
    private lateinit var tablesBox: LinearLayout
    private val checkedContacts = HashSet<String>()
    private var contactsSig: String = ""
    private var unnamedExpanded: Boolean = false
    private val engine: MiniEngine get() = (application as MiniApp).engine
    private var liveGroups: List<Pair<String, String>> = emptyList()
    private var statusLine: String = ""
    private var lastListReload: Long = 0L
    private var reloadingList: Boolean = false

    // Room screen
    private var roomView: LinearLayout? = null
    private var currentGroup: String? = null
    private var roomName: TextView? = null
    private var roomWhoView: TextView? = null
    private var roomState: TextView? = null
    private var roomStatus: TextView? = null
    private var roomPages: LinearLayout? = null
    private var roomBuiltins: LinearLayout? = null
    private var roomNotice: String = ""
    private var roomPagesSig: String = ""
    private var roomListSig: String = ""
    private var roomWhoText: String = ""
    private var roomStateText: String = ""
    private var roomStatusText: String = ""
    private var roomTitleText: String = ""
    private var roomBuiltinsSig: String = ""
    private var ignoreOpenUntil: Long = 0L

    private val events: (GroupEvent) -> Unit = { e ->
        if (e.kind == "closed") runOnUiThread { statusLine = "Pathweft access was removed"; if (currentGroup != null) roomNotice = statusLine }
        runOnUiThread { if (!isFinishing) refreshDynamic() }
    }
    private val ticker = object : Runnable {
        override fun run() {
            refreshDynamic()
            main.postDelayed(this, 1000)
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        sync = GroupRuntime.get(this)
        client = PathweftClient.create(applicationContext, PathweftClientOptions(allowDebugBuild = BuildConfig.DEBUG))
        look = MiniLook(this)
        buildShell()
        buildListScreen()
        showList()
    }

    override fun onResume() {
        super.onResume()
        sync.listener = events
        sync.setRoomOpen(currentGroup)
        main.post(ticker)
        reload()
    }

    override fun onPause() {
        main.removeCallbacks(ticker)
        if (sync.listener === events) sync.listener = null
        sync.setRoomOpen(null)
        super.onPause()
    }

    override fun onDestroy() {
        main.removeCallbacks(ticker)
        sync.setRoomOpen(null)
        io.shutdownNow()
        super.onDestroy()
    }

    private fun px(dp: Int): Int = (dp * resources.displayMetrics.density).toInt()
    private fun color(id: Int): Int = getColor(id)

    private fun buildShell() {
        root = LinearLayout(this).apply {
            id = R.id.table_root
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(look.ground)
            setOnApplyWindowInsetsListener { v, insets ->
                val bars = insets.getInsets(WindowInsets.Type.systemBars())
                v.setPadding(bars.left, bars.top, bars.right, bars.bottom)
                insets
            }
        }
        val bar = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setBackgroundColor(look.ground)
            setPadding(px(8), px(8), px(8), px(6))
        }
        backButton = look.button(MiniButtonStyle.QUIET).apply {
            id = R.id.table_back
            text = getString(R.string.table_back)
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 18f)
            setOnClickListener {
                if (currentGroup != null) showList() else finish()
            }
        }
        titleView = look.label(26f, look.ink, look.bold).apply {
            id = R.id.table_title_view
            text = getString(R.string.table_title)
            setPadding(px(12), 0, 0, 0)
            look.heading(this)
        }
        refreshButton = look.button(MiniButtonStyle.QUIET).apply {
            id = R.id.table_refresh
            text = getString(R.string.table_refresh)
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 18f)
            setOnClickListener { reload() }
        }
        bar.addView(backButton)
        bar.addView(titleView, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f))
        bar.addView(refreshButton)
        root.addView(bar)
        setContentView(root)
    }

    private fun button(text: String, id: Int, style: MiniButtonStyle = MiniButtonStyle.QUIET): Button =
        look.button(style).apply {
            this.id = id
            this.text = text
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 18f)
        }

    private fun heading(text: String): TextView = look.label(22f, look.ink, look.bold).apply {
        this.text = text
        setPadding(0, px(20), 0, px(6))
        look.heading(this)
    }

    private fun note(text: String, id: Int = View.NO_ID): TextView = look.label(18f, look.soft).apply {
        if (id != View.NO_ID) this.id = id
        this.text = text
    }

    private fun edit(hint: String, id: Int, value: String = ""): EditText = EditText(this).apply {
        this.id = id
        this.hint = hint
        setText(value)
        inputType = InputType.TYPE_CLASS_TEXT
        isSingleLine = true
        look.field(this, 20f)
    }

    private fun buildListScreen() {
        listView = ScrollView(this).apply { id = R.id.table_list }
        val box = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(px(20), px(8), px(20), px(28))
        }
        statusView = note("", R.id.table_status)
        box.addView(statusView, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = px(6) })
        openPathweftButton = button(getString(R.string.table_open_pathweft), R.id.table_open_pathweft)
        openPathweftButton.setOnClickListener { openPathweft() }
        box.addView(openPathweftButton, LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { topMargin = px(8) })

        box.addView(heading(getString(R.string.table_your_name)))
        aliasEdit = edit(getString(R.string.table_your_name_hint), R.id.table_alias, prefs.getString("alias", "") ?: "")
        box.addView(aliasEdit, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))

        // Tables right under the name so a table accepted in Pathweft is seen without scrolling.
        box.addView(heading(getString(R.string.table_tables_heading)))
        tablesBox = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        box.addView(tablesBox)

        box.addView(heading(getString(R.string.table_start_heading)))
        nameEdit = edit(getString(R.string.table_name_hint), R.id.table_name)
        box.addView(nameEdit, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        box.addView(note(getString(R.string.table_contacts_heading)))
        contactsBox = LinearLayout(this).apply {
            id = R.id.table_contacts
            orientation = LinearLayout.VERTICAL
        }
        box.addView(contactsBox)
        startButton = button(getString(R.string.table_start_button), R.id.table_start, MiniButtonStyle.GO)
        startButton.setOnClickListener { startTable() }
        box.addView(startButton, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = px(8) })

        box.addView(heading(getString(R.string.table_join_heading)))
        box.addView(note(getString(R.string.table_join_line)))
        joinOpenButton = button(getString(R.string.table_open_pathweft), R.id.table_join_open_pathweft)
        joinOpenButton.setOnClickListener { openPathweft() }
        box.addView(joinOpenButton, LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { topMargin = px(6) })
        listView.addView(box)
        root.addView(listView, LinearLayout.LayoutParams(MATCH_PARENT, 0, 1f))
    }

    private fun openPathweft() {
        io.execute {
            val intent: Intent? = try { client.openPathweftIntent() } catch (_: Exception) { null }
            runOnUiThread {
                if (intent == null) {
                    Toast.makeText(this, R.string.table_no_pathweft, Toast.LENGTH_LONG).show()
                } else {
                    try { startActivity(intent) } catch (_: Exception) {}
                }
            }
        }
    }

    private fun reload() {
        val alias = aliasEdit.text.toString().trim().ifEmpty {
            try { engine.myAlias() } catch (_: Exception) { "This phone" }
        }
        aliasEdit.setText(alias)
        lastListReload = System.currentTimeMillis()
        reloadingList = true
        io.execute {
            val st = try { client.accessStatus() } catch (e: Exception) {
                PathweftResult.Err(PathweftError(PathweftError.Kind.REFUSED, e.message ?: "failed"))
            }
            val ct = try { client.contacts() } catch (e: Exception) {
                PathweftResult.Err(PathweftError(PathweftError.Kind.REFUSED, e.message ?: "failed"))
            }
            val groups = try { sync.liveGroups() } catch (_: Exception) { emptyList() }
            val status = when (st) {
                is PathweftResult.Err -> when (st.error.kind) {
                    PathweftError.Kind.NOT_INSTALLED -> getString(R.string.table_no_pathweft)
                    PathweftError.Kind.NOT_APPROVED, PathweftError.Kind.WAITING_FOR_APPROVAL, PathweftError.Kind.REVOKED ->
                        getString(R.string.table_not_approved)
                    else -> st.error.message
                }
                is PathweftResult.Ok -> when (st.value.status) {
                    AccessStatus.APPROVED -> {
                        val cs = (ct as? PathweftResult.Ok)?.value?.size ?: 0
                        getString(R.string.table_approved_contacts, cs)
                    }
                    AccessStatus.PENDING -> getString(R.string.table_not_approved)
                    AccessStatus.NONE -> getString(R.string.table_not_approved)
                }
            }
            val contacts = (ct as? PathweftResult.Ok)?.value ?: emptyList()
            runOnUiThread {
                reloadingList = false
                if (isFinishing) return@runOnUiThread
                statusLine = status
                statusView.text = status
                openPathweftButton.visibility = if (st is PathweftResult.Ok && st.value.status == AccessStatus.APPROVED) View.GONE else View.VISIBLE
                refreshContacts(contacts)
                liveGroups = groups
                rebuildTables()
            }
        }
    }

    private fun refreshContacts(contacts: List<String>) {
        val sig = contacts.joinToString(",") {
            it + "=" + (engine.alias(it) ?: "") + "/" + (engine.receivedName(it) ?: "")
        } + "|" + unnamedExpanded
        if (sig == contactsSig) return
        contactsSig = sig
        rebuildContacts(contacts)
    }

    private fun rebuildContacts(contacts: List<String>) {
        contactsBox.removeAllViews()
        if (contacts.isEmpty()) {
            contactsBox.addView(note(getString(R.string.table_no_contacts)))
            return
        }
        val named = engine.namedContacts(contacts)
        val unnamed = engine.unnamedContacts(contacts)
        for (item in named) addContactCheckbox(item.contact, item.label)
        if (unnamed.isNotEmpty()) {
            val toggle = button(getString(R.string.mini_unnamed_others, unnamed.size), R.id.table_unnamed_contacts)
            toggle.setOnClickListener {
                unnamedExpanded = !unnamedExpanded
                contactsSig = ""
                rebuildContacts(contacts)
            }
            contactsBox.addView(toggle, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply {
                topMargin = px(6)
                bottomMargin = px(6)
            })
            if (unnamedExpanded) {
                for ((i, id) in contacts.withIndex()) {
                    if (id in unnamed) addContactCheckbox(id, contactLabel(i, id))
                }
            }
        }
    }

    private fun addContactCheckbox(id: String, label: String) {
        val cb = CheckBox(this).apply {
            text = label
            isChecked = id in checkedContacts
            setTextColor(look.ink)
            textSize = 20f
            typeface = look.text
            minimumHeight = px(52)
            buttonTintList = android.content.res.ColorStateList.valueOf(look.live)
            setPadding(px(4), px(6), px(4), px(6))
            setOnCheckedChangeListener { _, checked -> if (checked) checkedContacts.add(id) else checkedContacts.remove(id) }
        }
        contactsBox.addView(cb)
    }

    private fun contactLabel(index: Int, id: String): String {
        if (engine.contactName(id) != null) return engine.displayName(id)
        return getString(R.string.table_contact_label, index + 1)
    }

    private fun rebuildTables() {
        tablesBox.removeAllViews()
        val local = sync.tables().associateBy { it.group }
        val names = LinkedHashMap<String, String>()
        for ((g, n) in liveGroups) names[g] = n
        for ((g, t) in local) if (!names.containsKey(g)) names[g] = t.name
        if (names.isEmpty()) {
            tablesBox.addView(note(getString(R.string.table_no_tables)))
            return
        }
        for ((group, name) in names) {
            val row = LinearLayout(this).apply {
                orientation = LinearLayout.HORIZONTAL
                gravity = Gravity.CENTER_VERTICAL
                background = look.fill(look.bar, 12f)
                setPadding(px(14), px(10), px(10), px(10))
            }
            val label = look.label(20f, look.ink, look.medium).apply {
                text = name
            }
            row.addView(label, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f).apply { rightMargin = px(10) })
            val isLocal = local.containsKey(group)
            val b = button(getString(if (isLocal) R.string.table_open_button else R.string.table_join_button), R.id.table_table_open)
            b.setOnClickListener {
                val alias = aliasEdit.text.toString().trim()
                if (alias.isEmpty()) {
                    Toast.makeText(this, R.string.table_need_name, Toast.LENGTH_SHORT).show()
                    return@setOnClickListener
                }
                prefs.edit().putString("alias", alias).apply()
                if (isLocal) openRoom(group) else joinTable(group, name, alias)
            }
            row.addView(b)
            tablesBox.addView(row, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = px(6); bottomMargin = px(6) })
        }
    }

    private fun startTable() {
        val alias = aliasEdit.text.toString().trim()
        val name = nameEdit.text.toString().trim()
        if (alias.isEmpty()) { Toast.makeText(this, R.string.table_need_name, Toast.LENGTH_SHORT).show(); return }
        if (name.isEmpty()) { Toast.makeText(this, R.string.table_need_table_name, Toast.LENGTH_SHORT).show(); return }
        if (checkedContacts.isEmpty()) { Toast.makeText(this, R.string.table_need_people, Toast.LENGTH_SHORT).show(); return }
        prefs.edit().putString("alias", alias).apply()
        startButton.isEnabled = false
        io.execute {
            val (table, warning) = sync.startTable(name, alias, checkedContacts.toList())
            runOnUiThread {
                startButton.isEnabled = true
                if (table == null) {
                    Toast.makeText(this, warning ?: "Could not start the table", Toast.LENGTH_LONG).show()
                } else {
                    if (warning != null) Toast.makeText(this, warning, Toast.LENGTH_LONG).show()
                    nameEdit.setText("")
                    openRoom(table.group)
                }
            }
        }
    }

    private fun joinTable(group: String, name: String, alias: String) {
        statusLine = getString(R.string.table_joining)
        io.execute {
            val err = sync.enterTable(group, name, alias)
            runOnUiThread {
                if (err != null) Toast.makeText(this, err, Toast.LENGTH_LONG).show() else openRoom(group)
            }
        }
    }

    private fun showList() {
        currentGroup = null
        sync.setRoomOpen(null)
        roomView?.let { root.removeView(it) }
        roomView = null
        titleView.text = getString(R.string.table_title)
        backButton.text = getString(R.string.table_back)
        refreshButton.text = getString(R.string.table_refresh)
        refreshButton.visibility = View.VISIBLE
        listView.visibility = View.VISIBLE
        refreshDynamic()
        reload()
    }

    private fun openRoom(group: String) {
        currentGroup = group
        listView.visibility = View.GONE
        refreshButton.visibility = View.GONE
        titleView.text = getString(R.string.table_title)
        backButton.text = getString(R.string.table_back)
        val t = sync.table(group)
        titleView.text = t?.name ?: getString(R.string.table_title)

        val view = LinearLayout(this).apply {
            id = R.id.table_room_root
            orientation = LinearLayout.VERTICAL
            setPadding(px(20), px(8), px(20), px(28))
        }
        roomNotice = ""
        roomPagesSig = ""
        roomListSig = ""
        roomWhoText = ""
        roomStateText = ""
        roomStatusText = ""
        roomTitleText = ""
        roomName = look.label(26f, look.ink, look.bold).apply {
            id = R.id.table_room_name
            text = t?.name ?: "Table"
            look.heading(this)
        }
        view.addView(roomName)
        // Who is here, in a scrollable page.
        val scroll = ScrollView(this)
        val content = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        content.addView(look.label(22f, look.ink, look.bold).apply {
            text = getString(R.string.table_room_who_heading)
            setPadding(0, px(18), 0, px(6))
            look.heading(this)
        })
        val youView = look.label(21f, look.ink, look.medium).apply {
            id = R.id.table_room_who
            setLineSpacing(px(4).toFloat(), 1f)
        }
        content.addView(youView)
        val stateView = look.label(16f, look.soft).apply {
            id = R.id.table_room_state
            setPadding(0, px(6), 0, 0)
        }
        content.addView(stateView)
        content.addView(look.label(22f, look.ink, look.bold).apply {
            text = getString(R.string.table_room_pages_heading)
            setPadding(0, px(22), 0, px(6))
            look.heading(this)
        })
        val pagesBox = LinearLayout(this).apply {
            id = R.id.table_room_pages
            orientation = LinearLayout.VERTICAL
        }
        content.addView(pagesBox)
        val builtins = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(0, px(10), 0, 0)
        }
        content.addView(builtins)
        val noticeView = look.label(17f, look.wait, look.medium).apply {
            id = R.id.table_room_status
            setPadding(0, px(12), 0, 0)
        }
        content.addView(noticeView)
        scroll.addView(content)
        view.addView(scroll, LinearLayout.LayoutParams(MATCH_PARENT, 0, 1f))

        roomView = view
        roomWhoView = youView
        roomState = stateView
        roomStatus = noticeView
        roomPages = pagesBox
        roomBuiltins = builtins
        root.addView(view, LinearLayout.LayoutParams(MATCH_PARENT, 0, 1f))
        roomBuiltinsSig = ""
        rebuildBuiltinButtons(group, primary = true)
        refreshRoom()
        sync.setRoomOpen(group)
    }

    private fun rebuildBuiltinButtons(group: String, primary: Boolean) {
        val box = roomBuiltins ?: return
        box.removeAllViews()
        val items = sync.builtinCatalog()
        for ((index, b) in items.withIndex()) {
            val style = if (primary && index == 0) MiniButtonStyle.GO else MiniButtonStyle.QUIET
            val btn = button(getString(R.string.table_room_start_page, b.title), R.id.table_page_start, style).apply {
                setOnClickListener {
                    roomNotice = ""
                    io.execute {
                        val err = sync.startPage(group, b.id, b.title, b.color, b.html)
                        runOnUiThread {
                            if (err != null) roomNotice = err else roomNotice = getString(R.string.table_room_started)
                            refreshRoom()
                        }
                    }
                }
            }
            box.addView(btn, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = px(5); bottomMargin = px(5) })
        }
    }

    private fun refreshDynamic() {
        if (currentGroup == null) {
            if (statusLine.isNotEmpty() && statusView.text.toString() != statusLine) statusView.text = statusLine
            // After accepting in Pathweft the table list appears by itself without another tap.
            val now = System.currentTimeMillis()
            if (listView.visibility == View.VISIBLE && !reloadingList && now - lastListReload >= 1500L) reload()
        } else {
            refreshRoom()
        }
    }

    private fun refreshRoom() {
        val group = currentGroup ?: return
        val t = sync.table(group)
        val titleStr = t?.name ?: "Table"
        if (roomTitleText != titleStr) {
            roomTitleText = titleStr
            roomName?.text = titleStr
            titleView.text = titleStr
        }
        val alias = t?.alias ?: "You"
        val peers = sync.peers(group).values.filter { it.isNotEmpty() }
        val sb = StringBuilder(getString(R.string.table_room_who_you, alias))
        if (peers.isEmpty()) {
            sb.append("\n").append(getString(R.string.table_room_who_none))
        } else {
            sb.append("\n").append(getString(R.string.table_room_who_peers, peers.joinToString(", ")))
        }
        val whoStr = sb.toString()
        if (whoStr != roomWhoText) {
            roomWhoText = whoStr
            roomWhoView?.text = whoStr
        }
        val st = sync.state(group)
        val heard = st.opt("lastHeardMs")
        val heardText = if (heard == null || heard == JSONObject.NULL) getString(R.string.table_room_never)
        else "${((System.currentTimeMillis() - st.optLong("lastHeardMs")) / 1000).coerceAtLeast(0)} s ago"
        val waiting = st.optInt("waiting")
        val waitText = if (waiting == 0) getString(R.string.table_room_all_caught_up) else getString(R.string.table_room_catching_up, waiting)
        val stateStr = getString(R.string.table_room_state, waitText, heardText)
        if (stateStr != roomStateText) {
            roomStateText = stateStr
            roomState?.text = stateStr
        }
        if (roomNotice != roomStatusText) {
            roomStatusText = roomNotice
            roomStatus?.text = roomNotice
        }
        val box = roomPages ?: return
        val items = sync.pages(group)
        val opened = openedPages(group)
        val listSig = buildString {
            for (p in items) {
                append(p.pageId).append(',').append(p.title).append(',').append(p.available).append(',')
                append(p.receivedParts).append(',').append(p.count).append(',').append(p.starterAlias)
                append(p.builtin).append(p.localStarter).append(',').append(p.startedAt).append(';')
            }
        }
        // Rebuild the page rows only when something changed: a full rebuild every tick made the
        // screen flicker and never settle for screen readers or UI automation.
        val sig = roomNotice + '|' + listSig + '|' + items.joinToString(",") { if (it.pageId in opened) "1" else "0" }
        if (sig == roomPagesSig) return
        val firstBuild = roomPagesSig.isEmpty()
        if (!firstBuild && listSig != roomListSig) ignoreOpenUntil = System.currentTimeMillis() + 600L
        roomListSig = listSig
        roomPagesSig = sig
        val wantsBuiltinPrimary = items.isEmpty()
        val builtinSig = if (wantsBuiltinPrimary) "go-first" else "quiet"
        if (builtinSig != roomBuiltinsSig) {
            roomBuiltinsSig = builtinSig
            rebuildBuiltinButtons(group, primary = wantsBuiltinPrimary)
        }
        box.removeAllViews()
        if (items.isEmpty()) {
            box.addView(note(getString(R.string.table_room_pages_empty)))
            return
        }
        val newestUnopened = items.firstOrNull { it.pageId !in opened }?.pageId
        val goId = newestUnopened?.takeIf { id -> items.firstOrNull { it.pageId == id }?.available == true }
            ?: items.firstOrNull { it.available }?.pageId
        for (p in items) {
            val highlight = p.pageId == newestUnopened
            val row = LinearLayout(this).apply {
                orientation = LinearLayout.VERTICAL
                background = look.fill(if (highlight) look.tint else look.bar, 12f)
                setPadding(px(14), px(12), px(14), px(12))
            }
            val head = LinearLayout(this).apply {
                orientation = LinearLayout.HORIZONTAL
                gravity = Gravity.CENTER_VERTICAL
            }
            val title = look.label(21f, look.ink, look.bold).apply {
                text = p.title
            }
            head.addView(title, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f).apply { rightMargin = px(10) })
            if (p.available) {
                val style = if (p.pageId == goId) MiniButtonStyle.GO else MiniButtonStyle.QUIET
                val open = button(getString(R.string.table_open_button), R.id.table_page_open, style)
                open.setOnClickListener {
                    if (System.currentTimeMillis() < ignoreOpenUntil) return@setOnClickListener
                    markOpened(group, p.pageId)
                    GroupPageRouter.open(this, group, p.pageId)
                }
                head.addView(open, LinearLayout.LayoutParams(px(112), WRAP_CONTENT))
            }
            row.addView(head)
            val from = getString(R.string.table_room_page_from, p.starterAlias)
            val statusText = when {
                p.available && p.builtin -> getString(R.string.table_room_page_builtin)
                p.available -> getString(R.string.table_room_page_ready)
                p.receivedParts > 0 -> getString(R.string.table_room_page_getting, p.receivedParts, p.count)
                else -> getString(R.string.table_room_page_waiting)
            }
            row.addView(look.label(16f, look.soft).apply {
                text = "$from · $statusText"
                setPadding(0, px(6), 0, 0)
            })
            box.addView(row, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = px(5); bottomMargin = px(5) })
        }
    }

    private fun openedKey(group: String): String = "opened_$group"

    private fun openedPages(group: String): Set<String> =
        prefs.getStringSet(openedKey(group), emptySet())?.toSet() ?: emptySet()

    private fun markOpened(group: String, pageId: String) {
        val next = openedPages(group) + pageId
        prefs.edit().putStringSet(openedKey(group), next).apply()
    }
}
