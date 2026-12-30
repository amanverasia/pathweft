package org.estudely.pathweft

import android.app.Activity
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.view.Gravity
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.widget.LinearLayout
import android.widget.TextView
import android.widget.Toast

/**
 * Nearby settings, behind the three dots of the channel (section F): the name here, the quiet notice,
 * who is blocked, and the rules. There is no switch for passing on, and no "ask to chat" row yet.
 */
class NearbySettingsActivity : Activity() {
    private val handler = Handler(Looper.getMainLooper())
    private val texts by lazy { ResourceNearbyTexts(resources) }
    private lateinit var look: Look
    private lateinit var nameValue: TextView
    private lateinit var blockedValue: TextView
    private lateinit var nameRow: LinearLayout
    private lateinit var asksRow: LinearLayout
    private lateinit var asksPill: PillSwitch
    private lateinit var asksHint: TextView
    private lateinit var nearbyPill: PillSwitch
    private lateinit var nearbyHint: TextView
    /** Whether the node's first answer has come; until then the name row shows the loading words. */
    private var answeredOnce = false
    private var togglingAsks = false
    private var node: NearbyNode = NearbyNodes.get()
    private var status: NearbyStatus? = null
    private var blocked: List<NearbyBlocked> = emptyList()
    private var active = false
    private var generation = 0
    private var fetchedAt = 0L
    private var fetching = false

