@file:android.annotation.SuppressLint("ViewConstructor")

package org.estudely.pathweft

import android.app.Activity
import android.app.Dialog
import android.text.InputFilter
import android.text.InputType
import android.text.SpannableStringBuilder
import android.text.format.DateFormat
import android.text.style.TtsSpan
import android.view.Gravity
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.widget.Button
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.TextView
import java.time.ZoneId

/*
 * Sheets for Ask to chat (docs/ask-to-chat-contract.md, docs/nearby-design.md part F,
 * docs/nearby-mockups.html section 5):
 * - asking sheet ("Ask Juniper TT4C to chat?")
 * - name step before asking when no name is set today
 * - incoming request sheet ("Kite K7QD asks to chat", live-updating to "Waiting for … to finish")
 * - requests list sheet when several requests wait
 * - agreed sheet ("You can write to Juniper", safety code, suggested name with look-alike check)
 * - incoming request report sheet (strictly what `nearby_ask_report_text` returns)
 *
 * Every sheet works at 320 dp with 200% text, dark and light, TalkBack, and keeps sheets and
 * drafts across orientation changes and screen recreation.
 */

/** Callbacks from Ask-to-chat sheets to the host activity (NearbyActivity or InboxActivity). */
internal interface NearbyAskHost {
    fun submitAsk(author: String, done: (NearbyAnswer<NearbyAskCreated>) -> Unit) {}
    fun answerAsk(id: String, answer: String, done: (NearbyAnswer<String>) -> Unit) {}
    fun dismissAsk(id: String, done: (NearbyAnswer<Unit>) -> Unit) {}
    fun blockAskAuthor(author: String, name: String, signs: String, done: (Boolean) -> Unit) {}
    fun reportAsk(row: NearbyAskRow) {}
    fun sendAskReport(
        report: NearbyAskReport,
        extra: String,
        blockAfter: Boolean,
        mailStarted: () -> Unit,
        done: (Boolean) -> Unit,
    ) { done(false) }
    fun stashPendingBlock(author: String, name: String, signs: String) {}
    fun savedContactKeys(): List<String> = emptyList()
    fun contactNames(): Map<String, String> = emptyMap()
    fun ownCardName(): String? = null
    fun saveContactName(publicKey: String, name: String): Boolean = false
    fun lookupVerificationCode(publicKey: String, done: (PersonSafetyCode) -> Unit) {
        done(PersonSafetyCode.Unknown)
    }
    fun openChat(contactId: String, name: String) {}
    fun openPerson(contactId: String, name: String) {}
    /** Open the name step, saying [why] when today's name will not do. */
    fun onNeedsName(why: NearbyError, onNamed: (String) -> Unit) {}
    /** Lead to the switch "Let people ask to chat". */
    fun openAskSettings() {}
    fun onAskAgreed(row: NearbyAskRow) {}
    fun onAsksChanged() {}
    fun quoteForAuthor(author: String): Pair<String, Long?>? = null
}

/** Handle to an open incoming-request sheet so polls can update it live or read drafts. */
internal class NearbyAskRequestHandle(
    private val current: () -> NearbyAskRow,
    val dialog: Dialog,
    private val updater: (NearbyAskRow) -> Unit,
) {
    val rowId: String get() = current().id
    val author: String get() = current().author
    fun update(row: NearbyAskRow) = updater(row)
}

/** Handle to an open Agreed sheet so `onSaveInstanceState` can keep the typed name draft. */
internal class NearbyAskAgreedHandle(
    val rowId: String,
    val dialog: Dialog,
    private val draftReader: () -> String,
) {
    fun currentDraft(): String = draftReader()
}

/** Handle to an open Ask-report sheet so `onSaveInstanceState` can keep the typed report draft. */
internal class NearbyAskReportHandle(
    val rowId: String,
    val dialog: Dialog,
    private val draftReader: () -> String,
) {
    fun currentDraft(): String = draftReader()
}

/** Handle to an open name-step sheet so `onSaveInstanceState` can keep the typed name draft. */
internal class NearbyAskNameHandle(
    val dialog: Dialog,
    private val draftReader: () -> String,
) {
    fun currentDraft(): String = draftReader()
}

/**
 * Name step before asking to chat when the owner has no name set today.
 * If rules are not yet agreed, shows "Before you write" with rules; if rules are already agreed,
 * shows the name step alone, then proceeds to asking.
 */
