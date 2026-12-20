package org.estudely.pathweft

import android.app.Activity
import android.content.Intent
import android.os.Bundle
import android.os.SystemClock
import android.view.View
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import android.widget.Toast

/** One place to exchange cards in person or connect over the internet. */
internal class AddPersonActivity : Activity() {
    private val cards = CardScan(this)
    private val dialogs = ContactDialogs(this) { scan() }
    private val look by lazy { Look(this) }
    private lateinit var column: LinearLayout
    private val rows = mutableMapOf<AddTarget, LinearLayout>()
    private var shown: AddPersonScreen? = null
    private var model = InternetModel()
    private var active = false
    private var reading = false
    private var action = 0
    private var inviteDeadline: Long? = null
    /** Set while the invite page is opening, so a second tap cannot create a second invite. */
    private var launching = false
    private val tick = Runnable { refresh() }

    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        NodeController.initialize(this)
        setTitle(R.string.network_add_person)
        column = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        column.addView(PersonHead(this, look, ::finish, null).apply { title.setText(R.string.network_add_person) })
        setScreen(ScrollView(this).apply {
            setBackgroundColor(look.ground)
            addView(column)
        })
        render(NodeController.internet)
    }

    override fun onResume() {
        super.onResume()
        active = true
        launching = false
        refresh()
    }

    override fun onPause() {
        active = false
        action++
        inviteDeadline = null
        column.removeCallbacks(tick)
        super.onPause()
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (hasFocus) InviteClipboard.expire(this)
    }

    private fun refresh() {
        if (!active || reading) return
        reading = true
        column.removeCallbacks(tick)
        val deadline = inviteDeadline
        NodeController.internetAsk("internet_status") { reply ->
            ifOpen {
                reading = false
                if (!active) return@ifOpen
                if (reply.optBoolean("ok")) render(InternetModel(reply.getJSONObject("result")))
                // Ignore a read started before consent, or before leaving this page.
                if (deadline != null && deadline == inviteDeadline) {
                    if (reply.optBoolean("ok")) continueInvite(deadline)
                    else {
                        inviteDeadline = null
                        notice(internetError(reply.optString("error")))
                    }
                }
                column.postDelayed(tick, if (inviteDeadline == null) 2000L else 750L)
            }
        }
    }

    private fun render(current: InternetModel) {
        // The invite list can change even when its count stays the same.
        model = current
        val screen = AddPersonModel.build(current, ::internetLabel, ::getString) { id, count ->
            resources.getQuantityString(id, count, count)
        }
        if (shown == screen) return
        if (shown == null) {
            heading(R.string.add_person_internet)
            // Keep the same views as the connection changes, including the two live regions.
            for (target in listOf(AddTarget.INVITE, AddTarget.INTERNET, AddTarget.REQUESTS, AddTarget.INVITES)) {
                row(target)
            }
            heading(R.string.add_person_nearby)
            screen.nearby.forEach { bind(it) }
        }
        shown?.internet?.forEach { old ->
            if (screen.internet.none { it.target == old.target }) rows.getValue(old.target).visibility = View.GONE
        }
        screen.internet.forEach { bind(it) }
        shown = screen
    }

    private fun heading(id: Int) {
        column.addView(look.label(20f, look.ink, look.bold).apply {
            setText(id)
            look.heading(this)
            setPadding(look.px(20f), look.px(24f), look.px(20f), look.px(8f))
        })
    }

    private fun row(target: AddTarget) = rows.getOrPut(target) {
        LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            visibility = View.GONE
            minimumHeight = look.px(64f)
            setPadding(look.px(20f), look.px(10f), look.px(20f), look.px(10f))
            val attrs = obtainStyledAttributes(intArrayOf(android.R.attr.selectableItemBackground))
            background = if (target == AddTarget.INVITE) look.chatRipple(look.chatShape(look.live)) else attrs.getDrawable(0)
            attrs.recycle()
            addView(look.label(17.5f, look.ink, look.semibold))
            addView(look.label(15.5f, look.soft))
            isFocusable = true
            setOnClickListener { open(target) }
            if (target == AddTarget.INTERNET || target == AddTarget.INVITE) {
                accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
            }
            column.addView(this)
        }
    }

    private fun bind(item: AddPersonRow) {
        val view = row(item.target)
        view.visibility = View.VISIBLE
        if (view.tag == item) return
        view.tag = item
        view.contentDescription = item.description
        val primary = item.target == AddTarget.INVITE
        (view.getChildAt(0) as TextView).apply {
            text = item.title
            setTextColor(if (primary) look.onLive else look.ink)
        }
        (view.getChildAt(1) as TextView).apply {
            text = item.text
            setTextColor(if (primary) look.onLive else if (item.tone == Tone.ATTENTION) look.wait else look.soft)
        }
    }

    private fun open(target: AddTarget) {
        action++
        inviteDeadline = null
        when (target) {
            AddTarget.SCAN -> scan()
            AddTarget.PASTE -> dialogs.showAdd()
            AddTarget.CARD -> dialogs.showMyCard()
            AddTarget.INTERNET -> startActivity(Intent(this, InternetSettingsActivity::class.java))
            AddTarget.INVITE -> awaitInvite()
            AddTarget.REQUESTS -> startActivity(Intent(this, InternetRequestsActivity::class.java))
            AddTarget.INVITES -> activeInvites(model.data.rows("invites"), ::refresh)
        }
    }

    private fun awaitInvite() {
        if (!active || launching) return
        inviteDeadline = SystemClock.elapsedRealtime() + 30_000
        refresh()
    }

    private fun continueInvite(deadline: Long) {
        when (inviteStep(model.state, SystemClock.elapsedRealtime() >= deadline)) {
            InviteStep.WAIT -> return
            InviteStep.CREATE -> {
                launching = true
                startActivity(Intent(this, InternetInviteActivity::class.java).putExtra("create", true))
            }
            InviteStep.CONSENT -> {
                val request = action
                explainInternet { if (action == request) awaitInvite() }
            }
            InviteStep.RETRY -> {
                val reason = if (model.state == "stopped") getString(R.string.internet_start) else internetLabel(model)
                Toast.makeText(this, getString(R.string.add_person_retry, reason), Toast.LENGTH_LONG).show()
            }
        }
        inviteDeadline = null
    }

    private fun scan() = cards.scan(ScannerActivity.KIND_PERSON)

    @Deprecated("Plain Activity result API")
    override fun onActivityResult(code: Int, resultCode: Int, data: Intent?) {
        @Suppress("DEPRECATION") super.onActivityResult(code, resultCode, data)
        cards.onActivityResult(code, resultCode, data) { kind, card ->
            when (kind) {
                ScannerActivity.KIND_CONTACT, ScannerActivity.KIND_INTERNET_INVITE -> dialogs.check(card)
            }
        }
    }

    override fun onRequestPermissionsResult(code: Int, permissions: Array<out String>, results: IntArray) {
        if (!cards.onPermissionResult(code, results)) super.onRequestPermissionsResult(code, permissions, results)
    }
}
