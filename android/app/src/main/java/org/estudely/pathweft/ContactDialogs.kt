package org.estudely.pathweft

import android.app.Activity
import android.app.AlertDialog
import android.content.ClipData
import android.content.ClipboardManager
import android.graphics.Bitmap
import android.graphics.Color
import android.graphics.Typeface
import android.text.InputFilter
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

    private fun askOwnName() {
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
                showMyCard()
            } else input.error = activity.getString(R.string.own_name_problem)
        }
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
        else request("contact_parse", JSONObject().put("peer", card)) { confirm(it) }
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

    private fun confirm(peer: JSONObject) {
        val key = peer.getString("public_key")
        val name = peer.optString("name").takeIf { it.isNotEmpty() && !peer.isNull("name") }
        val settings = JSONObject(NodeController.settings())
        val contacts = settings.optJSONArray("contacts").let { a -> (0 until (a?.length() ?: 0)).map { a!!.getString(it) } }
        val names = ContactNames.read(activity)
        val decision = Contacts.decide(contacts, names, key, name)
        val input = nameInput(if (decision == Contacts.Decision.New) name.orEmpty() else "")
        val column = column()
        text(column, "${name ?: "Unnamed"} · ${SavedMessages.shortId(peer.getString("id"))}")
        text(column, "Verification code").setTypeface(null, Typeface.BOLD)
        text(column, peer.getString("code"), mono = true).id = R.id.contact_code
        text(column, Contacts.codeAdvice())
        when (decision) {
            is Contacts.Decision.AlreadyContact -> text(column, "This key is already one of your contacts.")
            is Contacts.Decision.NameConflict -> text(column,
                "Warning: you already have a contact called \"${names[decision.existingKey]}\" with a different key " +
                    "(${SavedMessages.shortId(decision.existingKey)}). This is a different device or person; " +
                    "your existing contact will not be changed.")
            Contacts.Decision.New -> {}
        }
        text(column, "They must also add your card, or their replies will be dropped.")
        val builder = AlertDialog.Builder(activity).setTitle("Check before adding")
            .setView(ScrollView(activity).apply { addView(column) })
            .setNegativeButton("Cancel", null)
        if (decision == Contacts.Decision.AlreadyContact) {
            builder.show()
            return
        }
        text(column, activity.getString(R.string.contact_name_note))
        column.addView(input)
        val dialog = builder.setPositiveButton("Add contact", null).show()
        dialog.getButton(AlertDialog.BUTTON_POSITIVE).setOnClickListener {
            val label = Contacts.label(input.text.toString())
            val taken = label?.let { Contacts.similar(contacts, names, key, it) }
            if (taken != null) {
                input.error = activity.getString(R.string.contact_name_taken, names[taken])
                return@setOnClickListener
            }
            dialog.dismiss()
            NodeController.submit("add_contact", JSONObject().put("public_key", key)) { response ->
                // Also when this screen is gone: the name belongs to the new contact.
                activity.runOnUiThread {
                    if (response.optBoolean("ok")) {
                        ContactNames.save(activity, key, label)
                        Toast.makeText(activity, "Contact added", Toast.LENGTH_SHORT).show()
                    } else Toast.makeText(activity, response.optString("error", "Could not add contact"), Toast.LENGTH_LONG).show()
                }
            }
        }
    }

    private fun qrBitmap(rows: JSONArray): Bitmap {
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