internal fun Activity.showNearbyNameStepForAsk(
    look: Look,
    texts: NearbyTexts,
    initialName: String,
    actions: NearbyActions,
    why: NearbyError? = null,
    onNamed: (String) -> Unit,
): NearbyAskNameHandle {
    fun NearbyError?.line(view: TextView) {
        if (this != NearbyError.BAD_NAME) return
        view.text = NearbyAskModel.askErrorText(this, texts)
        view.visibility = View.VISIBLE
    }
    if (!NearbyPrefs.rulesAgreed(this)) {
        lateinit var field: EditText
        lateinit var dialog: Dialog
        val agree = lookSheetButton(this, look, ButtonStyle.GO, R.string.nearby_agree_and_write)
        val notNow = lookSheetButton(this, look, ButtonStyle.QUIET, R.string.nearby_not_now)
        field = nameField(this, look, initialName, texts.text(NearbyMsg.NAME_HINT))
        val error = look.label(15f, look.wait, look.semibold).apply { visibility = View.GONE }
        why.line(error)
        dialog = nearbySheet(look, listOf(notNow, agree)) { column ->
            column.addView(look.sheetTitle(this, texts.text(NearbyMsg.BEFORE_YOU_WRITE)))
            column.addView(look.sheetText(this, texts.text(NearbyMsg.EVERYONE_CAN_READ)))
            column.addView(look.label(17.5f, look.ink, look.semibold).apply { text = texts.text(NearbyMsg.YOUR_NAME) })
            column.addView(field, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = look.px(6f) })
            column.addView(look.sheetText(this, texts.text(NearbyMsg.NAME_HELP)))
            column.addView(error, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
            for (rule in listOf(NearbyMsg.RULE_1, NearbyMsg.RULE_2, NearbyMsg.RULE_3, NearbyMsg.RULE_4))
                column.addView(look.sheetText(this, texts.text(rule), look.ink))
            column.addView(look.sheetText(this, texts.text(NearbyMsg.DISAPPEAR)))
            val terms = Button(this, null, android.R.attr.borderlessButtonStyle).apply {
                isAllCaps = false
                minHeight = look.px(48f)
                setText(texts.text(NearbyMsg.TERMS_OF_USE))
                setOnClickListener { actions.openTerms() }
            }
            column.addView(terms, LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT))
        }
        notNow.setOnClickListener { dialog.dismiss() }
        var agreeing = false
        agree.setOnClickListener {
            if (agreeing) return@setOnClickListener
            val name = field.text.toString().trim()
            if (name.codePointCount(0, name.length) !in 2..20) {
                error.text = texts.text(NearbyMsg.BAD_NAME_SHORT); error.visibility = View.VISIBLE; return@setOnClickListener
            }
            if (NearbySafe.nameEndsWithSigns(name)) {
                error.text = texts.text(NearbyMsg.BAD_NAME_RESERVED); error.visibility = View.VISIBLE; return@setOnClickListener
            }
            agreeing = true
            agree.isEnabled = false
            actions.agreeRules(name) { failure ->
                runOnUiThread {
                    if (failure == null) { dialog.dismiss(); onNamed(name) }
                    else {
                        agreeing = false; agree.isEnabled = true
                        error.text = nearbyErrorText(texts, failure); error.visibility = View.VISIBLE
                    }
                }
            }
        }
        dialog.show()
        return NearbyAskNameHandle(dialog) { field.text.toString() }
    }

    lateinit var dialog: Dialog
    val cont = lookSheetButton(this, look, ButtonStyle.GO, R.string.nearby_ask_continue)
    val notNow = lookSheetButton(this, look, ButtonStyle.QUIET, R.string.nearby_not_now)
    val field = nameField(this, look, initialName, texts.text(NearbyMsg.NAME_HINT))
    val error = look.label(15f, look.wait, look.semibold).apply { visibility = View.GONE }
    why.line(error)
    dialog = nearbySheet(look, listOf(notNow, cont)) { column ->
        column.addView(look.sheetTitle(this, texts.text(NearbyMsg.BEFORE_YOU_WRITE)))
        column.addView(look.label(17.5f, look.ink, look.semibold).apply { text = texts.text(NearbyMsg.YOUR_NAME) })
        column.addView(field, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = look.px(6f) })
        column.addView(look.sheetText(this, texts.text(NearbyMsg.NAME_HELP)))
        column.addView(error, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
    }
    notNow.setOnClickListener { dialog.dismiss() }
    var saving = false
    cont.setOnClickListener {
        if (saving) return@setOnClickListener
        val name = field.text.toString().trim()
        if (name.codePointCount(0, name.length) !in 2..20) {
            error.text = texts.text(NearbyMsg.BAD_NAME_SHORT); error.visibility = View.VISIBLE; return@setOnClickListener
        }
        if (NearbySafe.nameEndsWithSigns(name)) {
            error.text = texts.text(NearbyMsg.BAD_NAME_RESERVED); error.visibility = View.VISIBLE; return@setOnClickListener
        }
        saving = true
        cont.isEnabled = false
        actions.changeName(name) { failure ->
            runOnUiThread {
                if (failure == null) { dialog.dismiss(); onNamed(name) }
                else {
                    saving = false; cont.isEnabled = true
                    error.text = nearbyErrorText(texts, failure); error.visibility = View.VISIBLE
                }
            }
        }
    }
    dialog.show()
    return NearbyAskNameHandle(dialog) { field.text.toString() }
}

