package org.estudely.pathweft

import android.app.Activity
import android.app.AlertDialog
import android.content.Intent
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.text.InputFilter
import android.text.format.DateFormat
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.widget.EditText
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.Toast
import org.json.JSONArray
import org.json.JSONObject
import java.time.ZoneId
import java.util.Locale
import java.util.concurrent.Executors
import java.util.concurrent.RejectedExecutionException

/**
 * The page of one person (D-56, "Person"; picture `mine/person-*.png`): the path from this phone to them, when it was
 * found and when they last answered; Write; the safety code; whether keys change as you write, with the restart
 * answers and the strict choice; the apps that may reach them; Block or Unblock; and Rename, Mailbox drop-off and
 * Report behind the three dots. It replaces the Contacts screen: a tap on a person opens this page and never blocks.
 *
 * While the page is in front it asks the node about this one person every few seconds with `watching`, so the node
 * looks for them when there is no path, and only for them. Nothing is asked while it is away.
 */
class PersonActivity : Activity() {
    private val handler = Handler(Looper.getMainLooper())
    private val texts by lazy { PersonResourceTexts(resources) }
    private val pageTexts by lazy { ResourcePageTexts(resources) }
    private val sessionDialogs by lazy { SecureSessionDialogs(this) { show() } }
    private val terms by lazy { TermsDialogs(this) }
    private val pageWorker = Executors.newSingleThreadExecutor { task ->
        Thread(task, "person-pages").apply { isDaemon = true }
    }
    private lateinit var look: Look
    private lateinit var head: PersonHead
    private lateinit var rows: PersonRowList
    private lateinit var menu: PersonMenu
    private lateinit var person: String
    private var shown: PersonScreen? = null

    // What the page was told last. Everything is read again where it lives; nothing here is a second memory.
    private var known: PersonInput.Known? = null
    private var knownKey: String? = null
    private var knownRetryAt = 0L
    /** A read of the person is under way: the node is not asked meanwhile, because a block may have changed them. */
    private var reading = false
    /** Why the last read failed, until one works. */
    private var readError: String? = null
    /** Between onResume and onPause. */
    private var front = false
    private var reply: PersonReply? = null
    private var code: PersonSafetyCode = PersonSafetyCode.Unknown
    private var safetyCheckAfterCode = false
    private var safetyPendingName = ""
    private var codeKey: String? = null
    private var apps: List<String>? = null
    private val appNames = HashMap<String, String>()
    private var askedAt = 0L
    private var asking = false
    /** The last internet status read while this page is in front; null until the first one answers. */
    private var internetModel: InternetModel? = null
    private var internetAt = 0L
    private var internetReading = false
    /** E-148 V: this contact's published list for the Pages row; read while the page is in front, not blocked. */
    private var pagesShelf: PageShelf? = null
    private var pagesAt = 0L
    private var pagesReading = false
    /** The relay-change row for this person, once read, for the card's Review. */
    private var relayRow: JSONObject? = null
    private var relayHosts: String? = null
    /** Said in the card when the bridge could send nothing now; cleared when the state leaves stopped. */
    private var setupNotice: String? = null
    /** The last tap on the internet card: a second tap inside a second does nothing. */
    private var internetTapAt = 0L
    private var slowAt = 0L
    private var flowStatus: PairStatus? = null
    private var oneSidedAt = 0L
    private var oneSidedReading = false
    /** False once the node said that it does not know the field `contact` yet (before the engine part of step 2). */
    private var nodeKnowsContact = true
    /** Grows whenever the page comes to the front or leaves it; an answer that belongs to an earlier one is dropped. */
    private var generation = 0