    private val tick = object : Runnable {
        override fun run() {
            if (!active) return
            if (!fetching && SystemClock.elapsedRealtime() - fetchedAt >= READ_MS) fetch()
            handler.postDelayed(this, TICK_MS)
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        NodeController.initialize(this)
        node = NearbyNodes.get()
        look = Look(this)
        val frame = pageScreen(look, texts.text(NearbyMsg.SETTINGS_TITLE), R.id.nearby_root)
        val content = frame.content

        fun row(title: Int, value: TextView, click: (() -> Unit)?): LinearLayout = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            minimumHeight = look.px(60f)
            gravity = Gravity.CENTER_VERTICAL
            setPadding(look.px(20f), look.px(10f), look.px(20f), look.px(10f))
            if (click != null) {
                background = look.chatRipple(null)
                isClickable = true
                isFocusable = true
                setOnClickListener { click() }
            }
            addView(look.label(17.5f, look.ink, look.semibold).apply { setText(title) })
            addView(value)
        }

        // The Nearby switch (D-122): saved here, carried into every node start, and a running
        // node starts again with it through the ordinary switch path (private mail is kept).
        nearbyHint = look.label(15.5f, look.soft)
        nearbyPill = PillSwitch(this, look).apply {
            id = R.id.nearby_switch
            isClickable = false
            isFocusable = false
            importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
        }
        val switchRow = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            minimumHeight = look.px(60f)
            gravity = Gravity.CENTER_VERTICAL
            setPadding(look.px(20f), look.px(10f), look.px(20f), look.px(10f))
            background = look.chatRipple(null)
            isClickable = true
            isFocusable = true
            val words = LinearLayout(context).apply {
                orientation = LinearLayout.VERTICAL
                addView(look.label(17.5f, look.ink, look.semibold).apply { setText(R.string.nearby_title) })
                addView(nearbyHint)
            }
            addView(words, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f))
            addView(nearbyPill, LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply {
                topMargin = -look.px(8f); bottomMargin = -look.px(8f)
            })
            setOnClickListener { setNearbyOn(!NearbyPrefs.nearbyOn(this@NearbySettingsActivity)) }
        }
        content.addView(switchRow)

        nameValue = look.label(15.5f, look.soft).apply { setLineSpacing(0f, 1.1f) }
        nameRow = row(R.string.nearby_your_name, nameValue) { changeName() }
        content.addView(nameRow)

        // "Let people ask to chat" switch (on by default; hidden on an older node or when Nearby is off).
        asksHint = look.label(15.5f, look.soft).apply { importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO }
        asksPill = PillSwitch(this, look).apply {
            id = R.id.nearby_asks_switch
            isClickable = false
            isFocusable = false
            importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
        }
        asksRow = object : LinearLayout(this) {
            @Suppress("DEPRECATION")
            override fun onInitializeAccessibilityNodeInfo(info: android.view.accessibility.AccessibilityNodeInfo) {
                super.onInitializeAccessibilityNodeInfo(info)
                info.className = "android.widget.Switch"
                info.isCheckable = true
                info.isChecked = asksPill.checked
            }
        }.apply {
            orientation = LinearLayout.HORIZONTAL
            minimumHeight = look.px(60f)
            gravity = Gravity.CENTER_VERTICAL
            setPadding(look.px(20f), look.px(10f), look.px(20f), look.px(10f))
            background = look.chatRipple(null)
            isClickable = true
            isFocusable = true
            visibility = View.GONE
            val words = LinearLayout(context).apply {
                orientation = LinearLayout.VERTICAL
                addView(look.label(17.5f, look.ink, look.semibold).apply {
                    setText(R.string.nearby_asks_allowed)
                    importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
                })
                addView(asksHint)
            }
            addView(words, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f))
            addView(asksPill, LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply {
                topMargin = -look.px(8f); bottomMargin = -look.px(8f)
            })
            setOnClickListener { toggleAsksAllowed() }
        }
        content.addView(asksRow)

        // No notifications row yet: the notice comes later from the service, with its permission
        // request, and the code stays unused behind NearbyNotify.ENABLED (review item 6).

        blockedValue = look.label(15.5f, look.soft)
        content.addView(row(R.string.nearby_blocked, blockedValue) { showBlocked() })

        val rulesValue = look.label(15.5f, look.soft).apply { setText(R.string.nearby_rules_sub) }
        content.addView(row(R.string.nearby_rules, rulesValue) {
            dialogs += showNearbyRules(look, texts)
        })

        whileOn = listOf(
            look.pageNote(this, texts.text(NearbyMsg.PASSING_ON)).apply { setPadding(look.px(20f), look.px(14f), look.px(20f), look.px(4f)) },
            look.pageNote(this, texts.text(NearbyMsg.STAY_6H)))
        whileOn.forEach { content.addView(it) }
        render()
    }

    /** What the phone does and keeps for Nearby: only true while Nearby is on. */
    private var whileOn: List<View> = emptyList()

    private val dialogs = mutableListOf<android.app.Dialog>()

    override fun onResume() {
        super.onResume()
        active = true
        generation++
        fetchedAt = 0
        render()
        handler.post(tick)
    }

    override fun onPause() {
        active = false
        generation++
        fetching = false
        handler.removeCallbacks(tick)
        super.onPause()
    }

    override fun onConfigurationChanged(newConfig: android.content.res.Configuration) {
        super.onConfigurationChanged(newConfig)
        resizeNearbyDialogs()
    }

    override fun onDestroy() {
        dismissNearbyDialogs()
        dialogs.forEach { runCatching { it.dismiss() } }
        super.onDestroy()
    }

    private fun fetch() {
        if (!active) return
        if (!NodeController.running && NearbyNodes.override == null) return
        fetchedAt = SystemClock.elapsedRealtime()
        val seq = generation
        fetching = true
        node.status { answer ->
            runOnUiThread {
                if (seq != generation || !active) return@runOnUiThread
                answeredOnce = true
                if (answer is NearbyAnswer.Ok) status = answer.value
                node.blocked { list ->
                    runOnUiThread {
                        fetching = false
                        if (seq != generation || !active) return@runOnUiThread
                        if (list is NearbyAnswer.Ok) blocked = list.value
                        render()
                    }
                }
            }
        }
    }

    private fun setNearbyOn(on: Boolean) {
        NearbyPrefs.setNearbyOn(this, on)
        if (!on) {
            status = null
            blocked = emptyList()
            answeredOnce = false
            NearbyAskNotify.clear(this)
        }
        try {
            NodeController.setSwitch(NodeSwitches.NEARBY, on) {}
        } catch (_: java.util.concurrent.RejectedExecutionException) {
            // Busy: the saved choice still rides along on the next start.
        }
        fetchedAt = 0
        render()
        fetch()
    }

    private fun toggleAsksAllowed() {
        val current = status ?: return
        if (!current.asksSupported || togglingAsks) return
        val next = !current.asksAllowed
        togglingAsks = true
        node.setAsksAllowed(next) { answer ->
            runOnUiThread {
                togglingAsks = false
                if (!active) return@runOnUiThread
                // Not saved: the switch holds all the same.
                val notSaved = answer is NearbyAnswer.Failed && answer.error == NearbyError.NOT_SAVED
                if (notSaved) Toast.makeText(this@NearbySettingsActivity,
                    texts.text(NearbyMsg.ASK_NOT_SAVED), Toast.LENGTH_LONG).show()
                when (if (notSaved) NearbyAnswer.Ok(next) else answer) {
                    is NearbyAnswer.Ok -> {
                        val allowed = if (notSaved) next else (answer as NearbyAnswer.Ok).value
                        status = status?.copy(asksAllowed = allowed)
                        if (!allowed) NearbyAskNotify.clear(this@NearbySettingsActivity)
                        fetchedAt = 0
                        render()
                        fetch()
                    }
                    is NearbyAnswer.Failed -> {
                        Toast.makeText(this@NearbySettingsActivity, texts.text(NearbyMsg.TRY_AGAIN), Toast.LENGTH_SHORT).show()
                        render()
                    }
                }
            }
        }
    }

    private fun render() {
        if (!::nameValue.isInitialized) return
        val on = NearbyPrefs.nearbyOn(this)
        val networkOff = !NodeController.running && NearbyNodes.override == null
        nearbyPill.checked = on
        nearbyHint.text = texts.text(when {
            !on -> NearbyMsg.OFF_HINT
            networkOff -> NearbyMsg.OFF // On, but nobody can reach this phone until Pathweft runs.
            else -> NearbyMsg.ON_HINT
        })
        // With Nearby off there is no name to change; the switch row stays, to turn it on again.
        nameRow.visibility = if (on) View.VISIBLE else View.GONE
        whileOn.forEach { it.visibility = if (on) View.VISIBLE else View.GONE }
        val asksSupported = on && status?.asksSupported == true
        asksRow.visibility = if (asksSupported) View.VISIBLE else View.GONE
        if (asksSupported) {
            val allowed = status?.asksAllowed == true
            asksPill.checked = allowed
            val hint = texts.text(if (allowed) NearbyMsg.ASKS_ALLOWED_ON else NearbyMsg.ASKS_ALLOWED_OFF)
            asksHint.text = hint
            asksRow.contentDescription = texts.text(NearbyMsg.ASKS_ALLOWED) + ". " + hint
            if (android.os.Build.VERSION.SDK_INT >= 30) {
                asksRow.stateDescription = texts.text(if (allowed) NearbyMsg.ASK_STATE_ON else NearbyMsg.ASK_STATE_OFF)
            }
        }
        val name = status?.name
        nameValue.text = when {
            status == null && !answeredOnce && networkOff -> texts.text(NearbyMsg.OFF)
            status == null && !answeredOnce -> texts.text(NearbyMsg.LOADING)
            name.isNullOrEmpty() -> texts.text(NearbyMsg.NAME_NOT_SET)
            else -> texts.text(NearbyMsg.NAME_TODAY, name, status?.signs.orEmpty())
        }
        blockedValue.text = when {
            networkOff -> texts.text(NearbyMsg.OFF)
            blocked.isEmpty() -> texts.text(NearbyMsg.BLOCKED_NONE)
            else -> texts.plural(NearbyPlural.BLOCKED_NAMES, blocked.size, blocked.size)
        }
    }

    private fun changeName() {
        if (!NodeController.running && NearbyNodes.override == null) {
            Toast.makeText(this, texts.text(NearbyMsg.OFF), Toast.LENGTH_SHORT).show()
            return
        }
        dialogs += showNearbyNameChange(look, texts, status?.name.orEmpty(), actions) {
            fetchedAt = 0; fetch()
        }
    }

    private fun showBlocked() {
        if (!NodeController.running && NearbyNodes.override == null) {
            Toast.makeText(this, texts.text(NearbyMsg.OFF), Toast.LENGTH_SHORT).show()
            return
        }
        val column = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(look.px(4f), look.px(8f), look.px(4f), look.px(8f))
        }
        lateinit var dialog: android.app.Dialog
        val close = look.chatButton(this, ButtonStyle.QUIET).apply { setText(R.string.nearby_cancel) }
        dialog = nearbySheet(look, listOf(close)) { sheet ->
            sheet.addView(look.label(20f, look.ink, look.bold).apply { text = texts.text(NearbyMsg.BLOCKED) })
            if (blocked.isEmpty()) {
                sheet.addView(look.label(15.5f, look.soft).apply { text = texts.text(NearbyMsg.BLOCKED_NONE) })
            } else blocked.forEach { person ->
                val line = LinearLayout(this@NearbySettingsActivity).apply {
                    // The name gets the whole width of its own line, so a long name is not cut to "A…";
                    // the signs chip and Unblock go under it.
                    orientation = LinearLayout.VERTICAL
                    minimumHeight = look.px(60f)
                    setPadding(0, look.px(6f), 0, look.px(6f))
                    addView(look.label(16f, look.ink, look.semibold).apply {
                        text = NearbySafe.name(person.name, texts.text(NearbyMsg.SOMEONE))
                    })
                    val below = LinearLayout(context).apply {
                        gravity = Gravity.CENTER_VERTICAL
                        // The signs stand in their own chip, never cut off.
                        if (person.signs.isNotEmpty()) addView(look.signsChip(this@NearbySettingsActivity, person.signs),
                            LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT))
                        addView(View(context), LinearLayout.LayoutParams(0, 0, 1f))
                    }
                    addView(below)
                    val unblock = look.chatButton(this@NearbySettingsActivity, ButtonStyle.QUIET).apply {
                        setText(R.string.nearby_unblock)
                        setOnClickListener {
                            node.unblock(person.author) { answer ->
                                runOnUiThread {
                                    val notSaved = answer is NearbyAnswer.Failed && answer.error == NearbyError.NOT_SAVED
                                    if (notSaved) Toast.makeText(this@NearbySettingsActivity,
                                        texts.text(NearbyMsg.UNBLOCK_NOT_SAVED), Toast.LENGTH_LONG).show()
                                    if (answer is NearbyAnswer.Ok || notSaved) {
                                        blocked = blocked.filterNot { it.author == person.author }
                                        dialog.dismiss()
                                        fetchedAt = 0; fetch()
                                    } else Toast.makeText(this@NearbySettingsActivity,
                                        texts.text(NearbyMsg.TRY_AGAIN), Toast.LENGTH_SHORT).show()
                                }
                            }
                        }
                    }
                    below.addView(unblock, LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { marginStart = look.px(10f) })
                }
                sheet.addView(line)
            }
        }
        close.setOnClickListener { dialog.dismiss() }
        dialogs += dialog
        dialog.show()
    }

    private val actions = object : NearbyActions {
        override fun openPerson(line: NearbyMessageLine) = Unit
        override fun copy(text: String) = Unit
        override fun report(line: NearbyMessageLine) = Unit
        override fun block(author: String, done: (Boolean) -> Unit) {
            node.block(author) { answer ->
                runOnUiThread {
                    val notSaved = answer is NearbyAnswer.Failed && answer.error == NearbyError.NOT_SAVED
                    if (notSaved) Toast.makeText(this@NearbySettingsActivity,
                        texts.text(NearbyMsg.BLOCK_NOT_SAVED), Toast.LENGTH_LONG).show()
                    done(answer is NearbyAnswer.Ok || notSaved)
                }
            }
        }
        override fun confirmBlock(line: NearbyMessageLine) = Unit
        override fun contactWarning(name: String): String? = null
        override fun agreeRules(name: String, done: (NearbyError?) -> Unit) {
            node.setName(name) { answer ->
                when (answer) {
                    is NearbyAnswer.Ok -> { NearbyPrefs.agreeRules(this@NearbySettingsActivity); done(null) }
                    is NearbyAnswer.Failed -> done(answer.error)
                }
            }
        }
        override fun changeName(name: String, done: (NearbyError?) -> Unit) {
            node.setName(name) { answer ->
                when (answer) {
                    is NearbyAnswer.Ok -> done(null)
                    is NearbyAnswer.Failed -> done(answer.error)
                }
            }
        }
        override fun openTerms() = TermsDialogs(this@NearbySettingsActivity).showTerms()
        override fun seenNewDay() { node.seenNewDay {} }
        override fun sendReport(report: NearbyReport, extra: String, blockAfter: Boolean, mailStarted: () -> Unit,
                                done: (Boolean) -> Unit) = done(false)
    }

    private companion object {
        const val TICK_MS = 1_000L
        const val READ_MS = 3_000L
    }
}
