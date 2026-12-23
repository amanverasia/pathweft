package org.estudely.pathweft

import android.app.Activity
import android.app.AlertDialog
import android.app.Dialog
import android.content.ClipData
import android.content.ClipboardManager
import android.graphics.Bitmap
import android.graphics.Color
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.text.InputFilter
import android.text.SpannableStringBuilder
import android.text.style.TtsSpan
import android.view.Gravity
import android.view.Window
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.text.InputType
import android.view.View
import android.view.WindowManager
import android.view.inputmethod.EditorInfo
import android.widget.EditText
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import android.widget.Toast
import org.json.JSONArray
import org.json.JSONObject

/**
 * A stop for one person that must survive the app dying between saving the contact and revoking their
 * internet binding (the Add sheet's switch off). It is written with `commit()` before the contact is
 * saved, under the `pending:<key>` name [NodeController] already retries: `startInternet` runs every
 * pending entry on every start, so a revoke left behind runs at the next start even if this process
 * died in between. Cleared here as soon as the revoke answers ok, and if saving the contact fails.
 */
internal fun queuePendingInternetRevoke(activity: Activity, key: String) {
    val prefs = activity.getSharedPreferences("internet", Activity.MODE_PRIVATE)
    if (prefs.getString("pending:$key", null) == "block") return
    prefs.edit().putString("pending:$key", "revoke").commit()
}

internal fun clearPendingInternetRevoke(activity: Activity, key: String) {
    val prefs = activity.getSharedPreferences("internet", Activity.MODE_PRIVATE)
    if (prefs.getString("pending:$key", null) != "revoke") return
    prefs.edit().remove("pending:$key").apply()
}