    private val tick = object : Runnable {
        override fun run() {
            NodeController.poll()
            refresh()
            show()
            handler.postDelayed(this, TICK_MS)
        }
    }

    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        NodeController.initialize(this)
        person = intent.getStringExtra(EXTRA_CONTACT).orEmpty()
        if (person.isEmpty()) { finish(); return }
        look = Look(this)
        head = PersonHead(this, look, back = { finish() }, more = { menu.show(shown?.menu.orEmpty()) })
        head.title.text = intent.getStringExtra(EXTRA_NAME)?.takeIf { it.isNotBlank() } ?: SavedMessages.shortId(person)
        menu = PersonMenu(head.more, look) { act(it) }
        val list = LinearLayout(this).apply {
            id = R.id.person_list
            orientation = LinearLayout.VERTICAL
            setPadding(0, 0, 0, look.px(24f))
        }
        rows = PersonRowList(list, look, actions)
        val root = LinearLayout(this).apply {
            id = R.id.person_screen
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(look.ground)
            addView(head, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
            addView(ScrollView(this@PersonActivity).apply { id = R.id.person_scroll; addView(list) },
                LinearLayout.LayoutParams(MATCH_PARENT, 0, 1f))
        }
        setScreen(root)
    }

    override fun onResume() {
        super.onResume()
        if (!::look.isInitialized) return
        generation++
        front = true
        reading = false
        internetReading = false
        pagesReading = false
        pagesAt = 0
        knownKey = null
        askedAt = 0
        slowAt = 0
        internetAt = 0
        oneSidedAt = 0
        oneSidedReading = false
        // The restart rows of now, so that the strict choice and a waiting request are not those of 30 seconds ago.
        if (NodeController.running) try { NodeController.submit("sessions") { ifOpen { show() } } } catch (_: RejectedExecutionException) { }
        handler.post(tick)
    }

    /** Nothing is asked of the node while the page is away, so it stops looking for the person by itself. */
    override fun onPause() {
        generation++
        front = false
        asking = false
        oneSidedReading = false
        pagesReading = false
        handler.removeCallbacks(tick)
        if (::menu.isInitialized) menu.dismiss()
        super.onPause()
    }

    // The data.

    private fun refresh() {
        val now = SystemClock.elapsedRealtime()
        val seq = generation
        val running = NodeController.running
        if (!running) reply = null
        // Who the person is, whether they are blocked and their name are read again when the contacts or names change.
        val key = NodeController.contactSettings() + ContactNames.read(this) + running
        if (key != knownKey && now >= knownRetryAt) { knownKey = key; load(seq) }
        val current = known
        val payload = PersonModel.ask(person, current, front, running, reading, nodeKnowsContact)
        if (payload != null && !asking && now - askedAt >= ASK_MS) {
            asking = true
            askedAt = now
            NodeController.askAll("network", payload, "people") { answer ->
                runOnUiThread {
                    if (seq != generation) return@runOnUiThread
                    asking = false
                    when {
                        answer.optBoolean("ok") -> answer.optJSONObject("result")?.let { reply = PersonReply.parse(it, person); show() }
                        nodeKnowsContact && PersonReply.lacksContact(answer.optString("error")) -> { nodeKnowsContact = false; askedAt = 0 }
                    }
                }
            }
        }
        val pinned = current?.key
        if (pinned != null && pinned != codeKey) readCode(pinned)
        if (now - slowAt >= SLOW_MS) { slowAt = now; apps = readApps() }
        if (current?.key != null && !current.blocked && !pagesReading && now - pagesAt >= SLOW_MS) {
            pagesAt = now
            readShelf(seq)
        }
        // The internet card: read again while the page is in front (the tick stops with onPause), never in the background.
        if (!internetReading && now - internetAt >= SLOW_MS) { internetAt = now; readInternet(seq) }
        if (!oneSidedReading && now - oneSidedAt >= SLOW_MS) { oneSidedAt = now; readOneSided(seq) }
    }

    private fun readShelf(seq: Int) {
        pagesReading = true
        try {
            pageWorker.execute {
                val shelf = try { PageNodeHolder.node().shelf(person) } catch (_: Exception) { null }
                runOnUiThread {
                    ifOpen {
                        if (seq != generation) return@ifOpen
                        pagesReading = false
                        if (shelf != null || pagesShelf == null) { pagesShelf = shelf; show() }
                    }
                }
            }
        } catch (_: RejectedExecutionException) { pagesReading = false }
    }