/** The asking sheet: "Ask Juniper TT4C to chat?" (contract & design part F). */
internal fun Activity.showNearbyAskSheet(
    look: Look,
    texts: NearbyTexts,
    author: String,
    targetName: String,
    targetSigns: String,
    ownName: String,
    host: NearbyAskHost,
    autoSubmit: Boolean = false,
): Dialog {
    val content = NearbyAskModel.askingSheet(targetName, targetSigns, ownName, texts)
    lateinit var dialog: Dialog
    val cancel = lookSheetButton(this, look, ButtonStyle.QUIET, R.string.nearby_cancel)
    val ask = lookSheetButton(this, look, ButtonStyle.GO, R.string.nearby_ask_button).apply {
        id = R.id.nearby_ask_button
    }
    val settings = lookSheetButton(this, look, ButtonStyle.GO, R.string.nearby_ask_nearby_settings).apply {
        visibility = View.GONE
    }
    val statusLine = look.label(15f, look.wait, look.semibold).apply {
        id = R.id.nearby_ask_state
        visibility = View.GONE
        accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
        setPadding(0, look.px(6f), 0, look.px(4f))
    }
    dialog = nearbySheet(look, listOf(cancel, ask, settings)) { column ->
        column.addView(look.signsText(this, texts.text(NearbyMsg.ASK_TITLE, "\u0001", "\u0002"),
            content.targetName, content.targetSigns).apply { contentDescription = content.titleDescription })
        column.addView(look.sheetText(this, content.body1))
        column.addView(look.sheetText(this, content.body2))
        column.addView(statusLine)
    }
    cancel.setOnClickListener { dialog.dismiss() }
    settings.setOnClickListener { dialog.dismiss(); host.openAskSettings() }
    /** Nothing more to ask here: [text] stays, with "Later". */
    fun done(text: String, color: Int) {
        ask.visibility = View.GONE
        cancel.setText(R.string.nearby_ask_later)
        statusLine.setTextColor(color)
        statusLine.text = text
        statusLine.visibility = View.VISIBLE
        resizeNearbyDialogs()
    }
    var inFlight = false
    fun doAsk() {
        if (inFlight) return
        inFlight = true
        ask.isEnabled = false
        host.submitAsk(author) { answer ->
            runOnUiThread {
                if (isDestroyed) return@runOnUiThread
                inFlight = false
                when (answer) {
                    is NearbyAnswer.Ok -> {
                        host.onAsksChanged()
                        val name = NearbySafe.wrapped(content.targetName)
                        when (answer.value.state) {
                            NearbyAskState.AGREED.wire -> dialog.dismiss()
                            // Crossed asks with larger day key: node returns direction "in", state "yes_sent".
                            NearbyAskState.YES_SENT.wire -> {
                                NearbyPrefs.noteYesSent(this, answer.value.id)
                                done(texts.text(NearbyMsg.ASK_WAITING_FINISH, name), look.live)
                            }
                            NearbyAskState.NO_ROOM.wire -> done(texts.text(NearbyMsg.ASK_NO_ROOM, name), look.wait)
                            // Immediately show "Asked. No answer yet" so the person sees the outcome.
                            else -> done(texts.text(NearbyMsg.ASK_STATE_ASKED), look.live)
                        }
                    }
                    is NearbyAnswer.Failed -> when (answer.error) {
                        NearbyError.NO_NAME, NearbyError.BAD_NAME -> {
                            dialog.dismiss()
                            host.onNeedsName(answer.error) { newName ->
                                // After setting a name today, ask again automatically (contract).
                                showNearbyAskSheet(look, texts, author, targetName, targetSigns, newName, host, autoSubmit = true)
                            }
                        }
                        // It holds, and goes out once saved: asking again would only say "already asked".
                        NearbyError.NOT_SAVED -> {
                            host.onAsksChanged()
                            done(NearbyAskModel.askErrorText(answer.error, texts), look.wait)
                        }
                        else -> {
                            if (answer.error == NearbyError.ASK_WRONG_STATE) host.onAsksChanged()
                            ask.isEnabled = true
                            if (answer.error == NearbyError.ASK_OFF) {
                                ask.visibility = View.GONE
                                settings.visibility = View.VISIBLE
                            }
                            statusLine.setTextColor(look.wait)
                            statusLine.text = NearbyAskModel.askErrorText(answer.error, texts)
                            statusLine.visibility = View.VISIBLE
                            resizeNearbyDialogs()
                        }
                    }
                }
            }
        }
    }
    ask.setOnClickListener { doAsk() }
    dialog.show()
    if (autoSubmit) doAsk()
    return dialog
}

/**
 * The incoming request sheet ("Kite K7QD asks to chat", contract & part F).
 * Updates live in place when the owner taps "Yes, chat" ("Waiting for Kite to finish…"), when step 3
 * completes (opens Agreed sheet), or if `yes_sent` expires ("Kite did not finish…").
 */
