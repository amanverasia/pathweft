package org.estudely.pathweft

import android.app.Activity
import android.content.ClipboardManager
import android.content.Intent
import android.content.res.ColorStateList
import android.os.Bundle
import android.os.SystemClock
import android.view.Gravity
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import android.widget.Toast

/** One place to add a person (design 4.4): together, far apart, or from a message they sent. */
internal class AddPersonActivity : Activity() {
    private val dialogs = ContactDialogs(this, { startActivity(Intent(this, TogetherActivity::class.java)) })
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
    /**
     * Starts Pathweft from here when adding someone needs it: on a first launch nothing has started it yet. Only the
     * guide, We're far apart and a pasted invite start it, never opening the screen, so a network the owner stopped
     * stays off until they ask for something that needs it.
     */
    private val start = StartFlow(this) { if (active) refresh() }
    /** When this screen asked Pathweft to start; a dialog closed without an answer stops counting after a minute. */
    private var startAskedAt = 0L
    /** The current invite may still start Pathweft; a resume after Android's questions only waits. */
    private var mayStart = false
    /** Android's permission questions pause this screen; the invite continues once they are answered. */
    private var resumeInvite = false
    private val tick = Runnable { refresh() }

    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        NodeController.initialize(this)
        setTitle(R.string.network_add_person)
        column = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(0, look.px(16f), 0, look.px(24f))
        }
        column.addView(PersonHead(this, look, ::finish, null).apply { title.setText(R.string.network_add_person) })
        // Every row is built once, in the model's order, and only rebound: a poll moves nothing under a finger.
        card(AddTarget.TOGETHER, filled = true, icon = R.drawable.ic_people)
        card(AddTarget.FAR_APART, filled = false, icon = R.drawable.ic_internet)
        requestsCard()
        row(AddTarget.GOT_INVITE, icon = R.drawable.ic_card)
        row(AddTarget.INVITES, icon = R.drawable.ic_settings_chevron)
        row(AddTarget.INTERNET, icon = R.drawable.ic_settings_chevron)
        setScreen(ScrollView(this).apply {
            setBackgroundColor(look.ground)
            addView(column)
        })
        render(NodeController.internet)
        // The guide's Add your first person: the person wants to connect now.
        if (state == null && intent.getBooleanExtra(START, false)) startIfStopped()
    }

    override fun onResume() {
        super.onResume()
        active = true
        launching = false
        refresh()
        // Android may ask several questions in a row, resuming this screen briefly between them: keep the invite
        // pending until it reaches a final step or the person leaves.
        if (resumeInvite) awaitInvite(tapped = false)
    }

    override fun onStop() {
        // Leaving for another app is not one of Android's questions: the invite does not continue later by itself.
        resumeInvite = false
        super.onStop()
    }

    private fun startPending() =
        start.notice == null && startAskedAt != 0L && SystemClock.elapsedRealtime() - startAskedAt < 60_000

    private fun pathweftStarting() = !NodeController.running && (PathweftService.active || start.starting() || startPending())

    /** Asks Pathweft to start unless it runs or is starting. True when it is on its way. */
    private fun startIfStopped(): Boolean {
        if (NodeController.running || !Terms.agreed(this)) return false
        if (pathweftStarting()) return true
        startAskedAt = SystemClock.elapsedRealtime()
        start.startNetwork(bluetooth = true)
        return true
    }

    private fun label(current: InternetModel) = when {
        current.state != "stopped" -> internetLabel(current)
        pathweftStarting() -> getString(R.string.internet_starting)
        else -> getString(R.string.internet_stopped)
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
                if (reply.optBoolean("ok")) {
                    val status = InternetModel(reply.getJSONObject("result"))
                    // An invite that is no longer listed has ended: forget its stored name with it.
                    // Only on a listing that was really read while internet chat is on: any other
                    // snapshot may list no invites without meaning they ended.
                    if (status.state == "on" && status.data.has("invites")) InviteNames.prune(this,
                        status.data.rows("invites").map { it.optString("id") }.toSet())
                    render(status)
                }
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
        model = current
        val screen = AddPersonModel.build(current, ::label, ::getString) { id, count ->
            resources.getQuantityString(id, count, count)
        }
        if (shown == screen) return
        for (target in AddTarget.entries) {
            val item = screen.rows.firstOrNull { it.target == target }
            val view = rows.getValue(target)
            if (item == null) view.visibility = View.GONE else {
                view.visibility = View.VISIBLE
                bind(if (target == AddTarget.GOT_INVITE || target == AddTarget.INVITES || target == AddTarget.INTERNET)
                    view.getChildAt(1) as LinearLayout else view, item)
            }
        }
        shown = screen
    }

    private fun titleText(color: Int) = look.label(17.5f, color, look.semibold).apply { letterSpacing = -0.018f }
    private fun bodyText(color: Int) = look.internetRunning(color)

    private fun iconTile(icon: Int, filled: Boolean): View = LinearLayout(this).apply {
        gravity = Gravity.CENTER
        background = look.chatShape(if (filled) look.tint else look.tint, 10f)
        addView(ImageView(context).apply {
            setImageResource(icon)
            imageTintList = ColorStateList.valueOf(if (filled) look.live else look.live)
            importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
        }, LinearLayout.LayoutParams(look.px(22f), look.px(22f)))
    }

    private fun card(target: AddTarget, filled: Boolean, icon: Int) {
        val view = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            visibility = View.GONE
            setPadding(look.px(16f), look.px(14f), look.px(16f), look.px(14f))
            background = look.chatRipple(look.chatShape(if (filled) look.live else look.bar))
            isFocusable = true
            setOnClickListener { open(target) }
            val words = LinearLayout(context).apply {
                orientation = LinearLayout.VERTICAL
                addView(titleText(if (filled) look.onLive else look.ink))
                addView(bodyText(if (filled) look.onLive else look.soft))
            }
            addView(iconTile(icon, filled), LinearLayout.LayoutParams(look.px(40f), look.px(40f)).apply { marginEnd = look.px(14f) })
            addView(words, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f))
        }
        rows[target] = view
        column.addView(view, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply {
            setMargins(look.px(20f), look.px(6f), look.px(20f), look.px(6f))
        })
    }

    private fun requestsCard() {
        val view = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            visibility = View.GONE
            setPadding(look.px(16f), look.px(14f), look.px(16f), look.px(14f))
            background = look.chatRipple(look.chatShape(look.waitTint))
            isFocusable = true
            setOnClickListener { open(AddTarget.REQUESTS) }
            addView(bodyText(look.ink))
            addView(look.internetFilledButton(context, getString(R.string.add_person_review), attention = true) {
                open(AddTarget.REQUESTS)
            }.apply {
                isClickable = false
                setOnClickListener(null)
                importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
                layoutParams = LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { topMargin = look.px(10f) }
            })
        }
        rows[AddTarget.REQUESTS] = view
        column.addView(view, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply {
            setMargins(look.px(20f), look.px(6f), look.px(20f), look.px(6f))
        })
    }

    private fun row(target: AddTarget, icon: Int) {
        val wrapper = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL; visibility = View.GONE }
        val view = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            minimumHeight = look.px(64f)
            setPadding(look.px(20f), look.px(10f), look.px(20f), look.px(10f))
            background = look.chatRipple(null)
            isFocusable = true
            setOnClickListener { open(target) }
            if (target == AddTarget.INTERNET) accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
            val words = LinearLayout(context).apply {
                orientation = LinearLayout.VERTICAL
                addView(titleText(look.ink))
                addView(bodyText(look.soft))
            }
            addView(words, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f).apply { marginEnd = look.px(12f) })
            addView(ImageView(context).apply {
                setImageResource(icon)
                imageTintList = ColorStateList.valueOf(look.soft)
                importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
            }, LinearLayout.LayoutParams(look.px(20f), look.px(20f)))
        }
        wrapper.addView(look.internetRule(this), LinearLayout.LayoutParams(MATCH_PARENT, 1.coerceAtLeast(look.px(1f))))
        wrapper.addView(view)
        rows[target] = wrapper
        column.addView(wrapper)
    }

    private fun bind(view: LinearLayout, item: AddPersonRow) {
        view.visibility = View.VISIBLE
        if (view.tag == item) return
        view.tag = item
        view.contentDescription = item.description
        when (item.target) {
            AddTarget.TOGETHER, AddTarget.FAR_APART -> {
                val words = view.getChildAt(1) as LinearLayout
                (words.getChildAt(0) as TextView).text = item.title
                (words.getChildAt(1) as TextView).apply {
                    text = item.text
                    setTextColor(if (item.target == AddTarget.TOGETHER) look.onLive else look.soft)
                }
            }
            AddTarget.REQUESTS -> (view.getChildAt(0) as TextView).text = item.title
            else -> {
                val words = view.getChildAt(0) as LinearLayout
                (words.getChildAt(0) as TextView).text = item.title
                (words.getChildAt(1) as TextView).apply {
                    text = item.text
                    setTextColor(if (item.tone == Tone.ATTENTION) look.wait else look.soft)
                }
            }
        }
    }

    private fun open(target: AddTarget) {
        action++
        inviteDeadline = null
        resumeInvite = false
        when (target) {
            AddTarget.TOGETHER -> startActivity(Intent(this, TogetherActivity::class.java))
            AddTarget.FAR_APART -> awaitInvite()
            AddTarget.REQUESTS -> startActivity(Intent(this, InternetRequestsActivity::class.java))
            AddTarget.GOT_INVITE -> gotInvite()
            AddTarget.INVITES -> activeInvites(model.data.rows("invites"), ::refresh)
            AddTarget.INTERNET -> startActivity(Intent(this, InternetSettingsActivity::class.java))
        }
    }

    /** One tap reads the clipboard and checks a card or invite there; with nothing usable, the paste sheet opens. */
    private fun gotInvite() {
        val clip = getSystemService(ClipboardManager::class.java).primaryClip
        val text = clip?.takeIf { it.itemCount > 0 }?.getItemAt(0)?.coerceToText(this)?.toString()?.trim()
        val usable = text?.takeIf {
            inviteToken(it) != null || InviteLink.inMessage(it) != null || it.startsWith(QrFrameDecoder.CARD_PREFIX)
        }
        if (usable != null) dialogs.check(usable) else dialogs.showAdd()
    }

    private fun awaitInvite(tapped: Boolean = true) {
        if (!active || launching) return
        mayStart = tapped
        inviteDeadline = SystemClock.elapsedRealtime() + 30_000
        refresh()
    }

    private fun continueInvite(deadline: Long) {
        val stopped = model.state == "stopped"
        // Internet chat is on but Pathweft is not: start it once per tap, then wait for it like for internet chat.
        if (stopped && mayStart && !pathweftStarting() && !NodeController.running) {
            mayStart = false
            if (startIfStopped()) resumeInvite = true
        }
        val state = if (stopped && (NodeController.running || pathweftStarting())) "starting" else model.state
        // Right after this screen started Pathweft, Android has not reported the network a few seconds later.
        // Counted from the start of the service, not from the questions before it.
        val settling = startAskedAt != 0L && SystemClock.elapsedRealtime() - maxOf(startAskedAt, start.startedAt) < 15_000
        when (inviteStep(state, SystemClock.elapsedRealtime() >= deadline, settling)) {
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
                val reason = if (stopped) start.notice ?: getString(R.string.internet_start) else internetLabel(model)
                Toast.makeText(this, getString(R.string.add_person_retry, reason), Toast.LENGTH_LONG).show()
            }
        }
        inviteDeadline = null
        resumeInvite = false
    }

    override fun onRequestPermissionsResult(code: Int, permissions: Array<out String>, results: IntArray) {
        if (start.onPermissionResult(code, permissions, results)) return
        super.onRequestPermissionsResult(code, permissions, results)
    }

    companion object {
        /** Extra: start Pathweft when the screen opens (the first-run guide). */
        const val START = "start"
    }
}
