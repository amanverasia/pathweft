package org.estudely.pathweft

import android.app.Activity
import android.bluetooth.BluetoothAdapter
import android.bluetooth.BluetoothManager
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.text.InputType
import android.text.format.DateFormat
import android.view.Gravity
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.widget.Button
import android.widget.EditText
import android.widget.FrameLayout
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import android.widget.Toast
import java.net.Inet4Address
import java.net.NetworkInterface
import java.time.ZoneId
import java.util.Locale

/**
 * The Nearby channel (section F): public messages from every device in reach, newest at the bottom.
 * While this screen is in front the node is asked every 3 s (the chat screens' rhythm); while it is
 * away nothing is asked. New messages never move the text being read: "N new" goes to the end.
 */
class NearbyActivity : Activity() {
    private val handler = Handler(Looper.getMainLooper())
    private val texts by lazy { ResourceNearbyTexts(resources) }
    private val start by lazy { StartFlow(this) {} }
    private lateinit var look: Look
    private lateinit var subtitle: TextView
    private lateinit var stripBox: LinearLayout
    private lateinit var stripText: TextView
    private lateinit var stripButton: Button
    private lateinit var stateTitle: TextView
    private lateinit var stateText: TextView
    private lateinit var stateButton: Button
    private lateinit var stateBox: LinearLayout
    private lateinit var history: LinearLayout
    private lateinit var scroll: ScrollView
    private lateinit var rows: KeyedRows<NearbyMessageLine>
    private lateinit var newButton: Button
    private lateinit var newRow: LinearLayout
    private lateinit var limitNote: TextView
    private lateinit var composer: LinearLayout
    private lateinit var inputRow: LinearLayout
    private lateinit var input: EditText
    private lateinit var send: Button
    private var stacked: Boolean? = null

    private var node: NearbyNode = NearbyNodes.get()
    private var status: NearbyStatus? = null
    private var known: Boolean? = null
    private var messages: List<NearbyMessage> = emptyList()
    private var lastSeq = 0L
    private var markedSeq = 0L
    private var asks: List<NearbyAskRow> = emptyList()
    private var asksSupported = false
    private var asksLoadedRev = -1L
    private var asksFetchedAt = 0L
    private var fetchingAsks = false
    private var region = NearbyRegion.NONE
    private var looksBluetooth = true
    private var looksWifi = true
    private var shown: NearbyScreen? = null
    private var active = false
    private var fetching = false
    private var generation = 0
    private var fetchedAt = 0L
    private var atBottom = true
    private var bottomSeq: Long? = null
    private var announcedStrip: String? = null
    private val dialogs = mutableListOf<android.app.Dialog>()
    /** When the last status answer arrived, on the monotonic clock: its wait counts down from there. */
    private var statusElapsedMs = 0L
    private var fullNext = true
    private var lastFullAt = 0L
    private var lastNewCount = 0
    private var wifiAt = 0L
    /** What the note above the composer says, by state (never by comparing its text). */
    private enum class Note { NONE, BAD_TEXT, CLOCK }
    private var note = Note.NONE
    private var shownNote = ""
    /** A send is in flight: a second tap (on Send or on "Agree and write") must not send twice. */
    private var sending = false
    /** The text of the send in flight, kept across recreation so its draft cannot be sent twice. */
    private var inFlightText: String? = null
    /** A send was in flight when this screen was recreated; its outcome decides the draft's fate. */
    private var recreateText: String? = null
    /** Whether the clock strip already shows the clock sentence, so the note never repeats it. */
    private var stripIsClock = false
    // Active Ask-to-chat sheet tracking so rotation and dark/font recreation keep sheets & drafts.
    private var openSheetKind: String? = null
    private var openSheetAuthor: String? = null
    private var openSheetName: String? = null
    private var openSheetSigns: String? = null
    private var openSheetRowId: String? = null
    private var openNameHandle: NearbyAskNameHandle? = null
    private var openAgreedHandle: NearbyAskAgreedHandle? = null
    private var restoreSheetState: Bundle? = null

    private fun clearTrackedSheet() {
        openSheetKind = null; openSheetAuthor = null; openSheetName = null
        openSheetSigns = null; openSheetRowId = null
        openNameHandle = null; openAgreedHandle = null
    }

    private val tick = object : Runnable {
        override fun run() {
            if (!active) return
            resolveRecreatedSend()
            val before = region
            updateRegion(wifi = false)
            if (region != before) render() else { updateNote(sendAgainSecondsNow()); updateSendEnabled() }
            val now = SystemClock.elapsedRealtime()
            if (!fetching && now - fetchedAt >= READ_MS) fetch()
            else if (asksSupported && !fetchingAsks && NearbyAskBridge.eventRevision >= 0 &&
                NearbyAskBridge.eventRevision != asksLoadedRev) fetchAsks(generation, force = false)
            handler.postDelayed(this, TICK_MS)
        }
    }

    /** Send's enabled state, from the last screen, the last status and whether a send is in flight. */
    private fun updateSendEnabled() {
        if (!::send.isInitialized) return
        val enabled = shown?.canSend == true && status != null && !sending
        if (send.isEnabled != enabled) {
            send.isEnabled = enabled
            send.alpha = if (enabled) 1f else 0.5f
        }
    }

    /**
     * A send that was in flight across a recreation: once its outcome is known, a sent text's
     * draft is cleared (and read again), a failed send's draft is put back for the person.
     * Until then Send stays disabled, so the text can never go twice.
     */
    private fun resolveRecreatedSend() {
        val text = recreateText ?: return
        if (!::input.isInitialized) return
        when (NearbySendOutcome.forText(text)) {
            NearbySendOutcome.State.PENDING -> {
                sending = true
                updateSendEnabled()
            }
            // UNKNOWN (the app's process ended meanwhile): it may have gone, so it must not go again.
            NearbySendOutcome.State.SENT, NearbySendOutcome.State.UNKNOWN -> {
                recreateText = null
                sending = false
                if (input.text.toString().trimEnd() == text) input.text?.clear()
                fullNext = true
                fetchedAt = 0
                updateSendEnabled()
                if (active) fetch()
            }
            NearbySendOutcome.State.FAILED -> {
                recreateText = null
                sending = false
                if (input.text.isEmpty()) input.setText(text)
                updateSendEnabled()
            }
        }
    }

