package org.estudely.pathweft

import android.app.Activity
import android.app.AlertDialog
import android.content.Context
import android.os.Build
import android.view.accessibility.AccessibilityNodeInfo
import android.content.res.ColorStateList
import android.os.Bundle
import android.text.format.DateUtils
import android.view.Gravity
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import android.widget.Toast
import org.json.JSONObject

internal fun Activity.internetLabel(model: InternetModel): String {
    model.label?.let { return getString(INTERNET_STRINGS.getValue(it)) }
    val count = model.relays.count { it.optBoolean("in_use") }
    return resources.getQuantityString(R.plurals.internet_on, count, count)
}

internal fun relative(seconds: Long) = DateUtils.getRelativeTimeSpanString(seconds * 1000L,
    System.currentTimeMillis(), DateUtils.MINUTE_IN_MILLIS)

internal fun Activity.notice(id: Int) = Toast.makeText(this, id, Toast.LENGTH_LONG).show()
internal fun Activity.notice(message: CharSequence) = Toast.makeText(this, message, Toast.LENGTH_LONG).show()

internal fun Activity.internetCall(command: String, payload: JSONObject = JSONObject(), failed: () -> Unit = {},
    done: (JSONObject) -> Unit) {
    NodeController.internetAsk(command, payload) { reply ->
        ifOpen {
            if (reply.optBoolean("ok")) done(reply.getJSONObject("result"))
            else {
                failed()
                notice(internetError(reply.optString("error")))
            }
        }
    }
}

/** The frame of an internet page (design 2): [PathweftNetworkTheme], the head of the person page, and a scrolling column. */
internal abstract class InternetPage : Activity() {
    lateinit var look: Look
    lateinit var head: PersonHead
    lateinit var column: LinearLayout
    lateinit var scroll: ScrollView
    /** What the back arrow does; a page with its own list assigns this before it draws. */
    var headBack: () -> Unit = { finish() }

    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        NodeController.initialize(this)
        look = Look(this)
        head = PersonHead(this, look, back = { headBack() }, more = null)
        column = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(0, 0, 0, look.px(24f))
        }
        val root = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(look.ground)
            addView(head, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
            scroll = ScrollView(this@InternetPage).apply { addView(column) }
            addView(scroll, LinearLayout.LayoutParams(MATCH_PARENT, 0, 1f))
        }
        setScreen(root)
    }

    fun setHeadTitle(id: Int) { head.title.setText(id) }
}

/**
 * The Advanced header: one button for TalkBack, with its collapsed or expanded state from string
 * resources as the state description, instead of the English word "button" written out in code.
 */
private class AdvancedRow(context: Context) : LinearLayout(context) {
    var stateWord: String? = null
    override fun onInitializeAccessibilityNodeInfo(info: AccessibilityNodeInfo) {
        super.onInitializeAccessibilityNodeInfo(info)
        info.className = "android.widget.Button"
        info.isClickable = true
        if (Build.VERSION.SDK_INT >= 30) info.stateDescription = stateWord
    }
}

