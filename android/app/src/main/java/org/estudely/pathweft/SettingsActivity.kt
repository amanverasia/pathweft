package org.estudely.pathweft

import android.app.Activity
import android.app.AlertDialog
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Intent
import android.content.pm.PackageManager
import android.content.res.ColorStateList
import android.graphics.Typeface
import android.graphics.drawable.RippleDrawable
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.text.InputType
import android.view.Gravity
import android.view.View
import android.view.WindowManager
import android.widget.*
import org.json.JSONObject
import java.net.Inet4Address
import java.net.NetworkInterface

/**
 * "Log, fixed routes and raw settings", below the place Settings ([SettingsPlaceActivity]): today's main screen with
 * every control and id it had, for finding faults and for developers. The instrumented tests and the phone scripts
 * open it by this name and use its ids.
 */
class SettingsActivity : Activity() {
    private val handler = Handler(Looper.getMainLooper())
    private lateinit var status: TextView
    private lateinit var identity: TextView
    private lateinit var result: TextView
    private lateinit var received: TextView
    private lateinit var relay: Switch
    private lateinit var discovery: Switch
    private lateinit var protectedLinks: Switch
    private lateinit var forwardSecrecy: Switch
    private lateinit var bluetooth: TextView
    private lateinit var centralStatus: TextView
    private lateinit var oldIdentityStatus: TextView
    private lateinit var oldIdentityReview: Button
    private lateinit var appAccessButton: Button
    private lateinit var secureSessionsButton: Button
    private lateinit var restartNotice: TextView
    private lateinit var log: TextView
    /** The names the owner gave, by node ID, for the log; read again each time the page comes back. */
    private var names: Map<String, String> = emptyMap()
    private var logAt = 0L
    private var askingLog = false
    private var generation = 0
    private val start = StartFlow(this) { render() }
    private val savedDialogs by lazy { SavedMessageDialogs(this) }
    private val contactDialogs by lazy {
        ContactDialogs(this, { cards.scan(ScannerActivity.KIND_PERSON) }, onInvite = {
            // A pasted internet invite needs Pathweft running, as on Add a person.
            if (!NodeController.running && !PathweftService.active && !start.starting()) start.startNetwork(bluetooth = true)
        })
    }
    private val feedDialogs by lazy { FeedDialogs(this) { cards.scan(ScannerActivity.KIND_FEED) } }
    private val mailboxDialogs by lazy { MailboxDialogs(this) { cards.scan(ScannerActivity.KIND_MAILBOX_INVITE) } }
    private val secureSessionDialogs by lazy { SecureSessionDialogs(this) }
    private val cards = CardScan(this)
    private val terms = TermsDialogs(this)
    private var updating = false
    private val poll = object : Runnable {
        override fun run() { render(); handler.postDelayed(this, 500) }
    }
    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        if (BuildConfig.DEBUG) window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        NodeController.initialize(this)
        val look = Look(this)
        val column = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL; setPadding(32, 24, 32, 40) }
        setScreen(LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            addView(header(look), LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT))
            addView(ScrollView(this@SettingsActivity).apply { addView(column) },
                LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, 0, 1f))
        })
        fun text(value: String, size: Float = 16f): TextView = TextView(this).apply {
            text = value; textSize = size; setPadding(0, 12, 0, 12); column.addView(this)
        }
        fun button(label: String, action: () -> Unit) = Button(this).apply {
            text = label; column.addView(this)
            setOnClickListener {
                try { action() } catch (_: java.util.concurrent.RejectedExecutionException) {
                    Toast.makeText(this@SettingsActivity, "Pathweft is busy. Try again.", Toast.LENGTH_SHORT).show()
                }
            }
        }
        button(getString(R.string.inbox_title)) {
            startActivity(Intent(this, InboxActivity::class.java))
        }.id = R.id.chat_inbox
        // Shown only while an older single-key identity is waiting to be set aside.
        oldIdentityStatus = text(getString(R.string.old_identity_status)).apply {
            id = R.id.old_identity_status; visibility = View.GONE; setTextColor(look.wait) }
        oldIdentityReview = button(getString(R.string.old_identity_review)) { start.showOldIdentityDialog() }.apply {
            id = R.id.old_identity_review; visibility = View.GONE }
        // Running status uses up to four lines; reserve them so the buttons never move.
        status = text("Preparing identity…").apply { id = R.id.network_status; minLines = 4 }
        identity = text("").apply { id = R.id.public_identity; typeface = Typeface.MONOSPACE; textSize = 12f; setTextIsSelectable(true) }
        button("Copy my public key") {
            getSystemService(ClipboardManager::class.java).setPrimaryClip(
                ClipData.newPlainText("Pathweft public key", NodeController.publicIdentity.optString("public_key")))
            Toast.makeText(this, "Public key copied", Toast.LENGTH_SHORT).show()
        }
        button("Start network") { start.startNetwork() }.id = R.id.start_network
        button("Stop network") { start.stopNetwork() }.id = R.id.stop_network
        relay = Switch(this).apply { id = R.id.relay_enabled; text = "Relay messages for other devices"; isChecked = true; column.addView(this) }
        relay.setOnCheckedChangeListener { _, checked ->
            if (!updating) NodeController.submit("relay", JSONObject().put("enabled", checked))
        }
        discovery = Switch(this).apply { id = R.id.discovery_enabled; text = "Find routes automatically"; isChecked = true; column.addView(this) }
        discovery.setOnCheckedChangeListener { _, checked ->
            // Rare setting: applying it restarts a running node, like any other configuration change.
            if (!updating) NodeController.setSwitch(NodeSwitches.DISCOVERY, checked)
        }
        text(NodeSwitches.DISCOVERY_HELP, 14f)
        protectedLinks = Switch(this).apply {
            id = R.id.protected_links_enabled
            text = "Protect radio and LAN links"
            isChecked = true // the real saved value is applied by render()
            column.addView(this)
        }
        protectedLinks.setOnCheckedChangeListener { _, checked ->
            if (!updating) NodeController.setSwitch(NodeSwitches.PROTECTED_LINKS, checked)
        }
        text(NodeSwitches.PROTECTED_LINKS_HELP, 14f)
        forwardSecrecy = Switch(this).apply {
            id = R.id.forward_secrecy_enabled
            text = NodeSwitches.FORWARD_SECRECY_LABEL
            isChecked = true // the real saved value is applied by render()
            column.addView(this)
        }
        forwardSecrecy.setOnCheckedChangeListener { _, checked ->
            if (updating) return@setOnCheckedChangeListener
            if (checked) {
                // Same path as the other settings: validates, saves and restarts a running node.
                NodeController.setSwitch(NodeSwitches.FORWARD_SECRECY, true)
            } else {
                // Turning it off strands secure messages from contacts that already have a session, so ask first.
                AlertDialog.Builder(this).setTitle(NodeSwitches.FORWARD_SECRECY_OFF_TITLE)
                    .setMessage(NodeSwitches.FORWARD_SECRECY_OFF_BODY)
                    .setPositiveButton("Turn off") { _, _ -> NodeController.setSwitch(NodeSwitches.FORWARD_SECRECY, false) }
                    .setNegativeButton("Keep on") { _, _ -> revertForwardSecrecySwitch() }
                    .setOnCancelListener { revertForwardSecrecySwitch() }
                    .show()
            }
        }
        text(NodeSwitches.FORWARD_SECRECY_HELP, 14f)
        bluetooth = text("Bluetooth stopped").apply { id = R.id.bluetooth_status }
        centralStatus = text("", 14f).apply { id = R.id.central_status; visibility = View.GONE }
        button("Listen over Bluetooth") { start.startBluetooth() }.id = R.id.start_bluetooth
        button("Stop Bluetooth") { NodeController.submit("ble_stop") }.id = R.id.stop_bluetooth
        button("Connection settings") { showConnectionSettings() }.id = R.id.connection_settings
        text("Send a test message", 20f)
        val destination = EditText(this).apply { id = R.id.recipient_id; hint = "Recipient node ID (64 hex characters)"; isSingleLine = true; column.addView(this) }
        val message = EditText(this).apply { id = R.id.message_text; hint = "Message (up to 512 UTF-8 bytes)"; minLines = 2;
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_MULTI_LINE; column.addView(this) }
        button("Send and confirm delivery") {
            if (!NodeController.running) Toast.makeText(this, "Start the network first", Toast.LENGTH_SHORT).show()
            else NodeController.submit("send", JSONObject().put("to", destination.text.toString().trim())
                .put("message", message.text.toString()).put("timeout_ms", 3000))
        }.id = R.id.send_message
        button("Save in outbox") {
            if (!NodeController.running) Toast.makeText(this, "Start the network first", Toast.LENGTH_SHORT).show()
            else NodeController.submit("queue", JSONObject().put("to", destination.text.toString().trim())
                .put("message", message.text.toString()).put("ttl_ms", 3_600_000))
        }.id = R.id.queue_message
        button("Save via mailbox") {
            queueMailbox(destination.text.toString().trim(), message.text.toString())
        }.id = R.id.queue_mailbox
        result = text("").apply { id = R.id.operation_result }
        button("Saved outgoing") { savedDialogs.showOutbox() }.id = R.id.saved_outgoing
        button("Saved incoming") { savedDialogs.showInbox() }.id = R.id.saved_incoming
        button("My contact card") { contactDialogs.showMyCard() }.id = R.id.my_contact_card
        button("Add contact") { contactDialogs.showAdd() }.id = R.id.add_contact
        button(getString(R.string.contacts_title)) {
            startActivity(Intent(this, ContactsActivity::class.java))
        }.id = R.id.contacts
        button(getString(R.string.groups_title)) {
            startActivity(Intent(this, GroupsActivity::class.java))
        }.id = R.id.groups
        button("Feeds") { feedDialogs.showFeeds() }.id = R.id.feeds
        button("Mailbox") { mailboxDialogs.show() }.id = R.id.mailbox
        appAccessButton = button(getString(R.string.app_access_title)) {
            startActivity(Intent(this, AppApprovalsActivity::class.java))
        }.apply { id = R.id.app_access }
        // Forward-secrecy restarts: nothing to show while forward secrecy is off.
        secureSessionsButton = button("Secure sessions") { secureSessionDialogs.show() }.apply { id = R.id.secure_sessions }
        restartNotice = text("").apply { id = R.id.restart_notice; visibility = View.GONE; setTextColor(look.wait) }
        text(getString(R.string.app_version, BuildConfig.VERSION_NAME), 14f)
        button(getString(R.string.terms_title)) { terms.showTerms() }.id = R.id.terms_of_use
        button(getString(R.string.privacy_title)) { terms.showPrivacy() }.id = R.id.privacy_policy
        button(getString(R.string.report_button)) { terms.report() }.id = R.id.report_open
        button(getString(R.string.licenses)) { showLicences() }.id = R.id.licenses
        text(getString(R.string.settings_log_title), 20f)
        log = text(getString(R.string.settings_log_off), 14f).apply {
            id = R.id.raw_log; typeface = look.text; fontFeatureSettings = "tnum"; setTextIsSelectable(true) }
        text("Received messages", 20f)
        received = text("No messages yet.")
    }

    /**
     * The settings JSON plus the catch-up relays. The relay field is the only editor of `feeds.sync_from`:
     * the JSON shown has that key removed and Apply writes the field's relays back into it.
     */
    private fun showConnectionSettings() {
        val saved = JSONObject(NodeController.settings())
        val column = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        fun label(value: String, size: Float = 14f) = TextView(this).apply {
            text = value; textSize = size; setPadding(0, 12, 0, 4); column.addView(this)
        }
        label("Catch-up relays", 16f).setTypeface(null, Typeface.BOLD)
        val relays = EditText(this).apply {
            id = R.id.catchup_relays; setText(CatchupRelays.format(CatchupRelays.relaysIn(saved)))
            hint = "192.168.0.5:47001, one per line"; minLines = 2; textSize = 12f; typeface = Typeface.MONOSPACE
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_MULTI_LINE or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
            column.addView(this)
        }
        label("Relays you choose here will learn which feeds you follow.").id = R.id.catchup_relays_help
        val problem = label("").apply {
            id = R.id.catchup_relays_error; visibility = View.GONE; setTextColor(getColor(R.color.pw_wait))
        }
        label("Settings (JSON)")
        val input = EditText(this).apply { id = R.id.settings_json; setText(CatchupRelays.withRelays(saved, emptyList()).toString());
            minLines = 8; textSize = 12f; typeface = Typeface.MONOSPACE
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_MULTI_LINE; column.addView(this) }
        val dialog = AlertDialog.Builder(this).setTitle("Pinned contacts and manual routes")
            .setView(ScrollView(this).apply { setPadding(48, 0, 48, 0); addView(column) })
            .setMessage("Set pinned contacts, routes and a mailbox relay for development.")
            .setNeutralButton("Mailbox key") { _, _ -> showMailboxKey() }
            .setNegativeButton("Cancel", null).setPositiveButton("Apply", null).show()
        // Stay open when a relay line is wrong, so nothing typed is lost.
        dialog.getButton(AlertDialog.BUTTON_POSITIVE).setOnClickListener {
            val parsed = CatchupRelays.parse(relays.text.toString())
            if (parsed is CatchupRelays.Parsed.Invalid) {
                problem.text = parsed.message; problem.visibility = View.VISIBLE
                return@setOnClickListener
            }
            try {
                NodeController.submit("configure", CatchupRelays.withRelays(
                    JSONObject(input.text.toString()), (parsed as CatchupRelays.Parsed.Relays).relays))
            } catch (_: Exception) { Toast.makeText(this, "Settings must be valid JSON", Toast.LENGTH_LONG).show() }
            dialog.dismiss()
        }
    }

    /** Back to the place Settings, and the name of this page, as on the pages of the design below a place. */
    private fun header(look: Look) = LinearLayout(this).apply {
        gravity = Gravity.CENTER_VERTICAL
        minimumHeight = look.px(60f)
        setPadding(look.px(4f), look.px(4f), look.px(20f), look.px(4f))
        addView(ImageView(this@SettingsActivity).apply {
            id = R.id.raw_settings_back
            setImageResource(R.drawable.ic_settings_back)
            imageTintList = ColorStateList.valueOf(look.ink)
            scaleType = ImageView.ScaleType.CENTER
            contentDescription = getString(R.string.settings_back)
            background = RippleDrawable(ColorStateList.valueOf((look.ink and 0x00FFFFFF) or 0x22000000), null, null)
            isClickable = true
            isFocusable = true
            setOnClickListener { finish() }
        }, LinearLayout.LayoutParams(look.px(48f), look.px(48f)))
        addView(look.label(23f, look.ink, look.bold).apply {
            id = R.id.raw_settings_title
            setText(R.string.settings_raw)
            look.heading(this)
        }, LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f).apply { marginStart = look.px(4f) })
    }

    private fun showMailboxKey() {
        NodeController.submit("mailbox_identity") { response ->
            ifOpen {
                if (!response.optBoolean("ok")) {
                    Toast.makeText(this, response.optString("error"), Toast.LENGTH_LONG).show()
                    return@ifOpen
                }
                val key = response.getJSONObject("result").getString("public_key")
                AlertDialog.Builder(this).setTitle("Mailbox public key")
                    .setMessage("Give this key to the mailbox relay operator.\n\n$key")
                    .setNegativeButton("Close", null)
                    .setPositiveButton("Copy key") { _, _ ->
                        getSystemService(ClipboardManager::class.java).setPrimaryClip(
                            ClipData.newPlainText("Pathweft mailbox public key", key))
                    }.show()
            }
        }
    }

    private fun queueMailbox(to: String, message: String) {
        if (!NodeController.running) {
            Toast.makeText(this, "Start the network first", Toast.LENGTH_SHORT).show()
            return
        }
        val activeMailbox = NodeController.snapshot.optJSONObject("mailbox_client")?.optBoolean("configured") == true
        if (!activeMailbox && JSONObject(NodeController.settings()).optJSONObject("mailbox_client") == null) {
            Toast.makeText(this, "Redeem a mailbox invite or configure a mailbox relay first", Toast.LENGTH_LONG).show()
            return
        }
        val label = EditText(this).apply {
            id = R.id.mailbox_deposit_label
            hint = "Recipient’s deposit label"
            isSingleLine = true
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
        }
        AlertDialog.Builder(this).setTitle("Save via mailbox").setView(label)
            .setNegativeButton("Cancel", null)
            .setPositiveButton("Save") { _, _ ->
                NodeController.submit("queue_mailbox", JSONObject().put("to", to)
                    .put("message", message).put("label", label.text.toString().trim()))
            }.show()
    }

    private fun wifiAddress(): String = try {
        NetworkInterface.getNetworkInterfaces().toList().filter { it.name == "wlan0" }
            .flatMap { it.inetAddresses.toList() }.filterIsInstance<Inet4Address>().firstOrNull()?.hostAddress ?: "not connected"
    } catch (_: Exception) { "unavailable" }
    private fun revertForwardSecrecySwitch() {
        updating = true
        forwardSecrecy.isChecked = NodeSwitches.forwardSecrecy(JSONObject(NodeController.settings()))
        updating = false
    }
    private fun render() {
        NodeController.poll()
        val snapshot = NodeController.snapshot
        val listener = snapshot.optString("listen", "")
        val found = snapshot.optJSONObject("discovery")?.takeIf { it.optBoolean("enabled") }
            ?.let { "\nRoutes found automatically: ${it.optInt("routes")}" } ?: ""
        val modeTag = if (snapshot.optBoolean("protected_links", false)) "Protected · " else ""
        status.show(if (NodeController.running) "Running · ${modeTag}Wi-Fi ${wifiAddress()}\nTCP $listener\nForwarded packets: ${snapshot.optInt("forwarded")} · Received: ${snapshot.optInt("delivered_texts")}$found" else "Network stopped · Wi-Fi ${wifiAddress()}")
        identity.show("Node ID\n${NodeController.publicIdentity.optString("id")}\n\nPublic key\n${NodeController.publicIdentity.optString("public_key")}")
        updating = true
        val currentSettings = JSONObject(NodeController.settings())
        relay.isChecked = if (NodeController.running) snapshot.optBoolean("relay", true) else currentSettings.optBoolean("relay", true)
        discovery.isChecked = NodeSwitches.discovery(currentSettings)
        protectedLinks.isChecked = NodeSwitches.protectedLinks(currentSettings)
        forwardSecrecy.isChecked = NodeSwitches.forwardSecrecy(currentSettings)
        updating = false
        result.show(start.notice ?: NodeController.lastMessage)
        val older = NodeController.oldIdentity
        oldIdentityStatus.visibility = if (older) View.VISIBLE else View.GONE
        oldIdentityReview.visibility = if (older) View.VISIBLE else View.GONE
        start.offerOldIdentity(older)
        val ble = snapshot.optJSONObject("bluetooth") ?: JSONObject()
        val links = ble.optJSONArray("links") ?: org.json.JSONArray()
        val blePrefix = if (ble.optBoolean("protected", false)) "Bluetooth (protected)" else "Bluetooth"
        bluetooth.show(ble.optString("error").takeIf { it != "null" && it.isNotEmpty() }
            ?: if (ble.optBoolean("listening")) "$blePrefix ${if (ble.optBoolean("advertising")) "listening" else "starting"} · ${links.length()} links\n" +
                (0 until links.length()).joinToString("\n") { links.getJSONObject(it).optString("local", "Connecting…") }
            else "Bluetooth stopped")
        val centralOff = when {
            !BlePermissions.centralSupported(Build.VERSION.SDK_INT) ->
                "Dialling other devices is off: it needs Android 12 or later."
            !NodeSwitches.protectedLinks(currentSettings) ->
                "Dialling other devices is off: turn on Protect radio and LAN links first."
            !NodeController.centralEnabled() ->
                "Dialling other devices is off in this build."
            checkSelfPermission(BlePermissions.SCAN) != PackageManager.PERMISSION_GRANTED ->
                "Dialling other devices is off: allow Nearby devices for Bluetooth to use it."
            else -> ""
        }
        centralStatus.show(centralOff)
        centralStatus.visibility = if (centralOff.isEmpty()) View.GONE else View.VISIBLE
        val appSummary = try {
            AppAccessRegistry.summarize(AppAccess.list(this))
        } catch (_: Exception) {
            AppAccessSummary(0, 0)
        }
        val appCounts = listOfNotNull(
            appSummary.pending.takeIf { it > 0 }
                ?.let { resources.getQuantityString(R.plurals.app_access_count_pending, it, it) },
            appSummary.approved.takeIf { it > 0 }
                ?.let { resources.getQuantityString(R.plurals.app_access_count_approved, it, it) },
        )
        val appLabel = if (appCounts.isEmpty()) getString(R.string.app_access_title)
        else getString(R.string.app_access_button_summary, appCounts.joinToString(", "))
        appAccessButton.show(appLabel)
        val sessions = NodeController.sessions
        val notices = NodeController.restartState.notices
        secureSessionsButton.show(SecureSessions.summary(sessions, notices.size)?.let { "Secure sessions · $it" } ?: "Secure sessions")
        val noticeText = listOfNotNull(
            sessions.waitingRequests.takeIf { it > 0 }?.let { RestartWording.waitingNotice(it) },
            notices.lastOrNull()?.text,
        ).joinToString("\n\n")
        restartNotice.show(noticeText)
        restartNotice.visibility = if (noticeText.isEmpty()) View.GONE else View.VISIBLE
        received.show(NodeController.formattedReceivedTexts())
        showLog()
    }

    /**
     * The node's whole short log. It is asked without `watching`, so nobody is looked for because this page is open.
     * The first page of the answer has all of it: the pages are of people.
     */
    private fun showLog() {
        if (!NodeController.running) { log.show(getString(R.string.settings_log_off)); return }
        val now = android.os.SystemClock.elapsedRealtime()
        if (askingLog || now - logAt < LOG_MS) return
        askingLog = true
        logAt = now
        val seq = generation
        NodeController.ask("network") { reply ->
            runOnUiThread {
                if (seq != generation) return@runOnUiThread
                askingLog = false
                val answer = reply.optJSONObject("result")?.takeIf { reply.optBoolean("ok") } ?: return@runOnUiThread
                val lines = RawLog.lines(answer, names, NetworkTimes(java.time.ZoneId.systemDefault(), java.util.Locale.getDefault(),
                    android.text.format.DateFormat.is24HourFormat(this)), System.currentTimeMillis(), ResourceTexts(resources),
                    ResourceSettingsTexts(resources))
                log.show(if (lines.isEmpty()) getString(R.string.settings_log_empty) else lines.joinToString("\n") { it.time + "  " + it.text })
            }
        }
    }
    /** Polling runs every 500 ms; only touch views whose text changed, so selections and UI inspection are not disrupted. */
    private fun TextView.show(value: String) { if (text.toString() != value) text = value }
    @Deprecated("Plain Activity result API; this app has no AndroidX dependency.")
    override fun onActivityResult(code: Int, resultCode: Int, data: Intent?) {
        @Suppress("DEPRECATION") super.onActivityResult(code, resultCode, data)
        cards.onActivityResult(code, resultCode, data) { kind, card ->
            when (kind) {
                ScannerActivity.KIND_FEED -> feedDialogs.followScanned(card)
                ScannerActivity.KIND_MAILBOX_INVITE -> mailboxDialogs.handleScanned(card)
                else -> contactDialogs.check(card)
            }
        }
    }
    override fun onRequestPermissionsResult(code: Int, permissions: Array<out String>, results: IntArray) {
        super.onRequestPermissionsResult(code, permissions, results)
        if (!cards.onPermissionResult(code, results)) start.onPermissionResult(code, permissions, results)
    }
    override fun onResume() {
        super.onResume()
        // Returning from Settings with access granted: drop the stale refusal message.
        if (Build.VERSION.SDK_INT >= 37 && checkSelfPermission(StartFlow.LOCAL_NETWORK) == PackageManager.PERMISSION_GRANTED) start.setNotice(null)
        // The identity file can change while the app is closed; look again every time the screen returns.
        if (!NodeController.running) try { NodeController.submit("identity") }
            catch (_: java.util.concurrent.RejectedExecutionException) { }
        // E-54: what the owner wanted and is not running (a refused or failed start) comes back when the app opens.
        if (!PathweftService.active && NodeController.networkWanted(this) && Terms.agreed(this)) {
            try { startForegroundService(Intent(this, PathweftService::class.java)) } catch (_: Exception) { }
        }
        generation++
        logAt = 0
        try { GroupsScreen.loadPinned(this) { pinned -> runOnUiThread { if (pinned != null) { names = pinned.names; logAt = 0 } } } }
        catch (_: java.util.concurrent.RejectedExecutionException) { }
        handler.post(poll)
    }
    override fun onPause() {
        generation++
        askingLog = false
        handler.removeCallbacks(poll)
        super.onPause()
    }
    private companion object {
        /** The log is asked for this often while the page is in front. */
        const val LOG_MS = 2_000L
    }
}