    /** Native one-sided rows while the page is visible: joined with old-card marks for the same badge. */
    private fun readOneSided(seq: Int) {
        oneSidedReading = true
        NodeController.pairAsk("pair_status", JSONObject().put("qr_visible", false)) { reply ->
            ifOpen {
                if (seq != generation) return@ifOpen
                oneSidedReading = false
                if (!reply.optBoolean("ok")) return@ifOpen
                val parsed = reply.optJSONObject("result")?.let { PairStatus.parse(it) } ?: return@ifOpen
                if (parsed != flowStatus) {
                    flowStatus = parsed
                    show()
                }
            }
        }
    }

    /** One internet status read; an answer from before the page left or came back is dropped. */
    private fun readInternet(seq: Int) {
        internetReading = true
        NodeController.internetAsk("internet_status") { reply ->
            ifOpen {
                internetReading = false
                if (seq != generation) return@ifOpen
                if (!reply.optBoolean("ok")) return@ifOpen
                val result = reply.optJSONObject("result") ?: return@ifOpen
                val model = InternetModel(result)
                val state = model.contacts[person]?.optString("state")
                if (state != "stopped") setupNotice = null
                internetModel = model
                if (state == "needs_relay_consent") readRelayChange(seq) else { relayRow = null; relayHosts = null }
                show()
            }
        }
    }

    /** The relay names the existing consent shows, for the card's Review. */
    private fun readRelayChange(seq: Int) {
        val key = known?.key ?: return
        NodeController.internetAsk("internet_relay_changes") { reply ->
            ifOpen {
                if (seq != generation || known?.key != key) return@ifOpen
                if (!reply.optBoolean("ok")) return@ifOpen
                val row = reply.optJSONObject("result")?.rows("changes")
                    ?.firstOrNull { it.optString("public_key") == key || it.optString("contact") == person }
                relayRow = row
                relayHosts = row?.hosts()
                show()
            }
        }
    }

    private fun internetTap(): Boolean {
        val now = SystemClock.elapsedRealtime()
        if (now - internetTapAt < 1000) return false
        internetTapAt = now
        return true
    }

    private fun load(seq: Int) {
        reading = true
        PersonListRead.load(this) { result ->
            ifOpen {
                if (seq != generation) return@ifOpen
                reading = false
                when (result) {
                    is PersonListRead.Result.Read -> {
                        readError = null
                        val entry = (result.sections.active + result.sections.blocked).firstOrNull { it.id == person }
                        known = entry?.let {
                            PersonInput.Known(it.key, it.name, it.blocked, it.hasMailboxLabel,
                                metInNearby = NearbyPrefs.isMetInNearby(this, it.key, person))
                        } ?: PersonInput.Known(key = null, name = null, blocked = false)
                        if (known?.key == null || known?.blocked == true) reply = null
                    }
                    // The same read is tried again soon; until one works, the page says why it shows nothing.
                    is PersonListRead.Result.Failed -> {
                        readError = result.error
                        knownKey = null
                        knownRetryAt = SystemClock.elapsedRealtime() + SLOW_MS
                    }
                }
                show()
            }
        }
    }

    /** The code works while the network is off: it needs only both keys. */
    private fun readCode(key: String) {
        codeKey = key
        code = PersonSafetyCode.Loading
        try {
            NodeController.submit("verification_code", JSONObject().put("peer", key)) { answer ->
                ifOpen {
                    if (codeKey != key) return@ifOpen
                    code = if (answer.optBoolean("ok")) PersonSafetyCode.Shown(answer.optJSONObject("result")?.optString("code").orEmpty())
                    else PersonSafetyCode.Failed(answer.optString("error", "unavailable"))
                    show()
                    if (safetyCheckAfterCode) {
                        safetyCheckAfterCode = false
                        showSafetyCodeCheck(safetyPendingName)
                    }
                }
            }
        } catch (_: RejectedExecutionException) { codeKey = null }
    }

