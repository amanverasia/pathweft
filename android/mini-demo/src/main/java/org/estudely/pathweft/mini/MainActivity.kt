package org.estudely.pathweft.mini

import android.app.Activity
import android.app.AlertDialog
import android.content.Intent
import android.graphics.Typeface
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.text.InputType
import android.util.TypedValue
import android.view.Gravity
import android.view.View
import android.view.WindowInsets
import android.widget.Button
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView

class MainActivity : Activity() {
    private lateinit var engine: MiniEngine
    private lateinit var look: MiniLook
    private val main = Handler(Looper.getMainLooper())
    private lateinit var setupView: LinearLayout
    private lateinit var pagesView: LinearLayout
    private lateinit var incomingView: LinearLayout
    private lateinit var tabSetup: Button
    private lateinit var tabPages: Button
    private lateinit var tabIncoming: Button
    private lateinit var noticeView: TextView
    private lateinit var arrivalCard: LinearLayout
    private lateinit var setupStatus: TextView
    private lateinit var setupButtons: LinearLayout
    private lateinit var requestButton: Button
    private lateinit var openPathweftButton: Button
    private lateinit var refreshButton: Button
    private lateinit var editorButton: Button
    private lateinit var findPeopleButton: Button
    private lateinit var myNameInput: EditText
    private lateinit var contactsList: LinearLayout
    private var unnamedExpanded = false
    private lateinit var pagesList: LinearLayout
    private lateinit var transferList: LinearLayout
    private lateinit var mainScroll: ScrollView
    private var selectedTab = TAB_SETUP
    private var initialTabChosen = false
    private var readyWas = false
    private var pendingTab: String? = null
    private var localNotice: String? = null
    private var infoNotice: String? = null
    private var contactsSignature = ""
    private val seenActive = HashSet<String>()
    private val hideInfo = Runnable {
        infoNotice = null
        render()
    }
    private val observer = EngineObserver {
        main.post {
            if (!isFinishing && !isDestroyed) render()
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.setDecorFitsSystemWindows(false)
        engine = (application as MiniApp).engine
        look = MiniLook(this)
        pendingTab = intent.getStringExtra(EXTRA_TAB)
        val pad = mac(16)
        val root = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(look.ground)
            // Keep the side margin even on Android 12/13 where the insets listener may never run
            // before the content is drawn; the listener later adds the real system bar insets.
            setPadding(pad, pad, pad, pad)
            setOnApplyWindowInsetsListener { view, insets ->
                val bars = insets.getInsets(WindowInsets.Type.systemBars() or WindowInsets.Type.ime())
                view.setPadding(bars.left + pad, bars.top + pad, bars.right + pad, bars.bottom + pad)
                insets
            }
        }
        root.addView(look.label(26f, look.ink, look.bold).apply {
            text = getString(R.string.mini_title)
            look.heading(this)
        })
        root.addView(look.label(14f, look.soft).apply {
            text = getString(R.string.mini_subtitle)
            setPadding(0, mac(2), 0, 0)
        })

        val tabs = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            setPadding(0, mac(12), 0, 0)
        }
        tabSetup = tabButton(R.id.mini_tab_setup, getString(R.string.mini_tab_setup), TAB_SETUP)
        tabPages = tabButton(R.id.mini_tab_pages, getString(R.string.mini_tab_pages), TAB_PAGES)
        tabIncoming = tabButton(R.id.mini_tab_incoming, getString(R.string.mini_tab_incoming), TAB_INCOMING)
        tabs.addView(tabSetup, LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f))
        tabs.addView(tabPages, LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f).apply {
            marginStart = mac(6)
        })
        tabs.addView(tabIncoming, LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f).apply {
            marginStart = mac(6)
        })
        root.addView(tabs)

        arrivalCard = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            visibility = View.GONE
            isClickable = true
            isFocusable = true
            setOnClickListener { selectTab(TAB_INCOMING) }
        }
        root.addView(arrivalCard, LinearLayout.LayoutParams(
            LinearLayout.LayoutParams.MATCH_PARENT,
            LinearLayout.LayoutParams.WRAP_CONTENT,
        ).apply { topMargin = mac(10) })

        noticeView = TextView(this).apply {
            id = R.id.mini_notice
            visibility = View.GONE
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 15f)
            includeFontPadding = false
        }
        root.addView(noticeView, LinearLayout.LayoutParams(
            LinearLayout.LayoutParams.MATCH_PARENT,
            LinearLayout.LayoutParams.WRAP_CONTENT,
        ).apply { topMargin = mac(8) })

        // One "Table" button for the group Table screens; the rest of this screen is the looks thread's.
        root.addView(look.button(MiniButtonStyle.QUIET).apply {
            id = R.id.mini_table_button
            text = getString(R.string.mini_table_button)
            setOnClickListener { startActivity(Intent(this@MainActivity, TableActivity::class.java)) }
        }, LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT).apply {
            topMargin = mac(8)
        })

        val scroll = ScrollView(this).apply { isVerticalScrollBarEnabled = false }
        mainScroll = scroll
        val content = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }

        // ---- Setup tab ----
        setupView = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(0, mac(12), 0, mac(24))
        }
        setupView.addView(heading(getString(R.string.mini_setup_heading)))
        findPeopleButton = look.button(MiniButtonStyle.GO).apply {
            id = R.id.mini_find_people
            text = getString(R.string.mini_find_people)
            setOnClickListener {
                localNotice = null
                engine.findPeopleNearby()
                render()
            }
        }
        setupView.addView(findPeopleButton, fullWidth(mac(8)))
        setupStatus = look.label(17f, look.ink, look.medium).apply {
            id = R.id.mini_setup_status
            setPadding(0, mac(10), 0, mac(8))
        }
        setupView.addView(setupStatus)
        setupButtons = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        requestButton = look.button(MiniButtonStyle.GO).apply {
            id = R.id.mini_request_access
            text = getString(R.string.mini_request_access)
            setOnClickListener {
                localNotice = null
                engine.requestAccess()
                render()
            }
        }
        openPathweftButton = look.button(MiniButtonStyle.QUIET).apply {
            id = R.id.mini_open_pathweft
            text = getString(R.string.mini_open_pathweft)
            setOnClickListener {
                val intent = engine.openPathweftIntent()
                if (intent == null) {
                    localNotice = getString(R.string.mini_not_installed)
                    render()
                } else {
                    startActivity(intent)
                }
            }
        }
        refreshButton = look.button(MiniButtonStyle.QUIET).apply {
            id = R.id.mini_refresh
            text = getString(R.string.mini_refresh)
            setOnClickListener {
                engine.refreshAccess()
                render()
            }
        }
        setupButtons.addView(requestButton, fullWidth(mac(8)))
        setupButtons.addView(openPathweftButton, fullWidth(mac(8)))
        setupButtons.addView(refreshButton, fullWidth(0))
        setupView.addView(setupButtons)

        setupView.addView(label(getString(R.string.mini_my_name_heading)))
        val myNameRow = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
        }
        myNameInput = EditText(this).apply {
            id = R.id.mini_my_name_input
            hint = getString(R.string.mini_my_name_hint)
            isSingleLine = true
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_CAP_WORDS
            setText(engine.myAlias())
            look.field(this, 17f)
            minHeight = look.px(48f)
        }
        myNameRow.addView(myNameInput, LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f))
        val myNameSave = look.button(MiniButtonStyle.QUIET).apply {
            id = R.id.mini_my_name_save
            text = getString(R.string.mini_save_name)
            setOnClickListener {
                engine.setMyAlias(myNameInput.text.toString())
                myNameInput.setText(engine.myAlias())
                localNotice = null
                showSaved()
            }
        }
        myNameRow.addView(myNameSave, LinearLayout.LayoutParams(
            LinearLayout.LayoutParams.WRAP_CONTENT,
            LinearLayout.LayoutParams.WRAP_CONTENT,
        ).apply { marginStart = mac(8) })
        setupView.addView(myNameRow)

        contactsList = LinearLayout(this).apply {
            id = R.id.mini_contacts_list
            orientation = LinearLayout.VERTICAL
        }
        setupView.addView(contactsList)
        content.addView(setupView)

        // ---- Pages tab ----
        pagesView = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(0, mac(12), 0, mac(24))
        }
        pagesView.addView(heading(getString(R.string.mini_pages_heading)))
        editorButton = look.button(MiniButtonStyle.QUIET).apply {
            id = R.id.mini_editor_button
            text = getString(R.string.mini_make_page)
            setOnClickListener {
                startActivity(Intent(this@MainActivity, EditorActivity::class.java))
            }
        }
        pagesView.addView(editorButton, LinearLayout.LayoutParams(
            LinearLayout.LayoutParams.MATCH_PARENT,
            LinearLayout.LayoutParams.WRAP_CONTENT,
        ).apply {
            topMargin = mac(8)
            bottomMargin = mac(10)
        })
        pagesList = LinearLayout(this).apply {
            id = R.id.mini_pages_list
            orientation = LinearLayout.VERTICAL
        }
        pagesView.addView(pagesList)
        content.addView(pagesView)

        // ---- Receiving tab ----
        incomingView = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(0, mac(12), 0, mac(24))
        }
        transferList = LinearLayout(this).apply {
            id = R.id.mini_transfer_list
            orientation = LinearLayout.VERTICAL
        }
        incomingView.addView(transferList)
        content.addView(incomingView)

        scroll.addView(content)
        root.addView(scroll, LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, 0, 1f))
        setContentView(root)
        applyTabState()
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        val tab = intent.getStringExtra(EXTRA_TAB) ?: return
        initialTabChosen = true
        selectTab(tab)
    }

    override fun onResume() {
        super.onResume()
        engine.observe(observer)
        engine.refreshAccess()
        render()
    }

    override fun onPause() {
        engine.observe(null)
        super.onPause()
    }

    override fun onDestroy() {
        main.removeCallbacks(hideInfo)
        super.onDestroy()
    }

    private fun tabButton(id: Int, text: String, tab: String): Button = look.button(MiniButtonStyle.QUIET).apply {
        this.id = id
        this.text = text
        setTextSize(TypedValue.COMPLEX_UNIT_SP, 15f)
        minHeight = look.px(44f)
        minimumHeight = look.px(44f)
        setPadding(look.px(6f), look.px(6f), look.px(6f), look.px(6f))
        setOnClickListener { selectTab(tab) }
    }

    private fun heading(text: String): TextView = look.label(21f, look.ink, look.bold).apply {
        this.text = text
        setPadding(0, mac(4), 0, mac(4))
        look.heading(this)
    }

    private fun label(text: String): TextView = look.label(15.5f, look.soft, look.semibold).apply {
        this.text = text
        setPadding(0, mac(16), 0, mac(6))
    }

    private fun fullWidth(topMargin: Int): LinearLayout.LayoutParams =
        LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT).apply {
            this.topMargin = topMargin
        }

    private fun selectTab(tab: String) {
        if (tab != selectedTab) mainScroll.scrollTo(0, 0)
        selectedTab = tab
        render()
    }

    private fun applyTabState() {
        setupView.visibility = if (selectedTab == TAB_SETUP) View.VISIBLE else View.GONE
        pagesView.visibility = if (selectedTab == TAB_PAGES) View.VISIBLE else View.GONE
        incomingView.visibility = if (selectedTab == TAB_INCOMING) View.VISIBLE else View.GONE
        styleTab(tabSetup, selectedTab == TAB_SETUP)
        styleTab(tabPages, selectedTab == TAB_PAGES)
        styleTab(tabIncoming, selectedTab == TAB_INCOMING)
    }

    private fun styleTab(tab: Button, active: Boolean) {
        tab.background = look.ripple(look.fill(if (active) look.tint else look.bar, 12f))
        tab.setTextColor(if (active) look.ink else look.soft)
        tab.typeface = if (active) look.semibold else look.medium
    }

    private fun render() {
        val access = engine.access
        val approved = engine.approvedContacts()
        val ready = isReady(approved)

        pendingTab?.let {
            pendingTab = null
            selectedTab = it
            initialTabChosen = true
        }

        val named = engine.namedContacts(approved)
        setupStatus.text = when (access) {
            is AccessState.Approved -> when {
                approved.isEmpty() -> getString(R.string.mini_approved_none)
                ready -> getString(R.string.mini_ready, joinNames(named.map { it.label }))
                else -> resources.getQuantityString(R.plurals.mini_approved, approved.size, approved.size)
            }
            is AccessState.NotApproved -> if (access.pending) getString(R.string.mini_pending) else getString(R.string.mini_not_requested)
            is AccessState.Unavailable -> access.message
        }
        val canFind = access is AccessState.Approved && approved.isNotEmpty()
        findPeopleButton.isEnabled = canFind
        findPeopleButton.alpha = if (canFind) 1f else 0.45f
        look.applyButton(findPeopleButton, if (canFind) MiniButtonStyle.GO else MiniButtonStyle.QUIET)
        if (ready) {
            setupStatus.background = look.fill(look.tint, 12f)
            setupStatus.setPadding(mac(14), mac(12), mac(14), mac(12))
            setupStatus.setTextColor(look.ink)
            setupStatus.typeface = look.semibold
            setupStatus.setTextSize(TypedValue.COMPLEX_UNIT_SP, 19f)
        } else {
            setupStatus.background = null
            setupStatus.setPadding(0, mac(10), 0, mac(8))
            setupStatus.typeface = look.medium
            setupStatus.setTextSize(TypedValue.COMPLEX_UNIT_SP, 17f)
            val checking = access is AccessState.Unavailable && access.message == getString(R.string.mini_checking)
            setupStatus.setTextColor(if (access is AccessState.Unavailable && !checking) look.wait else look.ink)
        }

        if (access is AccessState.Approved) {
            setupButtons.visibility = View.GONE
        } else {
            setupButtons.visibility = View.VISIBLE
            val pending = access is AccessState.NotApproved && access.pending
            requestButton.visibility = if (pending) View.GONE else View.VISIBLE
            requestButton.isEnabled = !pending
            requestButton.alpha = if (pending) 0.45f else 1f
            look.applyButton(requestButton, MiniButtonStyle.GO)
            openPathweftButton.visibility = if (engine.openPathweftIntent() != null) View.VISIBLE else View.GONE
            look.applyButton(openPathweftButton, if (pending) MiniButtonStyle.GO else MiniButtonStyle.QUIET)
            look.applyButton(refreshButton, MiniButtonStyle.QUIET)
        }

        val accessKnown = !(access is AccessState.Unavailable && access.message == getString(R.string.mini_checking))
        if (!initialTabChosen && accessKnown) {
            initialTabChosen = true
            if (selectedTab == TAB_SETUP) selectedTab = if (ready) TAB_PAGES else TAB_SETUP
        }
        if (initialTabChosen && ready && !readyWas && selectedTab == TAB_SETUP && !engine.findingNames()) {
            selectedTab = TAB_PAGES
            mainScroll.scrollTo(0, 0)
        }
        readyWas = ready

        val notice = engine.notice ?: localNotice
        if (!notice.isNullOrBlank()) {
            noticeView.visibility = View.VISIBLE
            noticeView.text = notice
            noticeView.background = look.fill(look.waitTint, 12f)
            noticeView.setTextColor(look.wait)
            noticeView.typeface = look.semibold
            noticeView.setPadding(mac(12), mac(10), mac(12), mac(10))
        } else if (!infoNotice.isNullOrBlank()) {
            noticeView.visibility = View.VISIBLE
            noticeView.text = infoNotice
            noticeView.background = look.fill(look.tint, 12f)
            noticeView.setTextColor(look.ink)
            noticeView.typeface = look.semibold
            noticeView.setPadding(mac(12), mac(10), mac(12), mac(10))
        } else {
            noticeView.visibility = View.GONE
            noticeView.text = ""
        }

        val transfers = engine.transfersList()
        val activeIds = transfers.filter { it.status == "active" }.map { it.id }.toSet()
        val fresh = activeIds.any { it !in seenActive }
        seenActive.addAll(activeIds)
        if (fresh && selectedTab != TAB_INCOMING) {
            selectedTab = TAB_INCOMING
            mainScroll.scrollTo(0, 0)
        }
        applyTabState()
        renderArrival(transfers)
        renderContacts(approved)
        renderPages(approved)
        renderTransfers(transfers)
    }

    private fun joinNames(names: List<String>): String = when (names.size) {
        0 -> ""
        1 -> names[0]
        2 -> names[0] + " and " + names[1]
        else -> names.dropLast(1).joinToString(", ") + " and " + names.last()
    }

    private fun isReady(approved: List<String>): Boolean = engine.isReady(approved)

    private fun showSaved() {
        infoNotice = getString(R.string.mini_saved)
        main.removeCallbacks(hideInfo)
        main.postDelayed(hideInfo, 2500L)
        render()
    }

    private fun renderArrival(transfers: List<Transfer>) {
        val activeIn = transfers.filter { it.status == "active" && it.direction == "in" }
        if (activeIn.isEmpty() || selectedTab == TAB_INCOMING) {
            arrivalCard.visibility = View.GONE
            return
        }
        val t = activeIn.first()
        arrivalCard.visibility = View.VISIBLE
        showArrival(
            arrivalCard, look, t.pageId, t.title,
            engine.displayName(t.contact), t.received.size, t.count,
        )
    }

    private fun renderContacts(approved: List<String>) {
        val signature = approved.joinToString(",") {
            it + "=" + (engine.alias(it) ?: "") + "/" + (engine.receivedName(it) ?: "")
        } + "|" + unnamedExpanded
        if (signature == contactsSignature) return
        contactsSignature = signature
        contactsList.removeAllViews()
        if (approved.isEmpty()) {
            contactsList.addView(look.label(16f, look.soft).apply {
                text = getString(R.string.mini_no_contacts)
                setPadding(0, mac(4), 0, mac(4))
            })
            return
        }
        val named = engine.namedContacts(approved)
        val unnamed = engine.unnamedContacts(approved)
        for (item in named) addContactRow(item.contact, item.label)
        if (unnamed.isNotEmpty()) {
            val toggle = look.button(MiniButtonStyle.QUIET).apply {
                id = R.id.mini_unnamed_contacts
                text = getString(R.string.mini_unnamed_others, unnamed.size)
                setOnClickListener {
                    unnamedExpanded = !unnamedExpanded
                    contactsSignature = ""
                    render()
                }
            }
            contactsList.addView(toggle, fullWidth(mac(8)))
            if (unnamedExpanded) {
                for (contact in unnamed) addContactRow(contact, getString(R.string.mini_contact_field_label))
            }
        }
    }

    private fun addContactRow(contact: String, labelText: String) {
        val row = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(0, mac(8), 0, mac(8))
        }
        row.addView(label(labelText))
        val line = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
        }
        val input = EditText(this).apply {
            id = R.id.mini_contact_alias_input
            hint = getString(R.string.mini_contact_alias_hint)
            isSingleLine = true
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_CAP_WORDS
            setText(engine.alias(contact).orEmpty())
            look.field(this, 17f)
            minHeight = look.px(48f)
        }
        val save = look.button(MiniButtonStyle.QUIET).apply {
            id = R.id.mini_contact_alias_save
            text = getString(R.string.mini_save_name)
            setOnClickListener {
                engine.setAlias(contact, input.text.toString())
                localNotice = null
                showSaved()
            }
        }
        line.addView(input, LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f))
        line.addView(save, LinearLayout.LayoutParams(
            LinearLayout.LayoutParams.WRAP_CONTENT,
            LinearLayout.LayoutParams.WRAP_CONTENT,
        ).apply { marginStart = mac(8) })
        row.addView(line)
        contactsList.addView(row)
    }

    private fun renderPages(approved: List<String>) {
        pagesList.removeAllViews()
        val named = engine.namedContacts(approved)
        val pages = engine.pagesList()
        look.applyButton(editorButton, if (pages.isEmpty()) MiniButtonStyle.GO else MiniButtonStyle.QUIET)
        if (pages.isEmpty()) {
            pagesList.addView(look.label(16f, look.soft).apply {
                text = getString(R.string.mini_pages_empty)
                setPadding(0, mac(6), 0, mac(6))
            })
            return
        }
        for (page in pages) {
            val card = LinearLayout(this).apply {
                orientation = LinearLayout.VERTICAL
                background = look.fill(look.bar, 12f)
                setPadding(mac(14), mac(12), mac(14), mac(12))
            }
            val header = LinearLayout(this).apply {
                orientation = LinearLayout.HORIZONTAL
                gravity = Gravity.CENTER_VERTICAL
            }
            val mark = look.pageMark(page.id, page.title)
            header.addView(mark, LinearLayout.LayoutParams(mac(44), mac(44)))
            val column = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
            column.addView(look.label(19f, look.ink, look.semibold).apply {
                text = page.title
                maxLines = 3
            })
            val source = when {
                page.source == "builtin" -> getString(R.string.mini_builtin)
                page.source == "received" && page.passedOn -> getString(R.string.mini_passed_on_by, engine.displayName(page.receivedFrom))
                page.source == "received" -> getString(R.string.mini_received_from, engine.displayName(page.receivedFrom))
                else -> getString(R.string.mini_made_here)
            }
            column.addView(look.label(14f, look.soft).apply {
                text = source
                setPadding(0, mac(2), 0, 0)
            })
            header.addView(column, LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f).apply {
                marginStart = mac(12)
            })
            if (page.editable) {
                val edit = look.button(MiniButtonStyle.QUIET).apply {
                    text = getString(R.string.mini_edit)
                    setTextSize(TypedValue.COMPLEX_UNIT_SP, 14f)
                    minHeight = look.px(40f)
                    minimumHeight = look.px(40f)
                    setPadding(look.px(12f), look.px(4f), look.px(12f), look.px(4f))
                    setOnClickListener {
                        startActivity(
                            Intent(this@MainActivity, EditorActivity::class.java)
                                .putExtra(EditorActivity.EXTRA_PAGE_ID, page.id),
                        )
                    }
                }
                header.addView(edit, LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.WRAP_CONTENT,
                    LinearLayout.LayoutParams.WRAP_CONTENT,
                ).apply { marginStart = mac(8) })
            }
            card.addView(header)

            val buttons = LinearLayout(this).apply {
                orientation = LinearLayout.HORIZONTAL
                gravity = Gravity.CENTER_VERTICAL
                setPadding(0, mac(12), 0, 0)
            }
            val open = look.button(MiniButtonStyle.QUIET).apply {
                text = getString(R.string.mini_open)
                setOnClickListener { openFromLibrary(page, approved) }
            }
            val received = page.source == "received"
            val passTargets = if (received) approved.filter { it != page.receivedFrom } else approved
            val namedPass = if (received) engine.namedContacts(passTargets) else emptyList()
            val send = look.button(MiniButtonStyle.GO).apply {
                when {
                    received && passTargets.size == 1 -> {
                        text = getString(R.string.mini_pass_to, engine.displayName(passTargets[0]))
                        setOnClickListener { sendTo(passTargets[0], page) }
                    }
                    received && namedPass.size == 1 -> {
                        text = getString(R.string.mini_pass_to, namedPass[0].label)
                        setOnClickListener { sendTo(namedPass[0].contact, page) }
                    }
                    received && passTargets.size > 1 -> {
                        text = getString(R.string.mini_pass_choose)
                        setOnClickListener {
                            chooseContact(getString(R.string.mini_choose_pass), passTargets) { c -> sendTo(c, page) }
                        }
                    }
                    received -> {
                        text = getString(R.string.mini_pass_choose)
                        setOnClickListener {
                            localNotice = getString(R.string.mini_need_pass_contact)
                            render()
                        }
                    }
                    approved.size == 1 -> {
                        text = getString(R.string.mini_send_to, engine.displayName(approved[0]))
                        setOnClickListener { sendTo(approved[0], page) }
                    }
                    named.size == 1 -> {
                        text = getString(R.string.mini_send_to, named[0].label)
                        setOnClickListener { sendTo(named[0].contact, page) }
                    }
                    approved.size > 1 -> {
                        text = getString(R.string.mini_sent_choose)
                        setOnClickListener { chooseContact(getString(R.string.mini_choose_contact)) { c -> sendTo(c, page) } }
                    }
                    else -> {
                        text = getString(R.string.mini_sent_choose)
                        setOnClickListener {
                            localNotice = getString(R.string.mini_need_contact)
                            render()
                        }
                    }
                }
            }
            buttons.addView(open, LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT,
                LinearLayout.LayoutParams.WRAP_CONTENT,
            ))
            buttons.addView(send, LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f).apply {
                marginStart = mac(8)
            })
            card.addView(buttons)
            pagesList.addView(card, LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.WRAP_CONTENT,
            ).apply { bottomMargin = mac(10) })
        }
    }

    private fun openFromLibrary(page: PageRecord, approved: List<String>) {
        val shares = engine.sharesFor(page.id)
        when {
            shares.size == 1 -> {
                val share = shares[0]
                PageIntent.contact(this, page.id, share.contact, share.localStarter)
            }
            shares.size > 1 -> {
                val items = shares.map { engine.displayName(it.contact) }.toTypedArray()
                AlertDialog.Builder(this)
                    .setTitle(R.string.mini_choose_open)
                    .setItems(items) { _, which ->
                        val share = shares[which]
                        PageIntent.contact(this, page.id, share.contact, share.localStarter)
                    }
                    .show()
            }
            else -> {
                localNotice = if (approved.size == 1) {
                    getString(R.string.mini_page_open_first, engine.displayName(approved[0]))
                } else {
                    getString(R.string.mini_need_contact)
                }
                render()
            }
        }
    }

    private fun sendTo(contact: String, page: PageRecord) {
        val error = engine.sendPage(contact, page.id, page.source == "received")
        if (error != null) {
            localNotice = error
            render()
            return
        }
        localNotice = null
        selectTab(TAB_INCOMING)
    }

    private fun chooseContact(
        title: String,
        contacts: List<String> = engine.approvedContacts(),
        onPick: (String) -> Unit,
    ) {
        if (contacts.isEmpty()) {
            localNotice = getString(R.string.mini_need_contact)
            render()
            return
        }
        val named = engine.namedContacts(contacts)
        val unnamed = engine.unnamedContacts(contacts)
        var expanded = false
        val dialog = AlertDialog.Builder(this).setTitle(title).create()
        val content = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(mac(8), mac(4), mac(8), mac(8))
        }
        fun build() {
            content.removeAllViews()
            for (item in named) {
                content.addView(look.button(MiniButtonStyle.QUIET).apply {
                    text = item.label
                    setOnClickListener {
                        dialog.dismiss()
                        onPick(item.contact)
                    }
                }, fullWidth(mac(6)))
            }
            if (unnamed.isNotEmpty()) {
                content.addView(look.button(MiniButtonStyle.QUIET).apply {
                    text = getString(R.string.mini_unnamed_others, unnamed.size)
                    setOnClickListener {
                        expanded = !expanded
                        build()
                    }
                }, fullWidth(mac(6)))
                if (expanded) {
                    for (contact in unnamed) {
                        content.addView(look.button(MiniButtonStyle.QUIET).apply {
                            text = engine.displayName(contact)
                            setOnClickListener {
                                dialog.dismiss()
                                onPick(contact)
                            }
                        }, fullWidth(mac(6)))
                    }
                }
            }
        }
        build()
        val scroll = ScrollView(this).apply { isVerticalScrollBarEnabled = false; addView(content) }
        dialog.setView(scroll)
        dialog.show()
    }

    private fun renderTransfers(transfers: List<Transfer>) {
        transferList.removeAllViews()
        if (transfers.isEmpty()) {
            transferList.addView(look.label(16f, look.soft).apply {
                text = getString(R.string.mini_transfers_empty)
                setPadding(0, mac(6), 0, mac(6))
            })
            return
        }
        for (t in transfers) {
            val incoming = t.direction == "in"
            val peer = engine.displayName(t.contact)
            val card = LinearLayout(this).apply {
                orientation = LinearLayout.VERTICAL
                background = look.fill(look.bar, 12f)
                setPadding(mac(14), mac(12), mac(14), mac(12))
            }
            val header = LinearLayout(this).apply {
                orientation = LinearLayout.HORIZONTAL
                gravity = Gravity.CENTER_VERTICAL
            }
            val mark = look.pageMark(t.pageId, t.title)
            header.addView(mark, LinearLayout.LayoutParams(mac(44), mac(44)))
            val column = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
            column.addView(look.label(19f, look.ink, look.semibold).apply {
                text = t.title
                maxLines = 3
            })
            column.addView(look.label(14f, look.soft).apply {
                text = if (incoming) getString(R.string.mini_from, peer) else getString(R.string.mini_to, peer)
                setPadding(0, mac(2), 0, 0)
            })
            header.addView(column, LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f).apply {
                marginStart = mac(12)
            })
            card.addView(header)
            if (t.status == "complete" || t.status == "active") {
                val complete = t.status == "complete"
                val done = when {
                    complete -> t.count
                    incoming -> t.received.size
                    else -> engine.sentCount(t)
                }
                val bar = MiniProgressBar(this, look)
                bar.setFraction(if (t.count > 0) done.toFloat() / t.count else 0f)
                card.addView(bar, LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.MATCH_PARENT,
                    LinearLayout.LayoutParams.WRAP_CONTENT,
                ).apply { topMargin = mac(12) })
                val countRow = LinearLayout(this).apply {
                    orientation = LinearLayout.HORIZONTAL
                    gravity = Gravity.CENTER_VERTICAL
                    setPadding(0, mac(8), 0, 0)
                }
                countRow.addView(look.label(15f, look.ink, look.semibold).apply {
                    text = getString(R.string.mini_progress_count, done, t.count)
                })
                countRow.addView(look.label(
                    14f,
                    if (complete) look.live else look.soft,
                    if (complete) look.semibold else look.medium,
                ).apply {
                    text = when {
                        complete -> getString(R.string.mini_progress_complete)
                        incoming -> getString(R.string.mini_progress_receiving)
                        else -> getString(R.string.mini_progress_sending)
                    }
                    gravity = Gravity.END
                }, LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f).apply {
                    marginStart = mac(8)
                })
                card.addView(countRow)
                if (complete) {
                    val open = look.button(MiniButtonStyle.GO).apply {
                        text = getString(R.string.mini_transfer_open)
                        setOnClickListener {
                            PageIntent.contact(this@MainActivity, t.pageId, t.contact, t.localStarter)
                        }
                    }
                    card.addView(open, LinearLayout.LayoutParams(
                        LinearLayout.LayoutParams.MATCH_PARENT,
                        LinearLayout.LayoutParams.WRAP_CONTENT,
                    ).apply { topMargin = mac(12) })
                }
            } else {
                card.addView(look.label(15f, look.wait, look.medium).apply {
                    text = getString(R.string.mini_progress_failed, t.title, t.reason)
                    setPadding(0, mac(8), 0, 0)
                })
            }
            transferList.addView(card, LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.WRAP_CONTENT,
            ).apply { bottomMargin = mac(10) })
        }
    }

    private fun mac(dp: Int): Int = (dp * resources.displayMetrics.density).toInt()

    companion object {
        const val EXTRA_TAB = "pathweft.mini.tab"
        const val TAB_SETUP = "setup"
        const val TAB_PAGES = "pages"
        const val TAB_INCOMING = "incoming"
    }
}
