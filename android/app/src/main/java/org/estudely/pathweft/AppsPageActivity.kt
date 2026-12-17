package org.estudely.pathweft

import android.app.Activity
import android.app.AlertDialog
import android.content.Intent
import android.content.res.Configuration
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.widget.Button
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.Toast
import org.json.JSONObject

/**
 * The page of one app ([EXTRA_APP] is its package). For an app that asks it is the review of the design: whom it may
 * reach, the Groups switch, Refuse and Allow. Allow approves first and then turns Groups on, because only an approved
 * app has the switch (D-39). For an allowed app the same page changes whom it reaches (Save), switches Groups at once,
 * lists its groups, says what the node keeps for it and ends its access. For an app without access it shows what is
 * still kept, so that it can be deleted. Every decision is about the installation the page was first drawn for, which
 * it keeps also when Android ends the process: the registry is always given that one and refuses it when its record
 * changed, and the page then says "This request changed. Open it again." and offers nothing for the new one.
 */
class AppsPageActivity : Activity() {
    private val handler = Handler(Looper.getMainLooper())
    private val texts by lazy { AppsResourceTexts(resources) }
    private lateinit var look: Look
    private lateinit var head: AppsPageHead
    private lateinit var rows: AppsRowList
    private lateinit var bar: LinearLayout
    private lateinit var data: AppsData
    private lateinit var channel: String
    private var roomy = true
    /** The owner's choice of people while it is not saved yet; null means as saved. */
    private var chosen: Set<String>? = null
    /** The Groups switch of an app that asks, until Allow. */
    private var groupsWanted = false
    private var shown: AppsPage? = null
    /** The installation the page was first drawn for; the owner's choices are about it alone. */
    private var drawnFor: AppCaller? = null
    private var shownButtons: List<AppsPage.Button>? = null