    private fun sendAgainSecondsNow(): Long {
        val remaining = (status?.nextSendWaitMs ?: 0) - (SystemClock.elapsedRealtime() - statusElapsedMs)
        return if (remaining > 0) (remaining + 999) / 1000 else 0
    }

    /** The note above the composer, by state: the own limit first, then the clock, then a bad text. */
    private fun updateNote(seconds: Long) {
        if (status?.clockOk == true && note == Note.CLOCK) note = Note.NONE
        val text = when {
            seconds > 0 -> texts.plural(NearbyPlural.SEND_AGAIN, seconds.toInt(), seconds)
            // The clock sentence shows once: in the strip when it is there, else here.
            note == Note.CLOCK && !stripIsClock -> texts.text(NearbyMsg.CLOCK_STRIP)
            note == Note.BAD_TEXT -> texts.text(NearbyMsg.BAD_TEXT)
            else -> ""
        }
        if (text != shownNote) {
            shownNote = text
            limitNote.text = text
            limitNote.visibility = if (text.isEmpty()) View.GONE else View.VISIBLE
        }
    }

    /** The "N new" button, announced when the count grows; called from scroll events without a rebuild. */
    private fun showNewCount(count: Int) {
        newRow.visibility = if (count > 0) View.VISIBLE else View.GONE
        if (count > 0) {
            val label = NearbyModel.newLabel(count, texts.text(NearbyMsg.NEW_MANY))
            if (newButton.text.toString() != label) newButton.text = label
            if (count != lastNewCount) newRow.announceForAccessibility(label)
        }
        lastNewCount = count
    }

    private fun newBelowNow(): Int {
        val bottom = bottomSeq ?: return 0
        return messages.count { it.seq > bottom && !NearbySafe.nameEndsWithSigns(it.name) }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        recreateText = savedInstanceState?.getString("nearby_in_flight")
        restoreSheetState = savedInstanceState?.getBundle("nearby_ask_sheet")
        NodeController.initialize(this)
        node = NearbyNodes.get()
        look = Look(this)
        val colors = ChatColors(this)

        val back = ImageView(this).apply {
            id = R.id.page_back
            setImageResource(R.drawable.ic_chats_back)
            imageTintList = android.content.res.ColorStateList.valueOf(look.ink)
            scaleType = ImageView.ScaleType.CENTER
            background = look.chatRipple(null)
            contentDescription = getString(R.string.group_page_back)
            isClickable = true
            isFocusable = true
            setOnClickListener { finish() }
        }
        val title = look.label(23f, look.ink, look.bold).apply { text = texts.text(NearbyMsg.TITLE); look.heading(this) }
        subtitle = look.label(14.5f, look.soft).apply {
            id = R.id.nearby_subtitle
        }
        val menu = ImageView(this).apply {
            id = R.id.nearby_menu
            setImageResource(R.drawable.ic_chat_more)
            imageTintList = android.content.res.ColorStateList.valueOf(look.ink)
            scaleType = ImageView.ScaleType.CENTER
            background = look.chatRipple(null)
            contentDescription = getString(R.string.nearby_settings_title)
            isClickable = true
            isFocusable = true
            setOnClickListener { startActivity(Intent(this@NearbyActivity, NearbySettingsActivity::class.java)) }
        }
        val head = LinearLayout(this).apply {
            gravity = Gravity.CENTER_VERTICAL
            minimumHeight = look.px(66f)
            setPadding(look.px(4f), look.px(4f), look.px(4f), look.px(4f))
            addView(back, LinearLayout.LayoutParams(look.px(48f), look.px(48f)))
            val column = LinearLayout(context).apply {
                orientation = LinearLayout.VERTICAL
                addView(title)
                addView(subtitle)
            }
            addView(column, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f).apply { marginStart = look.px(8f) })
            addView(menu, LinearLayout.LayoutParams(look.px(48f), look.px(48f)))
        }

        stripText = look.label(15f, look.ink).apply { id = R.id.nearby_strip_text; setLineSpacing(0f, 1.1f) }
        stripButton = look.chatButton(this, ButtonStyle.QUIET).apply {
            id = R.id.nearby_strip_button
            setText(R.string.nearby_change_name)
            setOnClickListener { changeNameFromStrip() }
        }
        stripBox = LinearLayout(this).apply {
            id = R.id.nearby_strip
            orientation = LinearLayout.VERTICAL
            background = look.chatShape(look.tint)
            setPadding(look.px(16f), look.px(10f), look.px(16f), look.px(12f))
            addView(stripText)
            addView(stripButton, LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { topMargin = look.px(8f) })
            visibility = View.GONE
        }