internal class InternetSettingsActivity : InternetPage() {
    private val refreshTimes = mutableListOf<() -> Unit>()
    private var last = ""
    private var active = false
    private var reading = false
    /** The owner's Advanced choice, kept across rotation; null until they toggle it. */
    private var advancedChoice: Boolean? = null
    private var current: InternetModel? = null
    /** The items the page currently shows, so a status that changes nothing visible does not rebuild it. */
    private var shownItems: List<InternetPageItem> = emptyList()
    // The next poll is scheduled when the last one returns, so a slow worker
    // cannot fill the shared queue with status reads.
    private val tick = Runnable { if (active) read() }

    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        CheckPrefs.init(this)
        if (state?.containsKey("advanced") == true) advancedChoice = state.getBoolean("advanced")
        setHeadTitle(R.string.settings_internet)
    }

    override fun onSaveInstanceState(out: Bundle) {
        super.onSaveInstanceState(out)
        advancedChoice?.let { out.putBoolean("advanced", it) }
    }

    override fun onResume() {
        super.onResume()
        active = true
        refresh()
    }
    private fun refresh() { if (!reading) read() }
    override fun onPause() {
        active = false
        column.removeCallbacks(tick)
        super.onPause()
    }
    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (hasFocus) InviteClipboard.expire(this)
    }

    private fun read() {
        InviteClipboard.expire(this)
        reading = true
        column.removeCallbacks(tick)
        NodeController.internetAsk("internet_status") { reply ->
            ifOpen {
                reading = false
                if (active) column.postDelayed(tick, 2000)
                val result = reply.optJSONObject("result")
                if (!reply.optBoolean("ok") || result == null) {
                    val error = internetError(reply.optString("error"))
                    if (last != "error:$error") {
                        last = "error:$error"
                        refreshTimes.clear()
                        shownItems = emptyList()
                        column.removeAllViews()
                        setHeadTitle(R.string.settings_internet)
                        column.addView(look.internetRunning(look.wait).apply {
                            text = getString(error)
                            setPadding(look.px(20f), look.px(12f), look.px(20f), look.px(12f))
                            accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
                        })
                    }
                    return@ifOpen
                }
                val running = NodeController.running || PathweftService.active
                val offlineOn = if (running) false else CheckPrefs.internetOfflineOn(NodeController.internetDirectory())
                // Ignore unrelated chat traffic so it cannot reset TalkBack focus.
                val visible = JSONObject(result.toString()).apply {
                    remove("messages")
                    remove("contacts")
                    put("_offline_on", offlineOn)
                }.toString()
                if (visible != last) {
                    last = visible
                    render(InternetModel(result), offlineOn)
                } else refreshTimes.forEach { it() }
            }
        }
    }

    /** One relay's line under its host, with the checked age kept fresh by [refreshTimes]. */
    private fun relayDetail(model: InternetModel, row: JSONObject): Pair<String, String> {
        val custom = row.optString("source") == "custom"
        val tag = getString(if (custom) R.string.internet_custom else R.string.internet_default)
        val verdict = model.verdict(row)
        val retry = model.retryText(row)
        val result = if (verdict == InternetMsg.OPEN) {
            val checked = row.optLong("checked_at")
            val age = when (relayAge(checked, System.currentTimeMillis() / 1000)) {
                RelayAge.UNKNOWN -> null
                RelayAge.JUST_NOW -> getString(R.string.internet_just_now)
                RelayAge.OLDER -> relative(checked)
            }
            if (age == null) getString(R.string.internet_passed)
            else getString(if (retry != null) R.string.internet_last_pass else R.string.internet_open, age)
        } else getString(INTERNET_STRINGS.getValue(verdict))
        val warning = retry?.let { getString(it) }
        val detail = listOfNotNull(tag, result, warning).joinToString(" · ")
        val spoken = listOfNotNull(row.getString("host"), if (custom) tag else getString(R.string.internet_default_voice),
            result.replace(" · ", ", "), warning).joinToString(", ")
        return detail to spoken
    }

    private fun render(model: InternetModel, offlineOn: Boolean) {
        current = model
        setHeadTitle(R.string.settings_internet)
        fun change(command: String, body: JSONObject) = internetChange(command, body, ::refresh)
        fun configure(key: String, value: Boolean) = change("internet_configure", JSONObject().put(key, value))
        fun toggleInternet(on: Boolean) {
            CheckPrefs.saveInternetChoice(on)
            last = ""
            configure("enabled", on)
        }
        val relays = model.relays.map { row ->
            val (detail, _) = relayDetail(model, row)
            InternetRelayInput(row.getString("host"), row.getString("url"), detail,
                row.optString("source") == "custom", model.verdict(row))
        }
        val running = NodeController.running || PathweftService.active
        val rowState = SettingsModel.resolveInternetState(
            running = running,
            model = model,
            liveLabel = internetLabel(model),
            stoppedLabel = getString(R.string.internet_stopped),
            offlineOn = { offlineOn },
        )
        val effectiveState = if (!model.enabled && rowState.on) "stopped" else model.state
        val input = InternetPageInput(
            enabled = rowState.on, state = effectiveState, stateText = rowState.text,
            attention = rowState.attention, needsEnrollment = model.state == "needs_enrollment",
            customOnly = model.data.optBoolean("custom_only"),
            relays = relays, advancedOpen = advancedChoice)
        val texts = ResourceInternetPageTexts(resources)
        val built = InternetPageModel.build(input, texts)
        // Nothing visible changed (for example a relay was checked again within the same minute): keep the page,
        // its scroll position and TalkBack focus exactly as they are, and only refresh the checked ages.
        if (built == shownItems && column.childCount > 0) {
            refreshTimes.forEach { it() }
            return
        }
        shownItems = built
        val scrollY = scroll.scrollY
        refreshTimes.clear()
        column.removeAllViews()
        var advancedBox: LinearLayout? = null
        var chevronView: ImageView? = null
        var headerRow: AdvancedRow? = null
        var expandedNow = false
        fun applyAdvanced() {
            advancedBox?.visibility = if (expandedNow) View.VISIBLE else View.GONE
            chevronView?.rotation = if (expandedNow) -90f else 90f
            val word = getString(if (expandedNow) R.string.internet_expanded else R.string.internet_collapsed)
            headerRow?.stateWord = word
            headerRow?.contentDescription = if (Build.VERSION.SDK_INT >= 30) {
                listOf(getString(R.string.internet_advanced), getString(R.string.internet_advanced_text)).joinToString(", ")
            } else {
                listOf(getString(R.string.internet_advanced), getString(R.string.internet_advanced_text), word).joinToString(", ")
            }
            if (Build.VERSION.SDK_INT >= 30) headerRow?.stateDescription = word
        }
        fun target(): android.view.ViewGroup = advancedBox ?: column
        for (item in built) when (item) {
            is InternetPageItem.Switch -> {
                val block = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
                block.addView(look.internetSwitchRow(this, item.title, item.text, item.on) { toggleInternet(it) })
                block.addView(look.internetRunning(when (item.tone) {
                    InternetPageTone.LIVE -> look.live
                    InternetPageTone.ATTENTION -> look.wait
                    InternetPageTone.SOFT -> look.soft
                }, font = if (item.tone == InternetPageTone.SOFT) look.text else look.semibold).apply {
                    text = item.stateText
                    setPadding(look.px(20f), 0, look.px(20f), look.px(12f))
                    accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
                })
                column.addView(block)
            }
            is InternetPageItem.SetupAgain -> {
                val card = LinearLayout(this).apply {
                    orientation = LinearLayout.VERTICAL
                    background = look.internetRounded(look.waitTint)
                    setPadding(look.px(16f), look.px(14f), look.px(16f), look.px(14f))
                }
                card.addView(look.internetRunning(look.ink).apply { text = item.text })
                card.addView(look.internetFilledButton(this, item.button, attention = true) { reset(true) },
                    LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { topMargin = look.px(10f) })
                column.addView(card, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply {
                    setMargins(look.px(20f), look.px(4f), look.px(20f), look.px(12f))
                })
            }
            is InternetPageItem.RelaysSee -> {
                column.addView(look.internetFact(this, item.title, item.text))
                column.addView(look.internetTextButton(this, item.link, look.live) {
                    showInternetExplanation()
                }.apply {
                    gravity = Gravity.CENTER_VERTICAL
                    setPadding(look.px(20f), 0, look.px(20f), 0)
                    minimumHeight = look.px(48f)
                }, LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { bottomMargin = look.px(6f) })
            }
            is InternetPageItem.AdvancedHeader -> {
                column.addView(look.internetRule(this), LinearLayout.LayoutParams(MATCH_PARENT, 1.coerceAtLeast(look.px(1f))))
                expandedNow = item.expanded
                val box = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
                advancedBox = box
                val row = AdvancedRow(this).apply {
                    gravity = Gravity.CENTER_VERTICAL
                    minimumHeight = look.px(64f)
                    setPadding(look.px(20f), look.px(10f), look.px(20f), look.px(10f))
                    background = look.internetPressed(null)
                    isClickable = true
                    isFocusable = true
                    val words = LinearLayout(context).apply {
                        orientation = LinearLayout.VERTICAL
                        addView(look.internetTitle().apply { text = item.title })
                        addView(look.internetRunning(look.soft).apply { text = item.text })
                    }
                    addView(words, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f).apply { marginEnd = look.px(18f) })
                    val chevron = ImageView(context).apply {
                        setImageResource(R.drawable.ic_settings_chevron)
                        imageTintList = ColorStateList.valueOf(look.soft)
                        importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
                        rotation = if (item.expanded) -90f else 90f
                    }
                    chevronView = chevron
                    addView(chevron, LinearLayout.LayoutParams(look.px(20f), look.px(20f)))
                    setOnClickListener {
                        // Show or hide in place: scroll position and TalkBack focus stay on this row.
                        expandedNow = !expandedNow
                        advancedChoice = expandedNow
                        applyAdvanced()
                    }
                }
                headerRow = row
                applyAdvanced()
                column.addView(row)
                column.addView(box)
            }
            is InternetPageItem.RelaysCaption -> {
                target().addView(look.label(15.5f, look.soft).apply {
                    text = item.text
                    setPadding(look.px(20f), look.px(13f), look.px(20f), look.px(4f))
                })
            }
            is InternetPageItem.Relay -> {
                val row = model.relays.first { it.getString("url") == item.url }
                val view = look.internetFact(this, item.host, item.detail, description = relayDetail(model, row).second, onClick = {
                    val dialog = AlertDialog.Builder(this).setTitle(item.host).setMessage(item.url)
                        .setPositiveButton(R.string.internet_check) { _, _ ->
                            internetCall("internet_relay_check", JSONObject().put("url", item.url)) { refresh() }
                        }.setNegativeButton(android.R.string.cancel, null)
                    if (item.custom) dialog.setNeutralButton(R.string.internet_remove) { _, _ ->
                        change("internet_relay_remove", JSONObject().put("url", item.url))
                    }
                    dialog.show()
                })
                // The detail text is the fact's second line, its body the one TalkBack stop; the refresh keeps
                // the checked age and the spoken text fresh without rebuilding the page.
                val body = view.getChildAt(1) as LinearLayout
                val detailView = body.getChildAt(1) as TextView
                fun updateLabel() {
                    val (detail, spoken) = relayDetail(model, row)
                    if (detailView.text.toString() != detail) detailView.text = detail
                    body.contentDescription = spoken
                }
                updateLabel()
                if (model.verdict(row) == InternetMsg.OPEN) refreshTimes.add(::updateLabel)
                else detailView.accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
                target().addView(view)
            }
            is InternetPageItem.OnlyRelays -> {
                target().addView(look.internetRule(this), LinearLayout.LayoutParams(MATCH_PARENT, 1.coerceAtLeast(look.px(1f))))
                target().addView(look.internetSwitchRow(this, item.title, item.text, item.on) { configure("custom_only", it) })
            }
            is InternetPageItem.AddRelay -> {
                val row = InternetButtonRow(this).apply {
                    gravity = Gravity.CENTER_VERTICAL
                    minimumHeight = look.px(56f)
                    setPadding(look.px(20f), look.px(8f), look.px(20f), look.px(8f))
                    background = look.internetPressed(null)
                    isClickable = true
                    isFocusable = true
                    addView(look.internetTitle().apply { text = item.title; importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO },
                        LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f))
                    addView(ImageView(context).apply {
                        setImageResource(R.drawable.ic_plus)
                        imageTintList = ColorStateList.valueOf(look.ink)
                        importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
                    }, LinearLayout.LayoutParams(look.px(20f), look.px(20f)))
                    contentDescription = item.title
                    setOnClickListener {
                        val field = android.widget.EditText(this@InternetSettingsActivity).apply { setHint(R.string.internet_url) }
                        AlertDialog.Builder(this@InternetSettingsActivity).setTitle(R.string.internet_add)
                            .setMessage(R.string.internet_trust).setView(field)
                            .setPositiveButton(R.string.internet_add) { _, _ ->
                                change("internet_relay_add", JSONObject().put("url", field.text.toString().trim()))
                            }.setNegativeButton(android.R.string.cancel, null).show()
                    }
                }
                target().addView(look.internetRule(this), LinearLayout.LayoutParams(MATCH_PARENT, 1.coerceAtLeast(look.px(1f))))
                target().addView(row)
            }
            is InternetPageItem.Forget -> {
                // The fact already carries its line: one line only above Forget internet setup.
                val view = look.internetFact(this, item.title, item.text, look.wait, onClick = {
                    AlertDialog.Builder(this).setTitle(R.string.internet_forget_title).setMessage(R.string.internet_forget_help)
                        .setPositiveButton(R.string.internet_forget) { _, _ -> reset(false) }
                        .setNegativeButton(android.R.string.cancel, null).show()
                })
                target().addView(view)
            }
        }
        // Even when a change did rebuild the page, keep the scroll position.
        scroll.post { scroll.scrollTo(0, scrollY) }
    }

    private fun reset(enroll: Boolean) {
        CheckPrefs.saveInternetChoice(enroll)
        internetCall("internet_reset", JSONObject().put("enroll", enroll)) {
            last = ""
            shownItems = emptyList()
            refresh()
        }
    }
}