internal fun Activity.showNearbyAskRequestSheet(
    look: Look,
    texts: NearbyTexts,
    initialRow: NearbyAskRow,
    host: NearbyAskHost,
    onDismissed: () -> Unit = {},
): NearbyAskRequestHandle {
    var currentRow = initialRow
    val clock = NearbyClock(ZoneId.systemDefault(), DateFormat.is24HourFormat(this))
    lateinit var dialog: Dialog

    val yes = lookSheetButton(this, look, ButtonStyle.GO, R.string.nearby_ask_yes).apply {
        id = R.id.nearby_ask_yes
    }
    val notNow = lookSheetButton(this, look, ButtonStyle.QUIET, R.string.nearby_not_now).apply {
        id = R.id.nearby_ask_not_now
    }
    val dismissBtn = lookSheetButton(this, look, ButtonStyle.QUIET, R.string.nearby_ask_dismiss).apply {
        id = R.id.nearby_ask_dismiss
        visibility = View.GONE
    }
    val laterBtn = lookSheetButton(this, look, ButtonStyle.QUIET, R.string.nearby_ask_later).apply {
        id = R.id.nearby_ask_later
        visibility = View.GONE
    }
    val block = lookSheetButton(this, look, ButtonStyle.FIX, R.string.nearby_block)
    val report = lookSheetButton(this, look, ButtonStyle.QUIET, R.string.nearby_report)
    val settings = lookSheetButton(this, look, ButtonStyle.GO, R.string.nearby_ask_nearby_settings).apply {
        visibility = View.GONE
    }

    val statusLine = look.label(15.5f, look.ink, look.semibold).apply {
        id = R.id.nearby_ask_state
        visibility = View.GONE
        accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
        setPadding(0, look.px(8f), 0, look.px(4f))
    }
    val errorLine = look.label(15f, look.wait, look.semibold).apply {
        visibility = View.GONE
        accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
        setPadding(0, look.px(4f), 0, look.px(4f))
    }
    val cardTextView = look.sheetText(this, "")
    val bodyColumn = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }

    fun renderRow(row: NearbyAskRow) {
        currentRow = row
        val quote = host.quoteForAuthor(row.author)
        val content = NearbyAskModel.requestSheet(
            row = row,
            ownCardName = host.ownCardName(),
            quoteText = quote?.first,
            quoteTimeMs = quote?.second,
            contactNames = host.contactNames().values.toList(),
            clock = clock,
            texts = texts,
            wasYesSentIds = NearbyPrefs.yesSentIds(this),
        )
        bodyColumn.removeAllViews()
        // A full contact list: the answer is given, so only the person and what to do are left to say.
        val noRoom = row.state == NearbyAskState.NO_ROOM
        if (noRoom) bodyColumn.addView(look.personTitle(this, content.name, content.signs))
        else {
            bodyColumn.addView(look.signsText(this, texts.text(NearbyMsg.ASK_REQUEST_TITLE, "\u0001", "\u0002"),
                content.name, content.signs).apply { contentDescription = content.titleDescription })
            bodyColumn.addView(look.sheetText(this, content.intro))
        }
        content.contactWarning?.let { bodyColumn.addView(look.sheetText(this, it, look.wait)) }
        if (content.quoteText != null) {
            val quoteBox = LinearLayout(this).apply {
                orientation = LinearLayout.VERTICAL
                background = look.chatShape(look.ground, 10f)
                setPadding(look.px(12f), look.px(10f), look.px(12f), look.px(10f))
                addView(look.sheetText(this@showNearbyAskRequestSheet, content.quoteText, look.ink, 15.5f))
                content.quoteTimeLine?.let {
                    addView(look.sheetText(this@showNearbyAskRequestSheet, it, look.soft, 13.5f))
                }
            }
            bodyColumn.addView(quoteBox, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply {
                topMargin = look.px(6f); bottomMargin = look.px(6f)
            })
        }
        cardTextView.text = content.cardText
        cardTextView.visibility = if (content.canAnswer) View.VISIBLE else View.GONE
        (cardTextView.parent as? android.view.ViewGroup)?.removeView(cardTextView)
        bodyColumn.addView(cardTextView)

        if (content.statusText != null) {
            statusLine.text = content.statusText
            statusLine.setTextColor(if (row.state == NearbyAskState.EXPIRED || noRoom) look.wait else look.live)
            statusLine.visibility = View.VISIBLE
        } else {
            statusLine.visibility = View.GONE
        }
        (statusLine.parent as? android.view.ViewGroup)?.removeView(statusLine)
        bodyColumn.addView(statusLine)
        (errorLine.parent as? android.view.ViewGroup)?.removeView(errorLine)
        bodyColumn.addView(errorLine)

        yes.visibility = if (content.canAnswer) View.VISIBLE else View.GONE
        notNow.visibility = if (content.canAnswer) View.VISIBLE else View.GONE
        dismissBtn.visibility = if (content.canDismiss) View.VISIBLE else View.GONE
        laterBtn.visibility = if (!content.canAnswer && !content.canDismiss) View.VISIBLE else View.GONE
        block.visibility = if (row.state == NearbyAskState.WAITING || row.state == NearbyAskState.YES_SENT) View.VISIBLE else View.GONE
        report.visibility = if (row.state == NearbyAskState.WAITING || row.state == NearbyAskState.YES_SENT) View.VISIBLE else View.GONE
    }

    dialog = nearbySheet(look, listOf(yes, notNow, dismissBtn, laterBtn, settings, block, report)) { column ->
        renderRow(initialRow)
        column.addView(bodyColumn)
    }

    var busy = false
    fun showError(error: NearbyError) {
        // The row changed under the sheet: the next page of rows shows what it is now.
        if (error == NearbyError.ASK_NOT_FOUND || error == NearbyError.ASK_WRONG_STATE) {
            host.onAsksChanged()
            return
        }
        errorLine.text = NearbyAskModel.askErrorText(error, texts)
        errorLine.visibility = View.VISIBLE
        settings.visibility = if (error == NearbyError.ASK_OFF) View.VISIBLE else View.GONE
        resizeNearbyDialogs()
    }
    settings.setOnClickListener { dialog.dismiss(); host.openAskSettings() }
    yes.setOnClickListener {
        if (busy) return@setOnClickListener
        busy = true; yes.isEnabled = false; notNow.isEnabled = false; errorLine.visibility = View.GONE
        host.answerAsk(currentRow.id, "yes") { answer ->
            runOnUiThread {
                if (isDestroyed) return@runOnUiThread
                busy = false; yes.isEnabled = true; notNow.isEnabled = true
                // Not saved: the yes holds and is sent once it is written.
                val notSaved = answer is NearbyAnswer.Failed && answer.error == NearbyError.NOT_SAVED
                if (answer is NearbyAnswer.Ok || notSaved) {
                    val state = (answer as? NearbyAnswer.Ok)?.value
                    NearbyPrefs.noteYesSent(this, currentRow.id)
                    host.onAsksChanged()
                    when (state) {
                        NearbyAskState.AGREED.wire -> {
                            dialog.dismiss()
                            host.onAskAgreed(currentRow.copy(state = NearbyAskState.AGREED))
                        }
                        NearbyAskState.NO_ROOM.wire -> renderRow(currentRow.copy(state = NearbyAskState.NO_ROOM))
                        else -> renderRow(currentRow.copy(state = NearbyAskState.YES_SENT, wasYesSent = true))
                    }
                    if (notSaved) showError(NearbyError.NOT_SAVED) else resizeNearbyDialogs()
                } else if (answer is NearbyAnswer.Failed) {
                    if (answer.error == NearbyError.BAD_NAME || answer.error == NearbyError.NO_NAME) {
                        dialog.dismiss()
                        host.onNeedsName(answer.error) {}
                    } else showError(answer.error)
                }
            }
        }
    }
    notNow.setOnClickListener {
        if (busy) return@setOnClickListener
        busy = true; yes.isEnabled = false; notNow.isEnabled = false; errorLine.visibility = View.GONE
        host.answerAsk(currentRow.id, "not_now") { answer ->
            runOnUiThread {
                if (isDestroyed) return@runOnUiThread
                busy = false; yes.isEnabled = true; notNow.isEnabled = true
                // "Not now" sends nothing, so there is nothing to wait for when it could not be saved.
                if (answer is NearbyAnswer.Failed && answer.error != NearbyError.NOT_SAVED) showError(answer.error)
                else {
                    host.onAsksChanged()
                    dialog.dismiss()
                }
            }
        }
    }
    dismissBtn.setOnClickListener {
        if (busy) return@setOnClickListener
        busy = true; dismissBtn.isEnabled = false
        host.dismissAsk(currentRow.id) { answer ->
            runOnUiThread {
                if (isDestroyed) return@runOnUiThread
                busy = false; dismissBtn.isEnabled = true
                val gone = answer is NearbyAnswer.Failed &&
                    (answer.error == NearbyError.NOT_SAVED || answer.error == NearbyError.ASK_NOT_FOUND)
                if (answer is NearbyAnswer.Ok || gone) {
                    host.onAsksChanged()
                    dialog.dismiss()
                } else {
                    errorLine.text = texts.text(NearbyMsg.TRY_AGAIN)
                    errorLine.visibility = View.VISIBLE
                    resizeNearbyDialogs()
                }
            }
        }
    }
    laterBtn.setOnClickListener { dialog.dismiss() }
    block.setOnClickListener {
        val fallback = texts.text(NearbyMsg.SOMEONE)
        val shownName = currentRow.displayName(fallback)
        val blockActions = object : NearbyActions {
            override fun openPerson(line: NearbyMessageLine) = Unit
            override fun copy(text: String) = Unit
            override fun report(line: NearbyMessageLine) = Unit
            override fun confirmBlock(line: NearbyMessageLine) = Unit
            override fun agreeRules(name: String, done: (NearbyError?) -> Unit) = Unit
            override fun changeName(name: String, done: (NearbyError?) -> Unit) = Unit
            override fun openTerms() = Unit
            override fun seenNewDay() = Unit
            override fun sendReport(report: NearbyReport, extra: String, blockAfter: Boolean, mailStarted: () -> Unit, done: (Boolean) -> Unit) = done(false)
            override fun contactWarning(name: String): String? = null
            override fun block(author: String, done: (Boolean) -> Unit) {
                host.blockAskAuthor(author, shownName, currentRow.signs, done)
            }
        }
        dialog.dismiss()
        showNearbyBlock(look, texts, shownName, currentRow.signs, currentRow.author, blockActions) { ok ->
            if (ok) host.onAsksChanged()
        }
    }
    report.setOnClickListener {
        dialog.dismiss()
        host.reportAsk(currentRow)
    }
    dialog.setOnDismissListener { onDismissed() }
    dialog.show()
    resizeNearbyDialogs()
    return NearbyAskRequestHandle({ currentRow }, dialog) { updated ->
        if (!dialog.isShowing) return@NearbyAskRequestHandle
        if (updated.state == NearbyAskState.AGREED) {
            dialog.dismiss()
            host.onAskAgreed(updated)
        } else if (updated.state == NearbyAskState.NOT_NOW ||
            (updated.state == NearbyAskState.EXPIRED && !updated.wasYesSent && updated.id !in NearbyPrefs.yesSentIds(this))) {
            dialog.dismiss()
        } else {
            renderRow(updated)
            resizeNearbyDialogs()
        }
    }
}