    /** The other apps that the owner allowed to reach this person (App access). The built-in chat is added by the model. */
    private fun readApps(): List<String>? = try {
        AppAccess.list(this).filter { it.contacts?.contains(person) == true }.map { appName(it.caller.packageName) }
            .sortedBy { it.lowercase() }
    } catch (_: Exception) { null }

    @Suppress("DEPRECATION") // The newer form needs Android 13.
    private fun appName(name: String): String = appNames.getOrPut(name) {
        try { packageManager.getApplicationLabel(packageManager.getApplicationInfo(name, 0)).toString().ifBlank { name } }
        catch (_: Exception) { name }
    }

    private fun show() {
        val running = NodeController.running
        val read = PersonInput(
            id = person,
            known = known,
            running = running,
            starting = !running && PathweftService.active,
            reply = reply.takeIf { running },
            code = code,
            sessions = NodeController.sessions,
            apps = apps,
            nowMs = System.currentTimeMillis(),
            times = NetworkTimes(ZoneId.systemDefault(), Locale.getDefault(), DateFormat.is24HourFormat(this)),
            failed = readError,
            internet = internetModel?.let { model ->
                val row = model.contacts[person]
                PersonInput.InternetCardInput(
                    state = row?.optString("state")?.takeIf { it.isNotEmpty() },
                    enabled = model.enabled,
                    relayHosts = relayHosts,
                    notice = setupNotice,
                )
            },
            deleteLabel = getString(R.string.group_actions_delete_contact_menu),
            safetyCode = SafetyCodeMarks.state(this, person),
            pages = pagesShelf,
        )
        val flow = ContactFlow.status(known?.key, person, flowStatus)
        val screen = PersonModel.build(pictureInput?.invoke(read.copy(
            oneSided = flow.oneSided, finishing = flow.finishing, waitingForPhone = flow.waitingForPhone)) ?: read.copy(
            oneSided = flow.oneSided, finishing = flow.finishing, waitingForPhone = flow.waitingForPhone), texts, pageTexts)
        if (screen == shown) return
        shown = screen
        // Until the contacts are read, the name that came with the page stays.
        if (known != null && head.title.text.toString() != screen.title) head.title.text = screen.title
        head.more.visibility = if (screen.menu.isEmpty()) View.GONE else View.VISIBLE
        rows.show(screen.items)
    }

    // What the owner does.

    private val actions = object : PersonActions {
        override fun run(action: PersonAction) = act(action)

        override fun setStrict(on: Boolean) {
            val row = NodeController.sessions.row(person) ?: return
            sessionDialogs.setStrict(row, on)
        }
    }