    private val tick = object : Runnable {
        override fun run() {
            data.tick()
            handler.postDelayed(this, TICK_MS)
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        NodeController.initialize(this)
        channel = intent.getStringExtra(EXTRA_APP).orEmpty()
        if (channel.isEmpty()) return finish()
        drawnFor = AppsModel.callerFrom(savedInstanceState?.getString(STATE_CALLER))
        chosen = savedInstanceState?.getStringArrayList(STATE_CHOSEN)?.toSet()
        groupsWanted = savedInstanceState?.getBoolean(STATE_GROUPS) ?: false
        look = Look(this)
        roomy = resources.configuration.let { it.screenWidthDp / it.fontScale.coerceAtLeast(0.5f) >= ROOMY_DP }
        head = AppsPageHead(this, look, { finish() }, texts.text(AppsMsg.BACK))
        val list = LinearLayout(this).apply {
            id = R.id.apps_page_list
            orientation = LinearLayout.VERTICAL
            setPadding(0, 0, 0, look.px(20f))
        }
        rows = AppsRowList(list, ::create) { (it as AppsPageRow).key }
        bar = LinearLayout(this).apply {
            setPadding(look.px(20f), look.px(12f), look.px(20f), look.px(12f))
            setBackgroundColor(look.ground)
            visibility = View.GONE
        }
        val root = LinearLayout(this).apply {
            id = R.id.apps_page
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(look.ground)
            addView(head, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
            addView(ScrollView(this@AppsPageActivity).apply { addView(list) }, LinearLayout.LayoutParams(MATCH_PARENT, 0, 1f))
            addView(bar, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        }
        setScreen(root)
        data = AppsData(this) { show() }
    }

    override fun onSaveInstanceState(outState: Bundle) {
        super.onSaveInstanceState(outState)
        drawnFor?.let { outState.putString(STATE_CALLER, AppsModel.callerState(it)) }
        chosen?.let { outState.putStringArrayList(STATE_CHOSEN, ArrayList(it)) }
        outState.putBoolean(STATE_GROUPS, groupsWanted)
    }

    override fun onResume() {
        super.onResume()
        data.resume()
        handler.post(tick)
    }

    override fun onPause() {
        data.pause()
        handler.removeCallbacks(tick)
        super.onPause()
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        val now = newConfig.screenWidthDp / newConfig.fontScale.coerceAtLeast(0.5f) >= ROOMY_DP
        if (now == roomy) return
        roomy = now
        shownButtons = null
        show()
    }

    private fun create(item: Any): View = when (item) {
        is AppsPageRow.Intro -> AppsPageIntroRow(this, look)
        is AppsPageRow.Section -> AppsPageSectionRow(this, look)
        is AppsPageRow.Person -> AppsPickRow(this, look, actions)
        is AppsPageRow.Switch -> AppsPageSwitchRow(this, look, actions)
        is AppsPageRow.Group -> AppsPageGroupRow(this, look, actions)
        is AppsPageRow.Messages -> AppsPageMessagesRow(this, look, actions)
        is AppsPageRow.End -> AppsPageEndRow(this, look, actions)
        else -> AppsPageNoteRow(this, look)
    }

    private fun show() {
        val input = data.input()
        if (drawnFor == null) drawnFor = input.grants?.firstOrNull { it.caller.packageName == channel }?.caller
        val page = AppsModel.page(channel, input, chosen, groupsWanted, drawnFor, texts)
        if (page == shown && page.buttons == shownButtons) return
        shown = page
        if (head.title.text.toString() != page.title) head.title.text = page.title
        rows.show(rowsOf(page))
        showButtons(page.buttons)
    }

    /** The page from top to bottom, as in the review of the design. */
    private fun rowsOf(page: AppsPage): List<AppsPageRow> {
        val out = mutableListOf<AppsPageRow>(AppsPageRow.Intro("intro", page.intro, page.origin))
        page.people?.let { people ->
            out += AppsPageRow.Section("people", people.title, people.text, divider = true, top = 16f)
            people.picks.forEach { out += AppsPageRow.Person("person:${it.id}", it) }
            people.note?.let { out += AppsPageRow.Note("people-note", it, Tone.NORMAL) }
            people.problem?.let { out += AppsPageRow.Note("people-problem", it, Tone.ATTENTION) }
        }
        page.groupsSwitch?.let { out += AppsPageRow.Switch("groups-switch", it) }
        page.groups?.let { groups ->
            // Below the switch the groups need no title of their own; without it they get a line and one.
            if (page.groupsSwitch == null) out += AppsPageRow.Section("groups", groups.title, null, divider = true, top = 12f)
            groups.rows.forEach { out += AppsPageRow.Group("group:${it.id}", it) }
            groups.note?.let { out += AppsPageRow.Note("groups-note", it, Tone.NORMAL) }
        }
        page.messages?.let { out += AppsPageRow.Messages("messages", it) }
        page.footnote?.let { out += AppsPageRow.Section("footnote", null, it, divider = true, top = 16f) }
        // Ending the access comes last, as blocking does on the page of a person.
        page.end?.let { out += AppsPageRow.End("end", it) }
        return out
    }

    /** Refuse and Allow, or Undo and Save, fixed at the bottom; side by side when there is room, else one above the other. */
    private fun showButtons(buttons: List<AppsPage.Button>) {
        if (buttons == shownButtons) return
        shownButtons = buttons
        bar.removeAllViews()
        bar.visibility = if (buttons.isEmpty()) View.GONE else View.VISIBLE
        bar.orientation = if (roomy) LinearLayout.HORIZONTAL else LinearLayout.VERTICAL
        val ordered = if (roomy) buttons else buttons.reversed()
        ordered.forEachIndexed { index, button ->
            val view: Button = look.appsButton(this, if (button.go) ButtonStyle.GO else ButtonStyle.QUIET).apply {
                id = when (button.action) {
                    AppsPageAction.REFUSE -> R.id.apps_refuse
                    AppsPageAction.ALLOW -> R.id.apps_allow
                    AppsPageAction.UNDO -> R.id.apps_undo
                    AppsPageAction.SAVE -> R.id.apps_save
                }
                text = button.label
                setOnClickListener { press(button.action) }
            }
            val gap = if (index == 0) 0 else look.px(10f)
            bar.addView(view, if (roomy) LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f).apply { marginStart = gap }
                else LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = gap })
        }
    }

    // What the owner does.

    /** The chosen people in the order of the page. */
    private fun chosenList(): List<String> {
        val set = chosen ?: AppsModel.saved(channel, data.input())
        val order = shown?.people?.picks?.map { it.id }.orEmpty()
        return set.sortedBy { order.indexOf(it).let { index -> if (index < 0) Int.MAX_VALUE else index } }
    }

    /** The installation the page was drawn for, while the page still shows it as asking or allowed; null otherwise. */
    private fun decidable(kind: AppsKind): AppCaller? = drawnFor?.takeIf { shown?.kind == kind }

    private fun press(action: AppsPageAction) {
        when (action) {
            // A request that was refused has no waiting sends to cancel (D-16).
            AppsPageAction.REFUSE -> {
                val caller = decidable(AppsKind.ASKING) ?: return
                if (change { AppAccess.revoke(this, caller) }) finish()
            }
            AppsPageAction.ALLOW -> {
                val caller = decidable(AppsKind.ASKING) ?: return
                val people = chosenList()
                val groups = groupsWanted
                if (change {
                        AppAccess.approve(this, caller, people)
                        if (groups) AppAccess.setGroups(this, caller, true)
                    }) finish()
            }
            AppsPageAction.UNDO -> { chosen = null; show() }
            AppsPageAction.SAVE -> {
                val caller = decidable(AppsKind.ALLOWED) ?: return
                val people = chosenList()
                if (change { AppAccess.approve(this, caller, people) }) { chosen = null; show() }
            }
        }
    }

    /** Runs a change of the registry. A refusal (the app or its request changed) is said, and the page is read again. */
    private fun change(operation: () -> Unit): Boolean {
        val done = try {
            operation()
            true
        } catch (error: Exception) {
            Toast.makeText(this, error.message ?: error.toString(), Toast.LENGTH_LONG).show()
            false
        }
        data.tick()
        show()
        return done
    }

    private val actions = object : AppsPageActions {
        override fun toggle(id: String) {
            val current = chosen ?: AppsModel.saved(channel, data.input())
            val next = AppsModel.toggle(current, id)
            if (next == null) {
                Toast.makeText(this@AppsPageActivity, texts.text(AppsMsg.LIMIT, AppsModel.MOST_PEOPLE), Toast.LENGTH_SHORT).show()
                return
            }
            chosen = next
            show()
        }

        override fun switchGroups(on: Boolean) {
            when (shown?.kind) {
                AppsKind.ASKING -> { groupsWanted = on; show() }
                AppsKind.ALLOWED -> decidable(AppsKind.ALLOWED)?.let { caller ->
                    change { AppAccess.setGroups(this@AppsPageActivity, caller, on) }
                }
                else -> Unit
            }
        }

        override fun openGroup(id: String) {
            startActivity(Intent(this@AppsPageActivity, GroupDetailActivity::class.java).putExtra(GroupDetailActivity.EXTRA_GROUP, id))
        }

        override fun deleteMessages() {
            val count = shown?.messages?.count ?: return
            val title = shown?.title ?: channel
            AlertDialog.Builder(this@AppsPageActivity)
                .setTitle(texts.text(AppsMsg.DELETE_MESSAGES_TITLE, title))
                .setMessage(texts.plural(AppsPlural.DELETE_MESSAGES_TEXT, count, count))
                .setPositiveButton(texts.text(AppsMsg.DELETE)) { _, _ ->
                    try {
                        NodeController.submit("inbox_forget_app", JSONObject().put("channel", channel)) { response ->
                            ifOpen {
                                if (!response.optBoolean("ok")) {
                                    Toast.makeText(this@AppsPageActivity, response.optString("error"), Toast.LENGTH_LONG).show()
                                }
                                data.tick(now = true)
                            }
                        }
                    } catch (_: java.util.concurrent.RejectedExecutionException) {
                        Toast.makeText(this@AppsPageActivity, texts.text(AppsMsg.BUSY), Toast.LENGTH_LONG).show()
                    }
                }
                .setNegativeButton(android.R.string.cancel, null)
                .show()
        }

        override fun end() {
            val caller = decidable(AppsKind.ALLOWED) ?: return
            val title = shown?.title ?: channel
            AlertDialog.Builder(this@AppsPageActivity)
                .setTitle(texts.text(AppsMsg.END_TITLE, title))
                .setMessage(texts.text(AppsMsg.END_TEXT))
                .setPositiveButton(texts.text(AppsMsg.END)) { _, _ ->
                    // D-16: ending the access also cancels its waiting sends; its kept messages stay until they expire.
                    if (change { AppAccess.revoke(this@AppsPageActivity, caller) }) {
                        // The cancel is saved before it is asked for; when the worker is full, it runs when the network
                        // starts next, or before Pathweft answers the app's next request.
                        try { NodeController.noteAppRevoked(caller.packageName) }
                        catch (_: java.util.concurrent.RejectedExecutionException) { }
                        finish()
                    }
                }
                .setNegativeButton(android.R.string.cancel, null)
                .show()
        }
    }

    companion object {
        /** The package of the app whose page this is. */
        const val EXTRA_APP = "app"
        private const val STATE_CALLER = "caller"
        private const val STATE_CHOSEN = "chosen"
        private const val STATE_GROUPS = "groups"
        private const val TICK_MS = 2_000L
        private const val ROOMY_DP = 340
    }
}
