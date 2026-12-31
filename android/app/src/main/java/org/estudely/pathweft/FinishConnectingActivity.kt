package org.estudely.pathweft

import android.content.res.ColorStateList
import android.os.Bundle
import android.os.SystemClock
import android.view.Gravity
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.view.WindowManager
import android.widget.CheckBox
import android.widget.LinearLayout
import android.widget.TextView
import org.json.JSONObject

/**
 * Finish connecting (E-121, picture 3): Ravi confirms he compared the 30-digit code with
 * Maya and then adds her, or cancels the request. Up to 7 days; plain words.
 */
internal class FinishConnectingActivity : InternetPage() {
    private val texts by lazy { PairResourceTexts(resources) }
    private val start = StartFlow(this) { if (active) { offline = false; refresh() } }
    private var active = false
    private var generation = 0
    private var reading = false
    private var pending = PendingOutgoing.EMPTY
    private var actionNotice: String? = null
    private var actingKey: String? = null
    private var finishedName: String? = null
    private var finishedContact: String? = null
    private var finishedKey: String? = null
    private var finishedUnnamed = false
    private var offline = false
    private val checked = HashMap<String, Boolean>()
    private val holders = LinkedHashMap<String, FinishCardHolder>()
    private lateinit var cardsBox: LinearLayout
    private lateinit var noticeView: TextView
    private lateinit var offCard: LinearLayout
    private lateinit var offTitle: TextView
    private lateinit var offText: TextView
    private lateinit var turnOnButton: TextView
    private lateinit var successCard: LinearLayout
    private lateinit var successTitle: TextView
    private lateinit var successMessage: TextView
    private lateinit var emptyCard: LinearLayout