/** Share your contact card as a QR code, and add a contact from someone else's card. */
class ContactDialogs(
    private val activity: Activity,
    private val scan: () -> Unit = {},
    /** Called before a pasted or scanned internet invite is looked at, so Pathweft can start for it. */
    private val onInvite: () -> Unit = {},
) {
    private fun request(operation: String, payload: JSONObject, action: (JSONObject) -> Unit) {
        NodeController.submit(operation, payload) { response ->
            activity.ifOpen {
                if (response.optBoolean("ok")) action(response.getJSONObject("result"))
                else Toast.makeText(activity, response.optString("error", "Operation failed"), Toast.LENGTH_LONG).show()
            }
        }
    }

    private fun column(): LinearLayout = LinearLayout(activity).apply {
        orientation = LinearLayout.VERTICAL
        setPadding(48, 24, 48, 24)
    }

    private fun text(column: LinearLayout, value: String, mono: Boolean = false) = TextView(activity).apply {
        text = value
        setPadding(0, 12, 0, 12)
        setTextIsSelectable(true)
        if (mono) typeface = Typeface.MONOSPACE
        column.addView(this)
    }

    private fun nameInput(value: String) = EditText(activity).apply {
        id = R.id.contact_name
        setHint(R.string.contact_name_hint)
        isSingleLine = true
        filters = arrayOf(InputFilter.LengthFilter(Contacts.MAX_NAME))
        setText(value)
    }

    /** The first time, ask for the name to put on the card. */
    fun showMyCard() {
        val name = ContactNames.own(activity) ?: return askOwnName()
        request("contact_card", JSONObject().apply { if (name.isNotEmpty()) put("name", name) }) { showCard(it) }
    }

    /** Ask for the name to put on the own card (the Together page's Change); [done] runs after it is saved. */
    fun askOwnName(done: () -> Unit = { showMyCard() }) {
        val input = nameInput(ContactNames.own(activity).orEmpty())
        val dialog = AlertDialog.Builder(activity).setTitle(R.string.own_name_title).setMessage(R.string.own_name_note)
            .setView(column().apply { addView(input) })
            .setNegativeButton(android.R.string.cancel, null)
            .setPositiveButton(R.string.own_name_show, null).show()
        dialog.getButton(AlertDialog.BUTTON_POSITIVE).setOnClickListener {
            val name = Contacts.cardName(input.text.toString())
            if (Contacts.cardNameAllowed(name)) {
                ContactNames.saveOwn(activity, name)
                dialog.dismiss()
                done()
            } else input.error = activity.getString(R.string.own_name_problem)
        }
    }

    /** The own card's QR rows for the Together page, asking for the name on the card first when there is none. */
    fun requestMyCard(done: () -> Unit, card: (JSONObject) -> Unit) {
        val name = ContactNames.own(activity)
        if (name == null) askOwnName(done) else request("contact_card",
            JSONObject().apply { if (name.isNotEmpty()) put("name", name) }, card)
    }

    private fun showCard(result: JSONObject) {
        val card = result.getString("card")
        val column = column()
        text(column, "Let the other person scan this in person. Scanning in person is what makes it trustworthy.")
        column.addView(ImageView(activity).apply {
            id = R.id.contact_qr
            setImageBitmap(qrBitmap(result.getJSONArray("qr")))
            adjustViewBounds = true
            contentDescription = "Your contact QR code"
        })
        text(column, card, mono = true).id = R.id.contact_card_text
        AlertDialog.Builder(activity).setTitle("My contact card")
            .setView(ScrollView(activity).apply { addView(column) })
            .setNegativeButton("Close", null)
            .setNeutralButton(R.string.own_name_change) { _, _ -> askOwnName() }
            .setPositiveButton("Copy card") { _, _ ->
                activity.getSystemService(ClipboardManager::class.java)
                    .setPrimaryClip(ClipData.newPlainText("Pathweft contact card", card))
                Toast.makeText(activity, "Contact card copied", Toast.LENGTH_SHORT).show()
            }.show()
    }

    fun showAdd() {
        val input = EditText(activity).apply {
            id = R.id.contact_card_input
            setHint(R.string.add_person_paste_hint)
            protectInput(multiLine = true)
            typeface = Typeface.MONOSPACE
            textSize = 12f
        }
        val dialog = AlertDialog.Builder(activity).setTitle(R.string.add_person_paste_title)
            .setMessage(R.string.add_person_paste_message)
            .setView(input)
            .setNegativeButton("Cancel", null)
            .setNeutralButton("Scan") { _, _ -> scan() }
            .setPositiveButton("Check") { _, _ -> check(input.text.toString().trim()) }.create()
        dialog.window?.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        dialog.setOnDismissListener { input.text.clear() }
        dialog.show()
    }

    fun check(card: String) {
        if (card.length > MAX_PASTED_CHARS) {
            activity.notice(R.string.internet_too_large)
            return
        }
        val invite = inviteToken(card)
        if (invite != null) {
            onInvite()
            inspect(invite)
        }
        else request("contact_parse", JSONObject().put("peer", card)) { peer ->
            // Read current internet state from disk/bridge so the switch never starts from a stale default.
            NodeController.internetAsk("internet_status") { reply ->
                activity.ifOpen {
                    val enabled = if (reply.optBoolean("ok")) {
                        reply.optJSONObject("result")?.let { InternetModel(it).enabled } ?: NodeController.internet.enabled
                    } else NodeController.internet.enabled
                    confirm(peer, enabled)
                }
            }
        }
    }

    private fun inspect(invite: String, offerEnable: Boolean = true) {
        fun enable() = activity.explainInternet { inspect(invite, offerEnable = false) }
        NodeController.internetAsk("internet_invite_inspect", JSONObject().put("text", invite)) { reply ->
            activity.ifOpen {
                val error = reply.optString("error")
                when {
                    reply.optBoolean("ok") -> activity.internetCall("internet_status") {
                        // Inspection can succeed even before this phone has enrolled.
                        val model = InternetModel(it)
                        if (offerEnable && model.state == "off") enable()
                        else activity.showApproval(reply.getJSONObject("result"), model, invite) {}
                    }
                    offerEnable && error == "internet:off" -> enable()
                    else -> activity.notice(internetError(error))
                }
            }
        }
    }

    /**
     * The Add sheet after a scan (design 4.5): the safety code in six groups, the name, and the internet
     * switch. The code check, the name-conflict text and the already-a-contact behaviour stay as they were.
     */
    private fun confirm(peer: JSONObject, internetEnabled: Boolean) {
        val key = peer.getString("public_key")
        val name = peer.optString("name").takeIf { it.isNotEmpty() && !peer.isNull("name") }
        val settings = JSONObject(NodeController.settings())
        val contacts = settings.optJSONArray("contacts").let { a -> (0 until (a?.length() ?: 0)).map { a!!.getString(it) } }
        val names = ContactNames.read(activity)
        val decision = Contacts.decide(contacts, names, key, name)
        val already = decision is Contacts.Decision.AlreadyContact
        val look = Look(activity)
        val title = if (name != null) activity.getString(R.string.add_sheet_title_named, name)
            else activity.getString(R.string.add_sheet_title)
        val dialog = Dialog(activity).apply {
            requestWindowFeature(Window.FEATURE_NO_TITLE)
            setTitle(title)
        }
        dialog.setOwnerActivity(activity)
        val column = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(look.px(20f), look.px(12f), look.px(20f), look.px(20f))
        }
        fun running(color: Int, value: String) = look.internetRunning(color).apply {
            text = value
            setPadding(0, look.px(4f), 0, look.px(4f))
        }
        column.addView(look.label(20f, look.ink, look.semibold).apply {
            letterSpacing = -0.018f
            text = title
            look.heading(this)
            setPadding(0, 0, 0, look.px(6f))
        })
        if (!already) column.addView(running(look.ink, "${name ?: "Unnamed"} · ${SavedMessages.shortId(peer.getString("id"))}"))
        column.addView(look.internetRunning(look.soft).apply {
            text = activity.getString(R.string.internet_code)
            look.heading(this)
            setPadding(0, look.px(8f), 0, look.px(2f))
        })
        val groups = peer.getString("code").trim().split(Regex("\\s+")).filter { it.isNotEmpty() }
        val spoken = SpannableStringBuilder(activity.getString(R.string.internet_code)).append(": ")
        groups.forEachIndexed { index, digits ->
            if (index > 0) spoken.append(", ")
            spoken.append(digits, TtsSpan.DigitsBuilder(digits).build(), android.text.Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
        }
        column.addView(PersonCodeGrid(activity, look).apply {
            id = R.id.contact_code
            show(groups)
            contentDescription = spoken
            isFocusable = true
            accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
            setPadding(0, look.px(2f), 0, look.px(6f))
        }, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        if (name != null) column.addView(running(look.soft, activity.getString(R.string.add_sheet_same_digits, name)))
        column.addView(running(look.soft, Contacts.codeAdvice()))
        when (decision) {
            is Contacts.Decision.AlreadyContact -> column.addView(running(look.ink, "This key is already one of your contacts."))
            is Contacts.Decision.NameConflict -> column.addView(running(look.wait,
                "Warning: you already have a contact called \"${names[decision.existingKey]}\" with a different key " +
                    "(${SavedMessages.shortId(decision.existingKey)}). This is a different device or person; " +
                    "your existing contact will not be changed."))
            Contacts.Decision.New -> {}
        }
        column.addView(running(look.soft, "They must also add your card, or their replies will be dropped."))
        val switch = if (already) null else AddInternetSwitch(internetEnabled)
        var switchRow: InternetDynamicSwitchRow? = null
        fun bindSwitch() {
            val row = switchRow ?: return
            val state = switch ?: return
            val text = when (state.textKind) {
                AddInternetSwitch.TextKind.ON -> if (name != null)
                    activity.getString(R.string.add_sheet_also_on_named, name) else activity.getString(R.string.add_sheet_also_on)
                AddInternetSwitch.TextKind.OFF -> if (name != null)
                    activity.getString(R.string.add_sheet_also_off_named, name) else activity.getString(R.string.add_sheet_also_off)
            }
            row.bind(activity.getString(R.string.add_sheet_also_title), text, state.on)
        }
        if (!already) {
            val input = nameInput(if (decision == Contacts.Decision.New) name.orEmpty() else "")
            column.addView(running(look.soft, activity.getString(R.string.contact_name_note)))
            column.addView(input)
            val row = look.internetDynamicSwitchRow(activity)
            row.onToggle = { requested ->
                switch?.let { state ->
                    when (state.toggle(requested)) {
                        AddInternetSwitch.Toggle.APPLIED -> bindSwitch()
                        // Turning it on opens the Turn on sheet first; cancelling leaves the switch off.
                        AddInternetSwitch.Toggle.NEEDS_TURN_ON_SHEET ->
                            activity.explainInternet { state.sheetTurnedOn(); bindSwitch() }
                    }
                }
            }
            switchRow = row
            column.addView(row)
            bindSwitch()
            val buttons = LinearLayout(activity).apply {
                orientation = LinearLayout.HORIZONTAL
                gravity = Gravity.CENTER_VERTICAL
                setPadding(0, look.px(12f), 0, 0)
                addView(look.internetTextButton(context, activity.getString(android.R.string.cancel), look.live) { dialog.dismiss() },
                    LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f))
                addView(look.internetFilledButton(context,
                    if (name != null) activity.getString(R.string.add_sheet_add_named, name)
                    else activity.getString(R.string.add_sheet_add)) {
                    val label = Contacts.label(input.text.toString())
                    val taken = label?.let { Contacts.similar(contacts, names, key, it) }
                    if (taken != null) {
                        input.error = activity.getString(R.string.contact_name_taken, names[taken])
                        return@internetFilledButton
                    }
                    val revoke = switch?.afterAdd() == AddInternetSwitch.AfterAdd.REVOKE_AFTER_ADD
                    val setup = !revoke && switch?.on == true
                    dialog.dismiss()
                    fun submitAdd() {
                        try {
                            NodeController.submit("add_contact", JSONObject().put("public_key", key)) { response ->
                                // Also when this screen is gone: the name belongs to the new contact.
                                activity.runOnUiThread {
                                    if (response.optBoolean("ok")) {
                                        ContactNames.save(activity, key, label)
                                        Toast.makeText(activity, "Contact added", Toast.LENGTH_SHORT).show()
                                        if (setup) {
                                            clearPendingInternetRevoke(activity, key)
                                            NodeController.internetAsk("internet_contact_setup", JSONObject().put("public_key", key)) {}
                                        }
                                    } else {
                                        if (revoke) clearPendingInternetRevoke(activity, key)
                                        Toast.makeText(activity, response.optString("error", "Could not add contact"), Toast.LENGTH_LONG).show()
                                    }
                                }
                            }
                        } catch (_: java.util.concurrent.RejectedExecutionException) {
                            if (revoke) clearPendingInternetRevoke(activity, key)
                            activity.runOnUiThread {
                                Toast.makeText(activity, "Pathweft is busy. Try again.", Toast.LENGTH_LONG).show()
                            }
                        }
                    }
                    if (revoke) {
                        // Persist and apply the stop BEFORE adding the contact, so an offer can never slip out
                        // on a nearby link in the window between add_contact and revoke. If revoke fails while
                        // the node is running, abort instead of adding without the stop in place.
                        queuePendingInternetRevoke(activity, key)
                        NodeController.internetAsk("internet_contact_revoke", JSONObject().put("public_key", key).put("block", false)) { reply ->
                            if (reply.optBoolean("ok")) {
                                clearPendingInternetRevoke(activity, key)
                                submitAdd()
                            } else {
                                clearPendingInternetRevoke(activity, key)
                                activity.runOnUiThread {
                                    Toast.makeText(activity, activity.getString(internetError(reply.optString("error"))), Toast.LENGTH_LONG).show()
                                }
                            }
                        }
                    } else submitAdd()
                }, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f).apply { marginStart = look.px(12f) })
            }
            column.addView(buttons)
        } else {
            column.addView(look.internetTextButton(activity, activity.getString(android.R.string.cancel), look.live) { dialog.dismiss() },
                LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = look.px(12f) })
        }
        column.background = GradientDrawable().apply {
            shape = GradientDrawable.RECTANGLE
            cornerRadii = floatArrayOf(look.dp(20f), look.dp(20f), look.dp(20f), look.dp(20f), 0f, 0f, 0f, 0f)
            setColor(look.ground)
        }
        val scrollView = CappedSheetScrollView(activity).apply { addView(column) }
        dialog.setContentView(scrollView)
        dialog.window?.apply {
            setLayout(MATCH_PARENT, WRAP_CONTENT)
            setGravity(Gravity.BOTTOM)
            setBackgroundDrawable(android.graphics.drawable.ColorDrawable(0))
            @Suppress("DEPRECATION") addFlags(android.view.WindowManager.LayoutParams.FLAG_DIM_BEHIND)
            attributes = attributes.apply { dimAmount = 0.45f }
        }
        dialog.show()
    }

    internal fun qrBitmap(rows: JSONArray): Bitmap {
        val size = rows.length()
        val scale = 12
        val pixels = IntArray(size * size * scale * scale)
        for (y in 0 until size * scale) for (x in 0 until size * scale) {
            val dark = rows.getString(y / scale)[x / scale] == '1'
            pixels[y * size * scale + x] = if (dark) Color.BLACK else Color.WHITE
        }
        return Bitmap.createBitmap(pixels, size * scale, size * scale, Bitmap.Config.ARGB_8888)
    }
}

internal fun EditText.protectInput(multiLine: Boolean = false) {
    isSaveEnabled = false
    importantForAutofill = View.IMPORTANT_FOR_AUTOFILL_NO
    // A pasted card or invite is long: keep it readable on several lines before Check.
    inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS or
        (if (multiLine) InputType.TYPE_TEXT_FLAG_MULTI_LINE else 0)
    imeOptions = imeOptions or EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING
}
