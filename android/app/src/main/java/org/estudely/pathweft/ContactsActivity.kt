package org.estudely.pathweft

import android.app.Activity
import android.app.AlertDialog
import android.os.Bundle
import android.text.InputFilter
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.widget.Button
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import android.widget.Toast
import org.json.JSONArray
import org.json.JSONObject

/** Owner-only screen listing pinned contacts and the personal block list (E-14). */
class ContactsActivity : Activity() {
    private lateinit var root: LinearLayout
    private lateinit var activeList: LinearLayout
    private lateinit var blockedList: LinearLayout
    private var renderSeq = 0

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        NodeController.initialize(this)
        root = LinearLayout(this).apply {
            id = R.id.contacts_screen_list
            orientation = LinearLayout.VERTICAL
            val padding = (16 * resources.displayMetrics.density).toInt()
            setPadding(padding, padding, padding, padding)
        }
        setScreen(ScrollView(this).apply { addView(root) })
    }

    override fun onResume() {
        super.onResume()
        render()
    }

    private fun render() {
        val seq = ++renderSeq
        val density = resources.displayMetrics.density
        root.removeAllViews()
        root.addView(TextView(this).apply {
            setText(R.string.contacts_title)
            textSize = 24f
        })
        root.addView(TextView(this).apply {
            setText(R.string.contacts_intro)
            setPadding(0, (8 * density).toInt(), 0, (12 * density).toInt())
        })
        root.addView(TextView(this).apply {
            setText(R.string.contacts_active_title)
            textSize = 20f
            setPadding(0, (8 * density).toInt(), 0, (4 * density).toInt())
        })
        activeList = LinearLayout(this).apply {
            id = R.id.contacts_active_list
            orientation = LinearLayout.VERTICAL
        }
        root.addView(activeList)

        root.addView(TextView(this).apply {
            setText(R.string.contacts_blocked_title)
            textSize = 20f
            setPadding(0, (24 * density).toInt(), 0, (4 * density).toInt())
        })
        root.addView(TextView(this).apply {
            setText(R.string.contacts_blocked_intro)
            setPadding(0, 0, 0, (8 * density).toInt())
        })
        blockedList = LinearLayout(this).apply {
            id = R.id.contacts_blocked_list
            orientation = LinearLayout.VERTICAL
        }
        root.addView(blockedList)

        val keys = JSONObject(NodeController.settings()).optJSONArray("contacts") ?: JSONArray()
        NodeController.submit("contact_ids", JSONObject().put("keys", keys)) { idsResponse ->
            NodeController.submit("contact_blocks") { blocksResponse ->
                runOnUiThread {
                    if (isFinishing || isDestroyed || seq != renderSeq) return@runOnUiThread
                    activeList.removeAllViews()
                    blockedList.removeAllViews()
                    if (!idsResponse.optBoolean("ok")) {
                        activeList.addView(TextView(this).apply {
                            text = idsResponse.optString("error", "Contacts could not be read")
                        })
                        return@runOnUiThread
                    }
                    if (!blocksResponse.optBoolean("ok")) {
                        blockedList.addView(TextView(this).apply {
                            text = blocksResponse.optString("error", "Block list could not be read")
                        })
                        return@runOnUiThread
                    }
                    val found = idsResponse.getJSONObject("result").getJSONArray("contacts")
                    val split = ContactChoices.split(List(found.length()) {
                        val item = found.getJSONObject(it)
                        ContactChoices.Entry(
                            item.getString("key"),
                            item.optString("id").ifEmpty { null },
                            item.optString("error").ifEmpty { null },
                        )
                    })
                    split.problem?.let { problem ->
                        activeList.addView(TextView(this).apply {
                            text = problem
                            setPadding(0, 0, 0, (8 * density).toInt())
                        })
                    }
                    val blockedIds = ContactBlocks.parseBlockedIds(blocksResponse)
                    val sections = ContactBlocks.buildSections(
                        split.usable,
                        blockedIds,
                        ContactNames.read(this),
                        NodeController.mappedMailboxLabels(),
                    )
                    if (sections.active.isEmpty()) {
                        activeList.addView(TextView(this).apply { setText(R.string.contacts_active_empty) })
                    } else {
                        for (entry in sections.active) {
                            activeList.addView(Button(this).apply {
                                isAllCaps = false
                                text = ContactBlocks.describeActive(entry)
                                setOnClickListener { confirmBlock(entry) }
                            })
                            addContactActions(activeList, entry)
                        }
                    }
                    if (sections.blocked.isEmpty()) {
                        blockedList.addView(TextView(this).apply { setText(R.string.contacts_blocked_empty) })
                    } else {
                        for (entry in sections.blocked) {
                            blockedList.addView(Button(this).apply {
                                isAllCaps = false
                                text = ContactBlocks.describeBlocked(entry)
                                setOnClickListener { confirmUnblock(entry) }
                            })
                            if (entry.key != null) addContactActions(blockedList, entry)
                        }
                    }
                }
            }
        }
    }

    private fun addContactActions(list: LinearLayout, entry: ContactBlocks.Entry) {
        val actions = LinearLayout(this)
        fun action(viewId: Int, label: String, open: () -> Unit) = actions.addView(Button(this).apply {
            id = viewId
            isAllCaps = false
            text = label
            contentDescription = "$label for ${ContactBlocks.displayName(entry)}"
            setOnClickListener { open() }
        }, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f))
        action(R.id.contact_rename, getString(R.string.contact_rename)) { rename(entry) }
        action(R.id.contact_mailbox_drop, ContactMailboxDrop.TITLE) { ContactMailboxDropDialog(this, entry).show() }
        action(R.id.contact_report, getString(R.string.report)) { TermsDialogs(this).report("person ${entry.id}") }
        list.addView(actions)
    }

    private fun rename(entry: ContactBlocks.Entry) {
        val key = entry.key ?: return
        val names = ContactNames.read(this)
        val input = EditText(this).apply {
            id = R.id.contact_name
            setHint(R.string.contact_name_hint)
            isSingleLine = true
            filters = arrayOf(InputFilter.LengthFilter(Contacts.MAX_NAME))
            setText(names[key].orEmpty())
        }
        val dialog = AlertDialog.Builder(this)
            .setTitle(getString(R.string.contact_rename_title, SavedMessages.shortId(entry.id)))
            .setMessage(R.string.contact_name_note)
            .setView(input)
            .setNegativeButton(android.R.string.cancel, null)
            .setPositiveButton(R.string.contact_rename_save, null)
            .show()
        dialog.getButton(AlertDialog.BUTTON_POSITIVE).setOnClickListener {
            val label = Contacts.label(input.text.toString())
            val keys = JSONObject(NodeController.settings()).optJSONArray("contacts") ?: JSONArray()
            val taken = label?.let { Contacts.similar(List(keys.length(), keys::getString), names, key, it) }
            if (taken != null) {
                input.error = getString(R.string.contact_name_taken, names[taken])
                return@setOnClickListener
            }
            ContactNames.save(this, key, label)
            dialog.dismiss()
            render()
        }
    }

    private fun confirmBlock(entry: ContactBlocks.Entry) {
        AlertDialog.Builder(this)
            .setTitle(getString(R.string.contacts_block_title, ContactBlocks.displayName(entry)))
            .setMessage(ContactBlocks.blockConfirmMessage(entry))
            .setPositiveButton(R.string.contacts_block_action) { _, _ ->
                val payload = JSONObject().put("contact", entry.id)
                entry.key?.let { payload.put("public_key", it) }
                NodeController.submit("contact_block", payload) { response ->
                    runOnUiThread {
                        if (isFinishing || isDestroyed) return@runOnUiThread
                        val message = if (response.optBoolean("ok")) NodeController.lastMessage
                        else response.optString("error", "Could not block contact")
                        Toast.makeText(this, message, Toast.LENGTH_LONG).show()
                        render()
                    }
                }
            }
            .setNegativeButton(android.R.string.cancel, null)
            .show()
    }

    private fun confirmUnblock(entry: ContactBlocks.Entry) {
        AlertDialog.Builder(this)
            .setTitle(getString(R.string.contacts_unblock_title, ContactBlocks.displayName(entry)))
            .setMessage(ContactBlocks.unblockConfirmMessage(entry))
            .setPositiveButton(R.string.contacts_unblock_action) { _, _ ->
                NodeController.submit("contact_unblock", JSONObject().put("contact", entry.id)) { response ->
                    runOnUiThread {
                        if (isFinishing || isDestroyed) return@runOnUiThread
                        val message = if (response.optBoolean("ok")) NodeController.lastMessage
                        else response.optString("error", "Could not unblock contact")
                        Toast.makeText(this, message, Toast.LENGTH_LONG).show()
                        render()
                    }
                }
            }
            .setNegativeButton(android.R.string.cancel, null)
            .show()
    }
}