    private val tick = object : Runnable {
        override fun run() {
            if (!active) return
            NodeController.poll()
            refresh()
            column.postDelayed(this, 1_000L)
        }
    }

    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        setHeadTitle(R.string.pair_finish_title)
        column.setPadding(0, look.px(8f), 0, look.px(24f))
        noticeView = look.internetRunning(look.wait, font = look.semibold).apply {
            id = R.id.pair_notice
            visibility = View.GONE
            accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
            setPadding(look.px(20f), look.px(10f), look.px(20f), look.px(4f))
        }
        column.addView(noticeView, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))

        offCard = look.pairCard(this, look.bar, R.id.pair_network_off).apply {
            visibility = View.GONE
            offTitle = look.internetTitle().apply { text = getString(R.string.pair_network_off_title); look.heading(this) }
            offText = look.internetRunning(look.soft).apply {
                text = getString(R.string.pair_error_not_running)
                setPadding(0, look.px(4f), 0, look.px(12f))
            }
            turnOnButton = look.pairButton(this@FinishConnectingActivity, getString(R.string.pair_turn_on)) {
                start.startNetwork(bluetooth = true)
            }.apply { id = R.id.pair_turn_on }
            addView(offTitle)
            addView(offText)
            addView(turnOnButton, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        }
        offCard.pairCardLayout(look, column)

        cardsBox = LinearLayout(this).apply {
            id = R.id.pair_finish_cards
            orientation = LinearLayout.VERTICAL
            accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
        }
        column.addView(cardsBox, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))

        successCard = look.pairCard(this, look.tint).apply {
            visibility = View.GONE
            successTitle = look.internetTitle(look.ink, 20f).apply { look.heading(this) }
            addView(successTitle)
            addView(look.internetRunning(look.soft).apply {
                text = getString(R.string.pair_finish_done_text)
                setPadding(0, look.px(4f), 0, look.px(10f))
            })
            successMessage = look.pairButton(this@FinishConnectingActivity, getString(R.string.pair_message_unnamed)) {
                val contact = finishedContact ?: return@pairButton
                startActivity(android.content.Intent(this@FinishConnectingActivity, GroupChatActivity::class.java)
                    .putExtra(GroupChatActivity.EXTRA_CONTACT, contact)
                    .putExtra("name", finishedName))
            }.apply { id = R.id.pair_finish_message }
            addView(successMessage, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { bottomMargin = look.px(8f) })
            addView(look.pairButton(this@FinishConnectingActivity, getString(R.string.pair_done), primary = false) {
                val next = pending.ready.any { it.publicKey != finishedKey && it.contact != finishedContact }
                finishedName = null
                finishedContact = null
                finishedKey = null
                finishedUnnamed = false
                if (next) render() else finish()
            }.apply { id = R.id.pair_finish_done }, LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT))
        }
        emptyCard = look.pairCard(this, look.bar).apply {
            visibility = View.GONE
            addView(look.internetRunning(look.soft))
            addView(look.pairButton(this@FinishConnectingActivity, getString(R.string.pair_finish_back)) { finish() },
                LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { topMargin = look.px(10f) })
        }
        render()
    }

    override fun onSaveInstanceState(outState: Bundle) {}

    override fun onResume() {
        super.onResume()
        active = true
        generation++
        reading = false
        updateVisibleContacts()
        ChatNotifications.cancelPendingReady(this)
        column.removeCallbacks(tick)
        column.post(tick)
        refresh()
    }

    override fun onPause() {
        active = false
        visibleContacts = emptySet()
        generation++
        reading = false
        column.removeCallbacks(tick)
        super.onPause()
    }

    override fun onRequestPermissionsResult(code: Int, permissions: Array<out String>, results: IntArray) {
        if (start.onPermissionResult(code, permissions, results)) { if (active) refresh(); return }
        super.onRequestPermissionsResult(code, permissions, results)
    }

    private fun fakeMode(): Boolean = BuildConfig.DEBUG && (
        picturePending != null || pictureFinishError != null || pictureFinishResult != null ||
            pictureCancelError != null || pictureCancelOk != null || pictureOffline != null)

    private fun refresh() {
        if (fakeMode()) {
            offline = pictureOffline == true
            if (!offline) picturePending?.let { pending = PendingOutgoing.parse(it) } else pending = PendingOutgoing.EMPTY
            render()
            return
        }
        if (!active || reading) return
        reading = true
        val gen = generation
        NodeController.internetAsk("internet_pending_outgoing") { reply ->
            ifOpen {
                if (gen != generation) return@ifOpen
                reading = false
                if (reply.optBoolean("ok")) {
                    offline = false
                    pending = PendingOutgoing.parse(reply.getJSONObject("result"))
                } else {
                    val code = reply.optString("error")
                    if (code.removePrefix("internet:") == "not_running") {
                        offline = true
                        pending = PendingOutgoing.EMPTY
                    } else if (code.removePrefix("internet:") != "busy") actionNotice = plainPairError(resources, code)
                }
                render()
            }
        }
    }

    private fun syncChildren(desired: List<View>) {
        for (index in cardsBox.childCount - 1 downTo 0) {
            val child = cardsBox.getChildAt(index)
            if (child !in desired) cardsBox.removeViewAt(index)
        }
        desired.forEachIndexed { index, view ->
            if (view.parent === cardsBox) {
                val current = cardsBox.indexOfChild(view)
                if (current != index) { cardsBox.removeView(view); cardsBox.addView(view, index) }
            } else {
                cardsBox.addView(view, index, view.layoutParams ?: LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply {
                    setMargins(look.px(20f), look.px(6f), look.px(20f), look.px(6f))
                })
            }
        }
    }

    private fun updateVisibleContacts() {
        if (!active) { visibleContacts = emptySet(); return }
        visibleContacts = buildSet {
            pending.ready.forEach { if (it.contact.isNotEmpty()) add(it.contact) }
            finishedContact?.takeIf { it.isNotEmpty() }?.let { add(it) }
        }
    }

    private fun render() {
        updateVisibleContacts()
        offCard.visibility = if (offline) View.VISIBLE else View.GONE
        cardsBox.visibility = if (offline) View.GONE else View.VISIBLE
        noticeView.visibility = if (!offline && actionNotice != null) View.VISIBLE else View.GONE
        if (!offline && actionNotice != null) noticeView.text = actionNotice
        if (offline) return
        val screen = FinishConnectingModel.build(pending.ready, System.currentTimeMillis() / 1000, texts)
        val keys = screen.cards.map { it.publicKey.ifEmpty { it.contact } }.toSet()
        for (key in holders.keys.toList()) if (key !in keys) {
            holders.remove(key)
        }
        val desired = mutableListOf<View>()
        if (finishedName != null || finishedUnnamed) {
            successCard.visibility = View.VISIBLE
            successTitle.text = finishedName?.let { getString(R.string.pair_completed_title, FeedText.bidiWrap(it)) }
                ?: getString(R.string.pair_completed_title_unnamed)
            successMessage.text = finishedName?.let { getString(R.string.pair_message, FeedText.bidiWrap(it)) }
                ?: getString(R.string.pair_message_unnamed)
            if (successCard.parent !== cardsBox) successCard.layoutParams = LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT)
            desired += successCard
        } else {
            successCard.visibility = View.GONE
        }
        val submitting = actingKey != null
        for (card in screen.cards) {
            val key = card.publicKey.ifEmpty { card.contact }
            var holder = holders[key]
            if (holder == null || holder.needsCheck != card.needsCheck) {
                holder = FinishCardHolder(card)
                holders[key] = holder
            }
            holder.bind(card, submitting)
            desired += holder.root
        }
        if (screen.cards.isEmpty() && finishedName == null && !finishedUnnamed) {
            (emptyCard.getChildAt(0) as TextView).text = screen.emptyText
            emptyCard.visibility = View.VISIBLE
            desired += emptyCard
        } else emptyCard.visibility = View.GONE
        syncChildren(desired)
        if (successCard.parent === cardsBox) {
            successCard.layoutParams = LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply {
                setMargins(look.px(20f), look.px(6f), look.px(20f), look.px(6f))
            }
        }
        if (emptyCard.parent === cardsBox) {
            emptyCard.layoutParams = LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply {
                setMargins(look.px(20f), look.px(6f), look.px(20f), look.px(6f))
            }
        }
    }

    private inner class FinishCardHolder(first: FinishCard) {
        val needsCheck: Boolean = first.needsCheck
        private var updating = false
        var current: FinishCard = first
            private set
        val root: LinearLayout = look.pairCard(this@FinishConnectingActivity, look.bar, R.id.pair_finish_card)
        private val badge = look.pairPill(this@FinishConnectingActivity, getString(R.string.pair_finish_badge), look.tint, look.live)
        private val heading = look.label(21f, look.ink, look.semibold).apply {
            letterSpacing = -0.018f
            look.heading(this)
            setPadding(0, look.px(8f), 0, look.px(4f))
        }
        private val intro = look.internetRunning(look.soft).apply { setPadding(0, 0, 0, look.px(8f)) }
        private val safetyLabel = look.label(15.5f, look.soft).apply { look.heading(this) }
        private val code = safetyCodeView(this@FinishConnectingActivity, look, first.codeGroups, R.id.pair_finish_code)
        private val check: CheckBox? = if (needsCheck) CheckBox(this@FinishConnectingActivity).apply {
            id = R.id.pair_finish_compare
            textSize = 16f
            setTextColor(look.ink)
            buttonTintList = ColorStateList.valueOf(look.live)
            setPadding(look.px(8f), look.px(8f), look.px(8f), look.px(8f))
            minimumHeight = look.px(48f)
            isSaveEnabled = false
            setOnCheckedChangeListener { _, on ->
                if (updating) return@setOnCheckedChangeListener
                val key = current.publicKey.ifEmpty { current.contact }
                checked[key] = on
                updateButtons()
            }
        } else null
        private val expiry = look.internetRunning(look.soft).apply {
            id = R.id.pair_finish_expiry
            setPadding(0, look.px(6f), 0, look.px(8f))
        }
        private val add = look.pairButton(this@FinishConnectingActivity, first.addLabel) { finishCard(current) }.apply {
            id = R.id.pair_finish_add
            filterTouchesWhenObscured = true
        }
        private val cancel = look.internetTextButton(this@FinishConnectingActivity, first.cancelLabel, look.wait) {
            cancelCard(current)
        }.apply { id = R.id.pair_finish_cancel }
        private val cancelNote = look.label(13f, look.soft).apply {
            gravity = Gravity.CENTER_HORIZONTAL
            setPadding(0, 0, 0, look.px(8f))
        }
        private val note = look.internetRunning(look.soft).apply { setPadding(0, look.px(6f), 0, 0) }
        private val after = look.internetRunning(look.soft).apply { setPadding(0, look.px(6f), 0, 0) }

        init {
            root.layoutParams = LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply {
                setMargins(look.px(20f), look.px(6f), look.px(20f), look.px(6f))
            }
            root.addView(badge)
            root.addView(heading)
            root.addView(intro)
            root.addView(safetyLabel)
            root.addView(code, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
            if (check != null) root.addView(check, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply {
                setMargins(0, look.px(8f), 0, look.px(4f))
            })
            root.addView(expiry, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
            root.addView(add, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
            root.addView(cancel, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
            root.addView(cancelNote, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
            root.addView(note)
            root.addView(after)
            bind(first, false)
        }

        fun bind(next: FinishCard, submitting: Boolean) {
            current = next
            heading.text = next.heading
            intro.text = next.intro
            safetyLabel.text = next.safetyLabel
            code.show(next.codeGroups)
            code.contentDescription = safetyCodeSpoken(this@FinishConnectingActivity, next.codeGroups)
            check?.let { box ->
                updating = true
                box.text = next.compareLabel
                box.isChecked = checked[next.publicKey.ifEmpty { next.contact }] == true
                updating = false
            }
            if (next.expiryText != null) {
                expiry.visibility = View.VISIBLE
                expiry.text = next.expiryText
                expiry.setTextColor(if (next.expired) look.wait else look.soft)
            } else expiry.visibility = View.GONE
            add.text = next.addLabel
            cancel.text = next.cancelLabel
            cancelNote.text = next.cancelNote
            note.text = next.note
            after.text = next.after
            updateButtons(submitting)
        }

        fun updateButtons(submitting: Boolean = actingKey != null) {
            val key = current.publicKey.ifEmpty { current.contact }
            add.isEnabled = FinishConnectingModel.canFinish(current, checked[key] == true, submitting)
            cancel.isEnabled = !submitting
        }
    }

    private fun plainError(code: String): String = plainPairError(resources, code)

    private fun finishCard(card: FinishCard) {
        if (actingKey != null) return
        if (!FinishConnectingModel.canFinish(card, checked[card.publicKey.ifEmpty { card.contact }] == true, false)) return
        actingKey = card.publicKey
        actionNotice = null
        render()
        fun done(result: JSONObject?, error: String?) {
            actingKey = null
            if (result != null) {
                val key = result.optString("public_key").ifEmpty { card.publicKey }
                ChatNotifications.cancelPendingReady(this)
                ChatNotifications.cancelPendingConnected(this)
                val doneName = card.name?.takeIf { it.isNotBlank() } ?: ContactNames.read(this)[key]
                val doneContact = result.optString("contact").ifEmpty { card.contact }
                if (fakeMode()) {
                    finishedName = doneName
                    finishedContact = doneContact
                    finishedKey = key
                    finishedUnnamed = doneName == null
                    checked.remove(key)
                    render()
                    return
                }
                NodeController.savePairedContact(key, card.name, explicitName = false) { ok ->
                    ifOpen {
                        if (!ok) actionNotice = getString(R.string.pair_error_store_failed)
                        finishedName = doneName
                        finishedContact = doneContact
                        finishedKey = key
                        finishedUnnamed = doneName == null
                        checked.remove(key)
                        render()
                        refresh()
                    }
                }
            } else {
                actionNotice = plainError(error.orEmpty())
                render()
                refresh()
            }
        }
        if (BuildConfig.DEBUG && (pictureFinishError != null || pictureFinishResult != null)) {
            pictureFinishCount++
            val error = pictureFinishError
            val result = pictureFinishResult
            val finishNow = {
                if (error != null) done(null, error) else done(result ?: JSONObject().put("connected", true)
                    .put("public_key", card.publicKey), null)
            }
            if (pictureFinishDelayMs > 0) column.postDelayed(finishNow, pictureFinishDelayMs) else finishNow()
            return
        }
        if (BuildConfig.DEBUG) pictureFinishCount++
        NodeController.internetAsk("internet_pending_finish", JSONObject().put("public_key", card.publicKey)) { reply ->
            ifOpen {
                if (reply.optBoolean("ok")) done(reply.getJSONObject("result"), null)
                else done(null, reply.optString("error"))
            }
        }
    }

    private fun cancelCard(card: FinishCard) {
        if (actingKey != null) return
        actingKey = card.publicKey
        actionNotice = null
        render()
        fun done(ok: Boolean, error: String?) {
            actingKey = null
            if (ok) {
                checked.remove(card.publicKey)
                actionNotice = getString(R.string.pair_finish_cancelled)
                ChatNotifications.cancelPendingReady(this)
            } else actionNotice = plainError(error.orEmpty())
            render()
            refresh()
        }
        if (BuildConfig.DEBUG && (pictureCancelError != null || pictureCancelOk != null)) {
            pictureCancelCount++
            val error = pictureCancelError
            val ok = pictureCancelOk == true
            if (pictureCancelDelayMs > 0) column.postDelayed({ done(ok, error) }, pictureCancelDelayMs)
            else done(ok, error)
            return
        }
        if (BuildConfig.DEBUG) pictureCancelCount++
        NodeController.internetAsk("internet_pending_cancel", JSONObject().put("public_key", card.publicKey)) { reply ->
            ifOpen { done(reply.optBoolean("ok"), reply.optString("error")) }
        }
    }

    companion object {
        /** Only for the instrumented tests of this page, and only in debug builds. Null in the app. */
        @Volatile internal var picturePending: JSONObject? = null
        @Volatile internal var pictureFinishError: String? = null
        @Volatile internal var pictureFinishResult: JSONObject? = null
        @Volatile internal var pictureCancelError: String? = null
        @Volatile internal var pictureCancelOk: Boolean? = null
        @Volatile internal var pictureOffline: Boolean? = null
        @Volatile internal var pictureFinishCount = 0
        @Volatile internal var pictureCancelCount = 0
        @Volatile internal var pictureFinishDelayMs = 0L
        @Volatile internal var pictureCancelDelayMs = 0L
        /** Contacts of the cards on screen, so the connected notice waits while this page shows them. */
        @Volatile internal var visibleContacts: Set<String> = emptySet()
    }
}