/**
 * The requests list sheet when multiple requests wait (or when opened from Chats Review).
 * Tapping a row opens its Request sheet or Agreed sheet.
 */
internal fun Activity.showNearbyAskRequestsListSheet(
    look: Look,
    texts: NearbyTexts,
    rows: List<NearbyAskRow>,
    onPick: (NearbyAskRow) -> Unit,
    onDismissed: () -> Unit = {},
): Dialog {
    lateinit var dialog: Dialog
    val close = lookSheetButton(this, look, ButtonStyle.QUIET, R.string.nearby_cancel)
    val yesSentIds = NearbyPrefs.yesSentIds(this)
    val fallback = texts.text(NearbyMsg.SOMEONE)
    dialog = nearbySheet(look, listOf(close)) { column ->
        column.addView(look.sheetTitle(this, texts.text(NearbyMsg.ASK_LIST_TITLE)))
        if (rows.isEmpty()) {
            column.addView(look.sheetText(this, texts.text(NearbyMsg.ASK_LIST_EMPTY)))
        } else {
            rows.forEach { row ->
                val name = row.displayName(fallback)
                val subtitle = NearbyAskModel.stateText(row, texts, yesSentIds).orEmpty()
                val item = LinearLayout(this@showNearbyAskRequestsListSheet).apply {
                    orientation = LinearLayout.VERTICAL
                    minimumHeight = look.px(56f)
                    gravity = Gravity.CENTER_VERTICAL
                    setPadding(look.px(4f), look.px(10f), look.px(4f), look.px(10f))
                    background = look.chatRipple(null)
                    isClickable = true
                    isFocusable = true
                    addView(look.personTitle(this@showNearbyAskRequestsListSheet, name, row.signs).apply {
                        textSize = 16.5f
                        setPadding(0, 0, 0, 0)
                        if (android.os.Build.VERSION.SDK_INT >= 28) isAccessibilityHeading = false
                    }, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
                    if (subtitle.isNotEmpty()) {
                        addView(look.sheetText(this@showNearbyAskRequestsListSheet, subtitle, look.soft, 14.5f))
                    }
                    contentDescription = listOf(name, NearbySafe.spokenSigns(row.signs), subtitle)
                        .filter { it.isNotBlank() }.joinToString(". ")
                    setOnClickListener { dialog.dismiss(); onPick(row) }
                }
                column.addView(item, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
            }
        }
    }
    close.setOnClickListener { dialog.dismiss() }
    dialog.setOnDismissListener { onDismissed() }
    dialog.show()
    resizeNearbyDialogs()
    return dialog
}

/**
 * The Agreed sheet ("You can write to Juniper"):
 * shows the Nearby warning, the 30-digit safety code (spoken digit-by-digit for TalkBack),
 * and the "Name on this phone" field with look-alike check, plus "Open chat" and "Later".
 */
internal fun Activity.showNearbyAskAgreedSheet(
    look: Look,
    texts: NearbyTexts,
    row: NearbyAskRow,
    host: NearbyAskHost,
    draftName: String? = null,
    onDismissed: () -> Unit = {},
): NearbyAskAgreedHandle {
    val publicKey = row.publicKey.orEmpty()
    val contactId = row.contact.orEmpty()
    val existingNames = host.contactNames()
    val existingKeys = host.savedContactKeys()
    val savedName = if (publicKey.isNotEmpty()) existingNames[publicKey] else null
    val content = NearbyAskModel.agreedSheet(
        row = row,
        savedName = savedName,
        existingContactKeys = existingKeys,
        existingContactNames = existingNames,
        ownCardName = host.ownCardName(),
        texts = texts,
    )
    lateinit var dialog: Dialog
    val later = lookSheetButton(this, look, ButtonStyle.QUIET, R.string.nearby_ask_later).apply {
        id = R.id.nearby_ask_later
    }
    val openChat = lookSheetButton(this, look, ButtonStyle.GO, R.string.nearby_ask_open_chat).apply {
        id = R.id.nearby_ask_open_chat
    }
    val codeGrid = PersonCodeGrid(this, look).apply {
        id = R.id.nearby_ask_code
        visibility = View.GONE
        isFocusable = true
    }
    val codeStatus = look.sheetText(this, getString(R.string.person_code_looking_up), look.soft, 14.5f)
    val nameInput = EditText(this).apply {
        id = R.id.nearby_ask_agreed_name
        background = look.chatShape(look.ground, 12f)
        setPadding(look.px(15f), look.px(12f), look.px(15f), look.px(12f))
        minHeight = look.px(50f)
        setTextSize(android.util.TypedValue.COMPLEX_UNIT_SP, 16.5f)
        typeface = look.text
        setTextColor(look.ink)
        setHintTextColor(look.soft)
        inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_CAP_SENTENCES
        // A long name wraps instead of running out of the field.
        setHorizontallyScrolling(false)
        maxLines = 3
        filters = arrayOf(InputFilter.LengthFilter(Contacts.MAX_NAME))
        setHint(R.string.contact_name_hint)
        val initial = draftName ?: content.initialName
        setText(initial)
        setSelection(initial.length)
    }
    val conflictLine = look.label(14.5f, look.wait, look.semibold).apply {
        accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
        if (content.conflictWarning != null) {
            text = content.conflictWarning
            visibility = View.VISIBLE
        } else {
            visibility = View.GONE
        }
    }

    dialog = nearbySheet(look, listOf(later, openChat)) { column ->
        column.addView(look.sheetTitle(this, content.title))
        column.addView(look.sheetText(this, content.body))
        column.addView(codeGrid, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply {
            topMargin = look.px(6f); bottomMargin = look.px(6f)
        })
        column.addView(codeStatus)
        column.addView(look.label(16f, look.ink, look.semibold).apply {
            text = content.nameLabel
            setPadding(0, look.px(8f), 0, look.px(4f))
        })
        column.addView(nameInput, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        column.addView(conflictLine, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply {
            topMargin = look.px(6f)
        })
    }

    fun trySaveName(requireValid: Boolean): String? {
        val typed = nameInput.text.toString().trim()
        if (typed.isEmpty()) return savedName ?: row.displayName(texts.text(NearbyMsg.SOMEONE))
        val currentNames = host.contactNames()
        val currentSaved = if (publicKey.isNotEmpty()) currentNames[publicKey] else null
        val (label, conflict) = NearbyAskModel.checkTypedContactName(
            typed = typed,
            publicKey = publicKey,
            existingSavedName = currentSaved,
            existingContactKeys = host.savedContactKeys(),
            existingContactNames = currentNames,
            ownCardName = host.ownCardName(),
            texts = texts,
        )
        if (conflict != null) {
            conflictLine.text = conflict
            conflictLine.visibility = View.VISIBLE
            resizeNearbyDialogs()
            return if (requireValid) null else (currentSaved ?: row.displayName(texts.text(NearbyMsg.SOMEONE)))
        }
        if (label != null && publicKey.isNotEmpty() && label != currentSaved) {
            host.saveContactName(publicKey, label)
        }
        return label ?: currentSaved ?: row.displayName(texts.text(NearbyMsg.SOMEONE))
    }

    later.setOnClickListener {
        trySaveName(requireValid = false)
        NearbyPrefs.noteAgreedSeen(this, row.id)
        host.onAsksChanged()
        dialog.dismiss()
    }
    openChat.setOnClickListener {
        val chosen = trySaveName(requireValid = true) ?: return@setOnClickListener
        NearbyPrefs.noteAgreedSeen(this, row.id)
        host.onAsksChanged()
        dialog.dismiss()
        if (contactId.isNotEmpty()) host.openChat(contactId, chosen)
    }
    dialog.setOnDismissListener { onDismissed() }
    dialog.show()
    resizeNearbyDialogs()
    if (publicKey.isNotEmpty()) {
        host.lookupVerificationCode(publicKey) { code ->
            runOnUiThread {
                if (isDestroyed || !dialog.isShowing) return@runOnUiThread
                when (code) {
                    is PersonSafetyCode.Shown -> {
                        val groups = safetyCodeGroups(code.text)
                        if (groups.isNotEmpty()) {
                            codeGrid.show(groups)
                            codeGrid.visibility = View.VISIBLE
                            codeStatus.visibility = View.GONE
                            val spoken = SpannableStringBuilder(getString(R.string.person_code_title)).append(": ")
                            groups.forEachIndexed { idx, digits ->
                                if (idx > 0) spoken.append(", ")
                                spoken.append(digits, TtsSpan.DigitsBuilder(digits).build(),
                                    android.text.Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
                            }
                            codeGrid.contentDescription = spoken
                            resizeNearbyDialogs()
                        }
                    }
                    is PersonSafetyCode.Failed -> {
                        codeStatus.text = getString(R.string.person_code_failed, code.error)
                    }
                    PersonSafetyCode.Loading -> {
                        codeStatus.text = getString(R.string.person_code_looking_up)
                    }
                    PersonSafetyCode.Unknown -> {
                        codeStatus.visibility = View.GONE
                    }
                }
            }
        }
    } else {
        codeStatus.visibility = View.GONE
    }
    return NearbyAskAgreedHandle(row.id, dialog) { nameInput.text.toString() }
}

/**
 * Report sheet for an incoming Ask-to-chat request: strictly what `nearby_ask_report_text` returns
 * (`name`, `signs`, `asked_at_ms`), plus optional note and Report / Report and block / Cancel.
 */
internal fun Activity.showNearbyAskReportSheet(
    look: Look,
    texts: NearbyTexts,
    row: NearbyAskRow,
    report: NearbyAskReport,
    host: NearbyAskHost,
    draftExtra: String = "",
    onDismissed: () -> Unit = {},
): NearbyAskReportHandle {
    lateinit var dialog: Dialog
    val send = lookSheetButton(this, look, ButtonStyle.GO, R.string.nearby_send_report)
    val sendBlock = lookSheetButton(this, look, ButtonStyle.FIX, R.string.nearby_report_and_block)
    val cancel = lookSheetButton(this, look, ButtonStyle.QUIET, R.string.nearby_cancel)
    val extra = EditText(this).apply {
        id = R.id.nearby_report_field
        background = look.chatShape(look.ground, 12f)
        setPadding(look.px(15f), look.px(12f), look.px(15f), look.px(12f))
        minHeight = look.px(50f)
        setTextSize(android.util.TypedValue.COMPLEX_UNIT_SP, 16.5f)
        typeface = look.text
        setTextColor(look.ink)
        setHintTextColor(look.soft)
        inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_MULTI_LINE
        maxLines = 4
        setHint(texts.text(NearbyMsg.REPORT_HINT))
        if (draftExtra.isNotEmpty()) {
            setText(draftExtra)
            setSelection(draftExtra.length)
        }
    }
    val fallback = texts.text(NearbyMsg.SOMEONE)
    val shownName = NearbySafe.askName(report.name, fallback)
    val clock = NearbyClock(ZoneId.systemDefault(), DateFormat.is24HourFormat(this))
    val timeText = report.askedAtMs?.let { clock.time(it) }.orEmpty()
    dialog = nearbySheet(look, listOf(cancel, send, sendBlock)) { column ->
        column.addView(look.sheetTitle(this, texts.text(NearbyMsg.ASK_REPORT_TITLE)))
        column.addView(look.personTitle(this, shownName, report.signs))
        if (timeText.isNotEmpty()) {
            column.addView(look.sheetText(this, timeText, look.soft, 14f))
        }
        column.addView(look.sheetText(this, texts.text(
            if (NearbyReports.askConnector != null) NearbyMsg.ASK_REPORT_INTRO else NearbyMsg.ASK_REPORT_INTRO_MAIL)))
        column.addView(extra, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = look.px(8f) })
        column.addView(look.sheetText(this, texts.text(NearbyMsg.ASK_REPORT_HELP)))
    }
    var handing = false
    fun offerBlock(): Dialog {
        val blockActions = object : NearbyActions {
            override fun openPerson(line: NearbyMessageLine) = Unit
            override fun copy(text: String) = Unit
            override fun report(line: NearbyMessageLine) = Unit
            override fun confirmBlock(line: NearbyMessageLine) = Unit
            override fun agreeRules(name: String, done: (NearbyError?) -> Unit) = Unit
            override fun changeName(name: String, done: (NearbyError?) -> Unit) = Unit
            override fun openTerms() = Unit
            override fun seenNewDay() = Unit
            override fun sendReport(report: NearbyReport, extra: String, blockAfter: Boolean, mailStarted: () -> Unit, done: (Boolean) -> Unit) = done(false)
            override fun contactWarning(name: String): String? = null
            override fun block(author: String, done: (Boolean) -> Unit) {
                host.blockAskAuthor(author, shownName, report.signs, done)
            }
        }
        return showNearbyBlock(look, texts, shownName, report.signs, row.author, blockActions) { ok ->
            if (ok) host.onAsksChanged()
        }
    }
    fun handed(blockAfter: Boolean) {
        if (handing) return
        handing = true; send.isEnabled = false; sendBlock.isEnabled = false
        val mailStarted = { if (blockAfter) host.stashPendingBlock(row.author, shownName, report.signs) }
        host.sendAskReport(report, extra.text.toString(), blockAfter, mailStarted) { ok ->
            runOnUiThread {
                handing = false; send.isEnabled = true; sendBlock.isEnabled = true
                if (!ok) {
                    if (blockAfter) {
                        dialog.dismiss()
                        val note = extra.text.toString()
                        val sheet = offerBlock()
                        // However the block sheet ends, the person learns that no report went out.
                        if (NearbyReports.askConnector == null) sheet.setOnDismissListener {
                            if (!isDestroyed && !isFinishing) NearbyReports.notSentAsk(this, report, note, timeText)
                        }
                    }
                    return@runOnUiThread
                }
                dialog.dismiss()
                if (blockAfter && NearbyReports.askConnector != null) {
                    offerBlock()
                }
            }
        }
    }
    cancel.setOnClickListener { dialog.dismiss() }
    send.setOnClickListener { handed(false) }
    sendBlock.setOnClickListener { handed(true) }
    dialog.setOnDismissListener { onDismissed() }
    dialog.show()
    resizeNearbyDialogs()
    return NearbyAskReportHandle(row.id, dialog) { extra.text.toString() }
}