    private fun act(action: PersonAction) {
        // A report needs only the ID, so it works before the person was read.
        if (action == PersonAction.REPORT) return terms.report("person $person")
        val current = known ?: return
        val name = PersonModel.name(person, current)
        when (action) {
            PersonAction.STOP_INTERNET -> {
                if (!internetTap() || current.key == null || current.blocked) return
                confirm(getString(R.string.internet_stop_title, name),
                    getString(R.string.internet_stop_help), getString(R.string.internet_stop)) {
                    internetCall("internet_contact_revoke", JSONObject().put("public_key", current.key).put("block", false)) {
                        NodeController.poll()
                    }
                }
            }
            PersonAction.INTERNET_SETUP -> {
                if (!internetTap()) return
                val setupKey = current.key
                if (setupKey == null || current.blocked) return
                NodeController.internetAsk("internet_contact_setup", JSONObject().put("public_key", setupKey)) { reply ->
                    ifOpen {
                        if (reply.optBoolean("ok")) {
                            if (reply.optJSONObject("result")?.optBoolean("attempted", true) == false) {
                                setupNotice = getString(R.string.person_internet_nothing_sent)
                            }
                        } else setupNotice = getString(internetError(reply.optString("error")))
                        show()
                    }
                }
            }
            PersonAction.INTERNET_INVITE -> {
                if (!internetTap()) return
                if (current.key == null || current.blocked) return
                fun invite() = startActivity(Intent(this, AddPersonActivity::class.java))
                if (internetModel?.enabled == true) invite()
                else turnOnInternet { internetAt = 0; invite() }
            }
            PersonAction.INTERNET_REVIEW -> {
                if (!internetTap()) return
                if (current.key == null || current.blocked) return
                val row = relayRow
                if (row != null) showRelayChange(row, name) { relayRow = null; relayHosts = null; internetAt = 0 }
                else { internetAt = 0; internetReading = false; readInternet(generation) }
            }
            PersonAction.INTERNET_TURN_ON -> {
                if (!internetTap()) return
                turnOnInternet { internetAt = 0; internetReading = false; readInternet(generation) }
            }
            PersonAction.WRITE -> startActivity(Intent(this, GroupChatActivity::class.java)
                .putExtra(GroupChatActivity.EXTRA_CONTACT, person).putExtra("name", name))
            PersonAction.PAGES -> {
                if (current.key == null || current.blocked) return
                startActivity(Intent(this, PersonPagesActivity::class.java)
                    .putExtra(PersonPagesActivity.EXTRA_CONTACT, person)
                    .putExtra(PersonPagesActivity.EXTRA_NAME, name))
            }
            PersonAction.ANSWER_RESTART -> NodeController.sessions.row(person)?.takeIf { it.waitingForAnswer }?.let { sessionDialogs.showRequest(it) }
            PersonAction.CHECK_SAFETY_CODE -> {
                val key = known?.key
                if (key != null && code !is PersonSafetyCode.Shown) {
                    safetyCheckAfterCode = true
                    safetyPendingName = name
                    readCode(key)
                } else showSafetyCodeCheck(name)
            }
            PersonAction.BLOCK -> confirm(getString(R.string.person_block_title, name), ContactBlocks.blockConfirmMessage(entry(current)),
                getString(R.string.contacts_block_action)) {
                change("contact_block", JSONObject().put("contact", person).also { payload -> current.key?.let { payload.put("public_key", it) } })
            }
            PersonAction.UNBLOCK -> confirm(getString(R.string.person_unblock_title, name), ContactBlocks.unblockConfirmMessage(entry(current)),
                getString(R.string.contacts_unblock_action)) { change("contact_unblock", JSONObject().put("contact", person)) }
            PersonAction.RENAME -> rename(current)
            PersonAction.MAILBOX -> ContactMailboxDropDialog(this, entry(current)).show()
            PersonAction.REPORT -> Unit // Above: it needs only the ID.
            // E-66: asks first; once the node deleted the contact, this page has nobody to show.
            PersonAction.DELETE -> GroupActionsDialogs(this).deleteContact(person, name) { finish() }
        }
    }

    /** D-142 code page: compare the 30-digit code and locally mark it checked. */
    private fun showSafetyCodeCheck(name: String) {
        val shown = (code as? PersonSafetyCode.Shown)?.text?.takeIf { it.isNotEmpty() }
        val column = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(look.px(20f), look.px(8f), look.px(20f), 0)
            if (shown == null) {
                addView(look.internetRunning(look.ink).apply { text = getString(R.string.person_safety_code_unavailable) })
            } else {
                addView(look.internetRunning(look.soft).apply { text = getString(R.string.person_safety_dialog_text) })
                addView(look.label(15.5f, look.soft).apply {
                    text = getString(R.string.person_safety_dialog_title)
                    look.heading(this)
                    setPadding(0, look.px(12f), 0, look.px(4f))
                })
                addView(safetyCodeView(this@PersonActivity, look, safetyCodeGroups(shown), R.id.person_safety_code_grid),
                    LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
            }
        }
        val builder = AlertDialog.Builder(this)
            .setTitle(getString(R.string.person_safety_dialog_title))
            .setView(column)
            .setNegativeButton(android.R.string.cancel, null)
        if (shown != null) builder.setPositiveButton(getString(R.string.person_safety_confirm), null)
        val dialog = builder.show()
        if (shown != null) {
            dialog.getButton(AlertDialog.BUTTON_POSITIVE).setOnClickListener {
                SafetyCodeMarks.markChecked(this, person)
                dialog.dismiss()
                show()
            }
        }
    }