        stateTitle = look.label(19f, look.ink, look.bold).apply { id = R.id.nearby_state_title }
        stateText = look.label(15.5f, look.soft).apply { id = R.id.nearby_state_text; setLineSpacing(0f, 1.1f) }
        stateButton = look.chatButton(this, ButtonStyle.GO).apply { id = R.id.nearby_state_button }
        stateBox = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(look.px(20f), look.px(18f), look.px(20f), look.px(10f))
            addView(stateTitle)
            addView(stateText)
            addView(stateButton, LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { topMargin = look.px(10f) })
            visibility = View.GONE
        }
        stateButton.setOnClickListener { stateAction() }

        history = LinearLayout(this).apply {
            id = R.id.nearby_history
            orientation = LinearLayout.VERTICAL
            setPadding(look.px(6f), look.px(10f), look.px(6f), look.px(12f))
        }
        rows = KeyedRows(history, { it.key }, { NearbyMessageRow(this, look, colors, actions) }) { view, line ->
            (view as NearbyMessageRow).bind(line)
        }
        scroll = ScrollView(this).apply {
            id = R.id.nearby_scroll
            isFillViewport = true
            // At most 560 dp wide, also when the screen opens in landscape.
            val width = minOf(resources.displayMetrics.widthPixels, look.px(NearbyModel.LANDSCAPE_MAX_DP.toFloat()))
            addView(history, FrameLayout.LayoutParams(width, WRAP_CONTENT).apply { gravity = Gravity.CENTER_HORIZONTAL })
            setOnScrollChangeListener { _, _, _, _, _ ->
                val nowBottom = !canScrollVertically(1)
                if (!nowBottom && atBottom) bottomSeq = lastSeq
                atBottom = nowBottom
                if (nowBottom) { bottomSeq = null; markReadNow() }
                showNewCount(newBelowNow())
            }
        }

        newButton = look.chatButton(this, ButtonStyle.GO).apply {
            id = R.id.nearby_new_button
            accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
            setOnClickListener {
                atBottom = true; bottomSeq = null
                scroll.post { scroll.scrollTo(0, history.height) }
                markReadNow()
                showNewCount(0)
            }
        }
        newRow = LinearLayout(this).apply {
            gravity = Gravity.END
            setPadding(look.px(16f), look.px(6f), look.px(16f), look.px(6f))
            addView(newButton)
            visibility = View.GONE
        }

        limitNote = look.label(14f, look.wait, look.semibold).apply {
            id = R.id.nearby_limit
            visibility = View.GONE
            setPadding(look.px(16f), look.px(4f), look.px(16f), look.px(2f))
        }
        input = EditText(this).apply {
            id = R.id.nearby_input
            background = look.chatShape(look.ground, 12f)
            setPadding(look.px(15f), look.px(12f), look.px(15f), look.px(12f))
            minHeight = look.px(50f)
            setTextSize(android.util.TypedValue.COMPLEX_UNIT_SP, 16.5f)
            typeface = look.text
            setTextColor(look.ink)
            setHintTextColor(look.soft)
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_CAP_SENTENCES or
                InputType.TYPE_TEXT_FLAG_MULTI_LINE
            maxLines = 4
            gravity = Gravity.CENTER_VERTICAL or Gravity.START
            setHint(texts.text(NearbyMsg.COMPOSER_HINT))
        }
        send = look.chatButton(this, ButtonStyle.GO).apply {
            id = R.id.nearby_send
            setText(R.string.nearby_send_button)
            setOnClickListener { sendNow() }
        }
        inputRow = LinearLayout(this).apply {
            gravity = Gravity.BOTTOM
            isBaselineAligned = false
            addView(input, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f))
            addView(send, LinearLayout.LayoutParams(WRAP_CONTENT, look.px(50f)).apply { marginStart = look.px(10f) })
        }
        composer = LinearLayout(this).apply {
            id = R.id.nearby_composer
            orientation = LinearLayout.VERTICAL
            background = look.chatShape(look.bar)
            setPadding(look.px(14f), look.px(10f), look.px(14f), look.px(10f))
            addView(inputRow)
        }
        val root = LinearLayout(this).apply {
            id = R.id.nearby_root
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(look.ground)
            addView(head)
            addView(View(context).apply { setBackgroundColor(look.line) },
                LinearLayout.LayoutParams(MATCH_PARENT, look.px(1f).coerceAtLeast(1)))
            addView(stripBox)
            addView(stateBox)
            addView(scroll, LinearLayout.LayoutParams(MATCH_PARENT, 0, 1f))
            addView(newRow)
            addView(limitNote)
            addView(composer)
        }
        setScreen(root, keyboard = true, bottomBar = { composer.setPadding(composer.paddingLeft, composer.paddingTop,
            composer.paddingRight, look.px(10f) + it) })
        fitComposer()
        render()
    }

    override fun onConfigurationChanged(newConfig: android.content.res.Configuration) {
        super.onConfigurationChanged(newConfig)
        fitComposer()
        val width = minOf(resources.displayMetrics.widthPixels, look.px(NearbyModel.LANDSCAPE_MAX_DP.toFloat()))
        history.layoutParams = FrameLayout.LayoutParams(width, WRAP_CONTENT).apply { gravity = Gravity.CENTER_HORIZONTAL }
        resizeNearbyDialogs()
    }

    /** Send beside the field, or under it at 200% text / on a narrow screen (section F). */
    private fun fitComposer() {
        if (!::composer.isInitialized) return
        val widthDp = (resources.displayMetrics.widthPixels / resources.displayMetrics.density).toInt()
        val stackedNow = NearbyModel.composerStacked(resources.configuration.fontScale, widthDp)
        if (stackedNow == stacked) return
        stacked = stackedNow
        inputRow.removeView(send)
        composer.removeView(send)
        if (stackedNow) {
            (input.layoutParams as? LinearLayout.LayoutParams)?.width = MATCH_PARENT
            composer.addView(send, LinearLayout.LayoutParams(WRAP_CONTENT, look.px(50f)).apply {
                gravity = Gravity.END; topMargin = look.px(8f)
            })
        } else {
            (input.layoutParams as LinearLayout.LayoutParams).width = 0
            inputRow.addView(send, LinearLayout.LayoutParams(WRAP_CONTENT, look.px(50f)).apply { marginStart = look.px(10f) })
        }
    }

    override fun onSaveInstanceState(outState: Bundle) {
        super.onSaveInstanceState(outState)
        // A theme or text size change recreates this screen mid-send: the new instance asks
        // NearbySendOutcome what happened - sent (clear the draft) or failed (keep it).
        // A screen recreated twice during one send still carries it on.
        (recreateText ?: inFlightText?.takeIf { sending })?.let { outState.putString("nearby_in_flight", it) }
        openSheetKind?.let { kind ->
            val sheet = Bundle().apply {
                putString("kind", kind)
                openSheetAuthor?.let { putString("author", it) }
                openSheetName?.let { putString("name", it) }
                openSheetSigns?.let { putString("signs", it) }
                openSheetRowId?.let { putString("row_id", it) }
                openNameHandle?.let { putString("draft", it.currentDraft()) }
                openAgreedHandle?.let { putString("draft", it.currentDraft()) }
            }
            outState.putBundle("nearby_ask_sheet", sheet)
        }
    }

    override fun onResume() {
        super.onResume()
        // Switched off: no way into the channel except Settings, also from a screen left open under them.
        if (!NearbyPrefs.nearbyOn(this)) {
            finish()
            return
        }
        active = true
        generation++
        fetchedAt = 0
        fullNext = true // Somebody may have been unblocked in Settings meanwhile.
        asksFetchedAt = 0
        NearbyStart.sendNow()
        resolveRecreatedSend()
        // Coming back from the mail step of "Report and block": offer the block now, once.
        NearbyPrefs.takePendingBlock(this)?.let { (author, name, signs) ->
            dialogs += showNearbyBlock(look, texts, name, signs, author, actions) {}
        }
        handler.post(tick)
    }

    override fun onPause() {
        active = false
        generation++
        fetching = false
        fetchingAsks = false
        handler.removeCallbacks(tick)
        super.onPause()
    }

    override fun onDestroy() {
        dismissNearbyDialogs()
        dialogs.forEach { runCatching { it.dismiss() } }
        super.onDestroy()
    }

    // The data.

    private fun fetch() {
        if (!active) return
        fetchedAt = SystemClock.elapsedRealtime()
        updateRegion(wifi = true)
        val seq = generation
        if (!NodeController.running && NearbyNodes.override == null) {
            known = null; status = null; messages = emptyList(); lastSeq = 0; fullNext = true
            render()
            return
        }
        fetching = true
        node.status { answer ->
            runOnUiThread {
                if (seq != generation || !active) return@runOnUiThread
                when (answer) {
                    is NearbyAnswer.Ok -> {
                        // A changed strip state can carry a changed state of an own message: read all then.
                        val before = status
                        if (before != null && (before.clockOk != answer.value.clockOk || before.busy != answer.value.busy ||
                                before.nameDayChanged != answer.value.nameDayChanged)) fullNext = true
                        known = true; status = answer.value
                        asksSupported = answer.value.asksSupported
                        statusElapsedMs = SystemClock.elapsedRealtime()
                        NearbyPrefs.setNodeAnswered(this@NearbyActivity, true)
                    }
                    is NearbyAnswer.Failed -> {
                        // Only a definitive failure (nearby_off, an unknown command) hides Nearby.
                        // A busy worker or a timeout keeps the last answer, the composer and the row.
                        if (answer.definitive) {
                            known = false; status = null; messages = emptyList(); lastSeq = 0; fullNext = true
                            asksSupported = false; asks = emptyList(); asksLoadedRev = -1L
                            NearbyPrefs.setNodeAnswered(this@NearbyActivity, false)
                        }
                    }
                }
                if (asksSupported) fetchAsks(seq, force = asksFetchedAt == 0L)
                val now = SystemClock.elapsedRealtime()
                // While an own message waits for somebody, its state is read each time as well.
                val waits = (status?.devices ?: 0) > 0 && messages.any { it.state == "waiting" }
                val full = fullNext || waits || lastSeq == 0L || now - lastFullAt >= FULL_MS
                node.read(if (full) null else lastSeq, NearbyModel.READ_LIMIT) { read ->
                    runOnUiThread {
                        if (seq != generation || !active) return@runOnUiThread
                        fetching = false
                        if (read is NearbyAnswer.Ok) {
                            if (full) {
                                messages = read.value.first
                                lastFullAt = now; fullNext = false
                            } else if (read.value.first.isNotEmpty()) {
                                // Something came. It may have been written before what is on show, and only
                                // the node knows its place: read them all at once.
                                fullNext = true
                                fetch()
                                return@runOnUiThread
                            }
                            lastSeq = maxOf(lastSeq, read.value.second)
                        }
                        render()
                        maybeRestoreSheet()
                        if (atBottom) {
                            scroll.post { if (active) scroll.scrollTo(0, history.height) }
                            markReadNow()
                        }
                    }
                }
            }
        }
    }

    private fun fetchAsks(seq: Int, force: Boolean = false) {
        if (!active || !asksSupported || fetchingAsks) return
        val now = SystemClock.elapsedRealtime()
        if (!NearbyAskModel.shouldRefresh(
                loadedRevision = asksLoadedRev,
                eventRevision = NearbyAskBridge.eventRevision,
                lastFetchMs = asksFetchedAt,
                nowMs = now,
                pollMs = READ_MS,
                force = force,
            )) return
        fetchingAsks = true
        asksFetchedAt = now
        node.asks { answer ->
            runOnUiThread {
                if (seq != generation || !active) return@runOnUiThread
                fetchingAsks = false
                when (answer) {
                    is NearbyAnswer.Ok -> {
                        val page = answer.value
                        val rows = NearbyPrefs.withAskCards(this@NearbyActivity, page.asks)
                        asks = rows
                        asksLoadedRev = page.revision
                        NearbyAskBridge.handlePage(this@NearbyActivity, NearbyAsksPage(rows, page.waiting, page.revision),
                            asksAllowed = status?.asksAllowed ?: true)
                        maybeRestoreSheet()
                    }
                    is NearbyAnswer.Failed -> {
                        if (answer.definitive) {
                            asksSupported = false
                            asks = emptyList()
                            asksLoadedRev = -1L
                        }
                    }
                }
            }
        }
    }

    private fun maybeRestoreSheet() {
        val state = restoreSheetState ?: return
        if (!active || status == null) return
        val kind = state.getString("kind") ?: run { restoreSheetState = null; return }
        val author = state.getString("author").orEmpty()
        val name = state.getString("name").orEmpty()
        val signs = state.getString("signs").orEmpty()
        val rowId = state.getString("row_id").orEmpty()
        val draft = state.getString("draft").orEmpty()
        when (kind) {
            "ask" -> {
                restoreSheetState = null
                openAskDialog(author, name, signs, status?.name.orEmpty())
            }
            "name_for_ask" -> {
                restoreSheetState = null
                openNameStepForAsk(author, name, signs, draft)
            }
            "agreed" -> {
                val row = asks.firstOrNull { it.id == rowId } ?: return
                restoreSheetState = null
                openAgreedDialog(row, draft.takeIf { it.isNotEmpty() })
            }
            "person" -> {
                val line = shown?.messages?.firstOrNull { it.author == author } ?: return
                restoreSheetState = null
                actions.openPerson(line)
            }
            else -> restoreSheetState = null
        }
    }

    private fun markReadNow() {
        if (!active || known != true || lastSeq <= markedSeq) return
        val seq = lastSeq
        markedSeq = seq
        node.markRead(seq) { answer ->
            runOnUiThread {
                if (answer is NearbyAnswer.Ok) {
                    NearbyNotify.clear(this)
                    status = status?.copy(unread = 0)
                    render()
                } else markedSeq = 0
            }
        }
    }

    private fun regionTexts() = RegionTexts(
        offTitle = getString(R.string.network_bluetooth_off_title),
        offText = getString(R.string.network_bluetooth_off_text),
        turnOn = getString(R.string.network_bluetooth_turn_on),
        notAllowedText = getString(R.string.network_bluetooth_needs_permission),
        allow = getString(R.string.network_allow),
        missingText = getString(R.string.network_bluetooth_missing),
        tooOldText = getString(R.string.network_bluetooth_too_old),
    )

    private fun missingPermission(): Boolean = try { start.missingBluetoothPermissions(central = false).isNotEmpty() } catch (_: Exception) { false }

    private fun updateRegion(wifi: Boolean) {
        val adapter = getSystemService(BluetoothManager::class.java)?.adapter
        val ble = NodeController.snapshot.optJSONObject("bluetooth") ?: org.json.JSONObject()
        region = when {
            Build.VERSION.SDK_INT < 29 -> NearbyRegion.BLUETOOTH_TOO_OLD
            adapter == null -> NearbyRegion.BLUETOOTH_MISSING
            !adapter.isEnabled -> NearbyRegion.BLUETOOTH_OFF
            !ble.optBoolean("listening") && missingPermission() && NodeController.running -> NearbyRegion.BLUETOOTH_NOT_ALLOWED
            else -> NearbyRegion.NONE
        }
        looksBluetooth = adapter != null && adapter.isEnabled
        // The interface scan runs at most every 15 s with a fetch, never on every 1 s tick.
        val now = SystemClock.elapsedRealtime()
        if (wifi && now - wifiAt >= WIFI_MS) {
            wifiAt = now
            looksWifi = try {
                NetworkInterface.getNetworkInterfaces().toList().filter { it.name == "wlan0" }
                    .flatMap { it.inetAddresses.toList() }.any { it is Inet4Address }
            } catch (_: Exception) { false }
        }
    }

    private fun render() {
        if (!::history.isInitialized) return
        val input = NearbyInput(
            running = NodeController.running || NearbyNodes.override != null,
            known = known, status = status, messages = messages, lastSeq = lastSeq,
            region = region, looksBluetooth = looksBluetooth, looksWifi = looksWifi,
            nowMs = System.currentTimeMillis(), zone = ZoneId.systemDefault(),
            is24Hour = DateFormat.is24HourFormat(this),
            bottomSeq = bottomSeq, regionTexts = regionTexts(),
            statusAgeMs = if (statusElapsedMs > 0) SystemClock.elapsedRealtime() - statusElapsedMs else 0,
        )
        val screen = NearbyModel.build(input, texts)
        if (screen.subtitle != subtitle.text) subtitle.text = screen.subtitle

        val strip = screen.strip
        stripBox.visibility = if (strip == null) View.GONE else View.VISIBLE
        if (strip != null) {
            if (stripText.text.toString() != screen.stripText) stripText.text = screen.stripText
            stripButton.visibility = if (strip is NearbyStrip.NewDay) View.VISIBLE else View.GONE
            // Announced once when it appears, and not repeated while it stays (section F).
            if (announcedStrip != strip.key) {
                announcedStrip = strip.key
                stripBox.announceForAccessibility(screen.stripText)
            }
        } else announcedStrip = null
        stripIsClock = strip is NearbyStrip.Clock

        val empty = screen.empty
        if (empty == null) stateBox.visibility = View.GONE else {
            stateBox.visibility = View.VISIBLE
            val (title, body, button) = NearbyModel.emptyTexts(empty, input, texts)
            if (stateTitle.text.toString() != title) stateTitle.text = title
            if (stateText.text.toString() != body) stateText.text = body
            stateButton.visibility = if (button == null) View.GONE else View.VISIBLE
            if (button != null && stateButton.text.toString() != button) stateButton.text = button
        }
        composer.visibility = if (empty is NearbyEmpty.Off || empty is NearbyEmpty.Unavailable) View.GONE else View.VISIBLE

        if (screen.messages != shown?.messages || empty != shown?.empty) keepPlace { rows.show(screen.messages) }
        showNewCount(screen.newBelow)
        updateNote(screen.sendAgainSeconds)

        shown = screen
        updateSendEnabled()
    }

    /** What is being read stays where it is when a message that was written earlier comes in above it. */
    private fun keepPlace(change: () -> Unit) {
        val first = if (atBottom) null else (0 until history.childCount).map(history::getChildAt)
            .firstOrNull { it.bottom > scroll.scrollY }
        val before = first?.top
        change()
        if (first == null || before == null) return
        scroll.viewTreeObserver.addOnPreDrawListener(object : android.view.ViewTreeObserver.OnPreDrawListener {
            override fun onPreDraw(): Boolean {
                scroll.viewTreeObserver.removeOnPreDrawListener(this)
                val moved = first.top - before
                if (first.parent !== history || moved == 0) return true
                scroll.scrollBy(0, moved)
                return false
            }
        })
    }

    private fun stateAction() {
        val screen = shown ?: return
        when (val empty = screen.empty) {
            NearbyEmpty.Off -> Places.open(this, NavBar.Place.NETWORK)
            is NearbyEmpty.Region -> when (empty.region) {
                NearbyRegion.BLUETOOTH_OFF -> turnOnBluetooth()
                NearbyRegion.BLUETOOTH_NOT_ALLOWED -> start.allowBluetooth()
                else -> Unit
            }
            else -> Unit
        }
    }

    @android.annotation.SuppressLint("MissingPermission")
    private fun turnOnBluetooth() {
        if (Build.VERSION.SDK_INT >= 31 && checkSelfPermission(BlePermissions.CONNECT) != PackageManager.PERMISSION_GRANTED)
            return start.allowBluetooth()
        @Suppress("DEPRECATION")
        startActivityForResult(Intent(BluetoothAdapter.ACTION_REQUEST_ENABLE), ENABLE_BLUETOOTH)
    }

    private fun changeNameFromStrip() {
        actions.seenNewDay()
        val initial = status?.name.orEmpty()
        dialogs += showNearbyNameChange(look, texts, initial, actions) { fetchedAt = 0; fetch() }
    }

    // What the owner does.

    private fun sendNow() {
        if (sending) return
        val text = input.text.toString().trimEnd()
        if (text.isBlank()) return
        if (text.toByteArray().size > 512) {
            note = Note.BAD_TEXT
            updateNote(sendAgainSecondsNow())
            return
        }
        if (!NearbyPrefs.rulesAgreed(this) || status?.name.isNullOrEmpty()) {
            dialogs += showNearbyFirst(look, texts, status?.name.orEmpty(), actions) { doSend(text) }
            return
        }
        doSend(text)
    }

    private fun doSend(text: String) {
        if (sending) return
        sending = true
        inFlightText = text
        NearbySendOutcome.begin(text)
        updateSendEnabled()
        val sentText = text
        node.send(text) { answer ->
            NearbySendOutcome.record(sentText, answer is NearbyAnswer.Ok)
            runOnUiThread {
                sending = false
                inFlightText = null
                updateSendEnabled()
                // Even when paused (Home was pressed): the send happened, so the field is cleared
                // unless the person has typed something new into it meanwhile.
                if (isDestroyed) return@runOnUiThread
                when (answer) {
                    is NearbyAnswer.Ok -> {
                        if (input.text.toString().trimEnd() == sentText) input.text?.clear()
                        note = Note.NONE
                        fetchedAt = 0; fullNext = true
                        atBottom = true; bottomSeq = null
                        if (active) fetch()
                    }
                    is NearbyAnswer.Failed -> when (answer.error) {
                        NearbyError.TOO_FAST -> { fetchedAt = 0; if (active) fetch() }
                        NearbyError.NO_NAME -> if (active) dialogs += showNearbyFirst(look, texts, status?.name.orEmpty(), actions) { doSend(text) }
                        NearbyError.BAD_TEXT -> {
                            note = Note.BAD_TEXT
                            updateNote(sendAgainSecondsNow())
                        }
                        NearbyError.CLOCK -> {
                            // The node's answer, reflected locally until the next status fetch.
                            status = status?.copy(clockOk = false)
                            note = Note.CLOCK
                            updateNote(sendAgainSecondsNow())
                            fetchedAt = 0
                            if (active) fetch()
                        }
                        else -> if (active) Toast.makeText(this, texts.text(NearbyMsg.TRY_AGAIN), Toast.LENGTH_SHORT).show()
                    }
                }
                updateSendEnabled()
            }
        }
    }

    private fun openAskDialog(author: String, targetName: String, targetSigns: String, ownName: String) {
        openSheetKind = "ask"
        openSheetAuthor = author
        openSheetName = targetName
        openSheetSigns = targetSigns
        openSheetRowId = null
        val dialog = showNearbyAskSheet(look, texts, author, targetName, targetSigns, ownName, askHost)
        dialog.setOnDismissListener { if (openSheetKind == "ask" && openSheetAuthor == author) clearTrackedSheet() }
        dialogs += dialog
    }

    private fun openNameStepForAsk(author: String, targetName: String, targetSigns: String, initialDraft: String = "") {
        openSheetKind = "name_for_ask"
        openSheetAuthor = author
        openSheetName = targetName
        openSheetSigns = targetSigns
        openSheetRowId = null
        val handle = showNearbyNameStepForAsk(look, texts, initialDraft, actions) { newName ->
            status = status?.copy(name = newName)
            openAskDialog(author, targetName, targetSigns, newName)
        }
        openNameHandle = handle
        handle.dialog.setOnDismissListener { if (openNameHandle === handle) clearTrackedSheet() }
        dialogs += handle.dialog
    }

    private fun openAgreedDialog(row: NearbyAskRow, draftName: String? = null) {
        NearbyAskBridge.saver(this).saveIfNeeded(row)
        openSheetKind = "agreed"
        openSheetRowId = row.id
        openSheetAuthor = row.author
        val handle = showNearbyAskAgreedSheet(look, texts, row, askHost, draftName) {
            if (openAgreedHandle?.rowId == row.id) clearTrackedSheet()
        }
        openAgreedHandle = handle
        dialogs += handle.dialog
    }

    private val askHost = object : NearbyAskHost {
        override fun openAskSettings() {
            startActivity(Intent(this@NearbyActivity, NearbySettingsActivity::class.java))
        }

        override fun submitAsk(author: String, done: (NearbyAnswer<NearbyAskCreated>) -> Unit) {
            node.ask(author) { answer ->
                runOnUiThread {
                    done(answer)
                    if (answer is NearbyAnswer.Ok) {
                        asksFetchedAt = 0
                        val seq = generation
                        node.asks { page ->
                            runOnUiThread {
                                if (seq != generation || !active) return@runOnUiThread
                                if (page is NearbyAnswer.Ok) {
                                    val full = page.value
                                    val rows = NearbyPrefs.withAskCards(this@NearbyActivity, full.asks)
                                    asks = rows
                                    asksLoadedRev = full.revision
                                    NearbyAskBridge.handlePage(this@NearbyActivity,
                                        NearbyAsksPage(rows, full.waiting, full.revision),
                                        asksAllowed = status?.asksAllowed ?: true)
                                    if (answer.value.state == NearbyAskState.AGREED.wire) {
                                        asks.firstOrNull { it.id == answer.value.id }?.let { openAgreedDialog(it) }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        override fun dismissAsk(id: String, done: (NearbyAnswer<Unit>) -> Unit) {
            node.askDismiss(id) { answer ->
                runOnUiThread {
                    if (answer is NearbyAnswer.Ok) { asksFetchedAt = 0; fetchAsks(generation, force = true) }
                    done(answer)
                }
            }
        }

        override fun savedContactKeys(): List<String> {
            NearbyAskBridge.contactStoreOverride?.let { return it.savedContactKeys() }
            return try {
                val arr = org.json.JSONObject(NodeController.contactSettings()).optJSONArray("contacts")
                if (arr == null) emptyList() else List(arr.length()) { arr.optString(it) }.filter { it.isNotEmpty() }
            } catch (_: Exception) { emptyList() }
        }

        override fun contactNames(): Map<String, String> {
            NearbyAskBridge.contactStoreOverride?.let { return it.contactNames() }
            return try { ContactNames.read(this@NearbyActivity) } catch (_: Exception) { emptyMap() }
        }

        override fun ownCardName(): String? {
            NearbyAskBridge.contactStoreOverride?.let { return it.ownName() }
            return try { ContactNames.own(this@NearbyActivity) } catch (_: Exception) { null }
        }

        override fun saveContactName(publicKey: String, name: String): Boolean {
            NearbyAskBridge.contactStoreOverride?.let { return it.saveContactName(publicKey, name) }
            return try { ContactNames.save(this@NearbyActivity, publicKey, name, now = true) } catch (_: Exception) { false }
        }

        override fun lookupVerificationCode(publicKey: String, done: (PersonSafetyCode) -> Unit) {
            NearbyAskBridge.verificationCodeOverride?.let { fn ->
                val value = fn(publicKey)
                done(if (value.isNullOrEmpty()) PersonSafetyCode.Unknown else PersonSafetyCode.Shown(value))
                return
            }
            try {
                NodeController.submit("verification_code", org.json.JSONObject().put("peer", publicKey)) { answer ->
                    done(if (answer.optBoolean("ok"))
                        PersonSafetyCode.Shown(answer.optJSONObject("result")?.optString("code").orEmpty())
                    else PersonSafetyCode.Failed(answer.optString("error", "unavailable")))
                }
            } catch (_: Exception) { done(PersonSafetyCode.Unknown) }
        }

        override fun openChat(contactId: String, name: String) {
            startActivity(Intent(this@NearbyActivity, GroupChatActivity::class.java)
                .putExtra(GroupChatActivity.EXTRA_CONTACT, contactId).putExtra("name", name))
        }

        override fun onNeedsName(why: NearbyError, onNamed: (String) -> Unit) {
            val author = openSheetAuthor.orEmpty()
            val targetName = openSheetName.orEmpty()
            val targetSigns = openSheetSigns.orEmpty()
            openSheetKind = "name_for_ask"
            val handle = showNearbyNameStepForAsk(look, texts, "", actions, why) { newName ->
                status = status?.copy(name = newName)
                onNamed(newName)
            }
            openNameHandle = handle
            handle.dialog.setOnDismissListener { if (openNameHandle === handle) clearTrackedSheet() }
            dialogs += handle.dialog
        }

        override fun onAsksChanged() {
            asksFetchedAt = 0
            fetchAsks(generation, force = true)
        }
    }

    private val actions = object : NearbyActions {
        override fun openPerson(line: NearbyMessageLine) {
            val askView = NearbyAskModel.personAskView(
                asksSupported = asksSupported,
                asksAllowed = status?.asksAllowed == true,
                author = line.author,
                asks = asks,
                texts = texts,
                wasYesSentIds = NearbyPrefs.yesSentIds(this@NearbyActivity),
            )
            openSheetKind = "person"
            openSheetAuthor = line.author
            val dialog = showNearbyPerson(look, texts, line, this, askView)
            dialog.setOnDismissListener { if (openSheetKind == "person" && openSheetAuthor == line.author) clearTrackedSheet() }
            dialogs += dialog
        }

        override fun askToChat(line: NearbyMessageLine) {
            if (!asksSupported) return
            val name = NearbySafe.askName(line.authorName.orEmpty(), texts.text(NearbyMsg.SOMEONE))
            val ownName = status?.name
            if (!NearbyPrefs.rulesAgreed(this@NearbyActivity) || ownName.isNullOrEmpty()) {
                openNameStepForAsk(line.author, name, line.signs)
            } else {
                openAskDialog(line.author, name, line.signs, ownName)
            }
        }

        override fun openAgreedAsk(row: NearbyAskRow) {
            openAgreedDialog(row)
        }

        override fun dismissAsk(id: String, done: (Boolean) -> Unit) {
            node.askDismiss(id) { answer ->
                val ok = answer is NearbyAnswer.Ok
                runOnUiThread {
                    if (ok) { asksFetchedAt = 0; fetchAsks(generation, force = true) }
                    else Toast.makeText(this@NearbyActivity, texts.text(NearbyMsg.TRY_AGAIN), Toast.LENGTH_SHORT).show()
                    done(ok)
                }
            }
        }

        override fun asksSupported(): Boolean = asksSupported && status?.asksAllowed == true

        override fun copy(text: String) {
            val clipboard = getSystemService(ClipboardManager::class.java)
            clipboard?.setPrimaryClip(ClipData.newPlainText("Nearby message", text))
            Toast.makeText(this@NearbyActivity, texts.text(NearbyMsg.COPIED), Toast.LENGTH_SHORT).show()
        }

        override fun confirmBlock(line: NearbyMessageLine) {
            dialogs += showNearbyBlock(look, texts, line, this) {}
        }

        override fun report(line: NearbyMessageLine) {
            node.reportText(line.id) { answer ->
                runOnUiThread {
                    if (!active) return@runOnUiThread
                    when (answer) {
                        is NearbyAnswer.Ok -> dialogs += showNearbyReport(look, texts, line, answer.value, this)
                        is NearbyAnswer.Failed -> Toast.makeText(this@NearbyActivity, texts.text(NearbyMsg.TRY_AGAIN), Toast.LENGTH_SHORT).show()
                    }
                }
            }
        }

        override fun block(author: String, done: (Boolean) -> Unit) {
            node.block(author) { answer ->
                // Not saved: the block holds all the same, so the screen follows it.
                val notSaved = answer is NearbyAnswer.Failed && answer.error == NearbyError.NOT_SAVED
                val holds = answer is NearbyAnswer.Ok || notSaved
                runOnUiThread {
                    if (notSaved) Toast.makeText(this@NearbyActivity,
                        texts.text(NearbyMsg.BLOCK_NOT_SAVED), Toast.LENGTH_LONG).show()
                    if (holds) { fetchedAt = 0; asksFetchedAt = 0; fullNext = true; fetch() }
                    else {
                        val msg = if (answer is NearbyAnswer.Failed && answer.error == NearbyError.BLOCK_FULL)
                            texts.text(NearbyMsg.BLOCK_FULL) else texts.text(NearbyMsg.TRY_AGAIN)
                        Toast.makeText(this@NearbyActivity, msg, Toast.LENGTH_SHORT).show()
                    }
                    done(holds)
                }
            }
        }

        override fun agreeRules(name: String, done: (NearbyError?) -> Unit) {
            node.setName(name) { answer ->
                when (answer) {
                    is NearbyAnswer.Ok -> runOnUiThread {
                        NearbyPrefs.agreeRules(this@NearbyActivity); fetchedAt = 0; done(null)
                    }
                    is NearbyAnswer.Failed -> done(answer.error)
                }
            }
        }

        override fun changeName(name: String, done: (NearbyError?) -> Unit) {
            node.setName(name) { answer ->
                when (answer) {
                    is NearbyAnswer.Ok -> runOnUiThread { fetchedAt = 0; done(null) }
                    is NearbyAnswer.Failed -> done(answer.error)
                }
            }
        }

        override fun contactWarning(name: String): String? {
            val labels = NearbyPrefs.contactNamesOverride ?: contactLabels()
            return NearbyModel.contactWarning(name, labels, texts)
        }

        override fun openTerms() { TermsDialogs(this@NearbyActivity).showTerms() }

        override fun seenNewDay() {
            node.seenNewDay {}
        }

        override fun stashPendingBlock(line: NearbyMessageLine) {
            NearbyPrefs.stashPendingBlock(this@NearbyActivity, line.author, line.authorName.orEmpty(), line.signs)
        }

        override fun sendReport(report: NearbyReport, extra: String, blockAfter: Boolean, mailStarted: () -> Unit,
                                done: (Boolean) -> Unit) {
            val clock = NearbyClock(ZoneId.systemDefault(), DateFormat.is24HourFormat(this@NearbyActivity))
            val timeText = report.writtenAtMs?.let { clock.time(it) }.orEmpty()
            val handed = NearbyReports.submit(this@NearbyActivity, report, extra, blockAfter, timeText, mailStarted)
            if (handed && NearbyReports.connector != null) {
                Toast.makeText(this@NearbyActivity, texts.text(NearbyMsg.REPORT_SENT), Toast.LENGTH_SHORT).show()
            }
            done(handed)
        }
    }

    /** The owner's contact labels, for the look-alike warning (design B), as on the contact page. */
    private fun contactLabels(): List<String> {
        val names = try { ContactNames.read(this) } catch (_: Exception) { emptyMap() }
        val keys = try { org.json.JSONObject(NodeController.contactSettings()).optJSONArray("contacts") }
            catch (_: Exception) { null }
        return if (keys != null) List(keys.length()) { index ->
            val key = keys.optString(index)
            names[key] ?: SavedMessages.shortId(key)
        } else names.values.toList()
    }

    private companion object {
        const val TICK_MS = 1_000L
        /** The chat screens read their page every 3 s while they are in front; Nearby does the same, no more. */
        const val READ_MS = 3_000L
        /** A full read at least every 30 s (expiry); the reads between ask only past the last seq. */
        const val FULL_MS = 30_000L
        const val WIFI_MS = 15_000L
        const val ENABLE_BLUETOOTH = 61
    }
}