    private fun entry(known: PersonInput.Known) = ContactBlocks.Entry(person, known.key, known.name, known.blocked, known.hasMailboxLabel)

    private fun confirm(title: String, message: String, button: String, yes: () -> Unit) {
        AlertDialog.Builder(this).setTitle(title).setMessage(message)
            .setPositiveButton(button) { _, _ -> yes() }
            .setNegativeButton(android.R.string.cancel, null)
            .show()
    }

    /** Block or unblock; the node says what it did, and the page reads everything again. */
    private fun change(operation: String, payload: JSONObject) {
        try {
            NodeController.submit(operation, payload) { response ->
                ifOpen {
                    val ok = response.optBoolean("ok")
                    Toast.makeText(this, if (ok) NodeController.lastMessage else plainPairError(resources, response.optString("error", "failed")), Toast.LENGTH_LONG).show()
                    // The page shows the safe state at once, then reads the real state again (also after
                    // an error: the block may have been saved before the error).
                    blockedAfterChange(operation, ok)?.let { blocked -> known = known?.copy(blocked = blocked) }
                    knownKey = null
                    reply = null
                    askedAt = 0
                    show()
                    if (!ok) refresh()
                }
            }
        } catch (_: RejectedExecutionException) {
            Toast.makeText(this, "Pathweft is busy. Try again.", Toast.LENGTH_LONG).show()
        }
    }

    private fun rename(known: PersonInput.Known) {
        val key = known.key ?: return
        val names = ContactNames.read(this)
        val input = EditText(this).apply {
            id = R.id.contact_name
            setHint(R.string.contact_name_hint)
            isSingleLine = true
            filters = arrayOf(InputFilter.LengthFilter(Contacts.MAX_NAME))
            setText(names[key].orEmpty())
        }
        val frame = FrameLayout(this).apply {
            setPadding(look.px(20f), look.px(8f), look.px(20f), 0)
            addView(input)
        }
        val dialog = AlertDialog.Builder(this)
            .setTitle(getString(R.string.contact_rename_title, SavedMessages.shortId(person)))
            .setMessage(R.string.contact_name_note)
            .setView(frame)
            .setNegativeButton(android.R.string.cancel, null)
            .setPositiveButton(R.string.contact_rename_save, null)
            .show()
        dialog.getButton(AlertDialog.BUTTON_POSITIVE).setOnClickListener {
            val label = Contacts.label(input.text.toString())
            val keys = try { JSONObject(NodeController.contactSettings()).optJSONArray("contacts") } catch (_: Exception) { null } ?: JSONArray()
            val taken = label?.let { Contacts.similar(List(keys.length(), keys::getString), names, key, it) }
            if (taken != null) {
                input.error = getString(R.string.contact_name_taken, names[taken])
                return@setOnClickListener
            }
            ContactNames.save(this, key, label)
            dialog.dismiss()
            knownKey = null
            refresh()
        }
    }

    override fun onDestroy() {
        pageWorker.shutdownNow()
        super.onDestroy()
    }

    companion object {
        /** The person's node ID. */
        const val EXTRA_CONTACT = "contact"
        /** The name to show until the contacts are read, if the screen that opens the page knows it. */
        const val EXTRA_NAME = "name"
        private const val TICK_MS = 500L
        /** The node looks for the person while it is asked at least every 15 s; this is well inside. */
        private const val ASK_MS = 3_000L
        private const val SLOW_MS = 2_000L

        /**
         * Only for the pictures of the page in every state (`PersonPicturesTest`, run with `-e pictures true`): changes
         * what the page was told before it is drawn. Null in the app.
         */
        @Volatile internal var pictureInput: ((PersonInput) -> PersonInput)? = null
    }
}
