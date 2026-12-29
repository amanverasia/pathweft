package org.estudely.pathweft

import android.app.Dialog
import android.app.Activity
import android.app.AlertDialog
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Intent
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.widget.LinearLayout
import android.widget.TextView
import android.widget.Toast
import org.json.JSONObject
import java.util.concurrent.Executors
import java.util.concurrent.RejectedExecutionException

/**
 * The place Settings (D-56, mine/settings-*.png): how Pathweft starts and protects, who is blocked, the mailbox, the
 * feeds, the owner's ID, the page "Log, fixed routes and raw settings" ([SettingsActivity], today's main screen with
 * all its controls), and at the end reports, the terms, the privacy policy, the licences and the version.
 * [SettingsModel] decides what is shown.
 */
class SettingsPlaceActivity : Activity() {
    private val handler = Handler(Looper.getMainLooper())
    private val texts by lazy { ResourceSettingsTexts(resources) }
    // delivery check (D-94)
    private val deliveryCheckTexts by lazy { ResourceDeliveryCheckTexts(resources) }
    private val cards = CardScan(this)
    private val feedDialogs by lazy { FeedDialogs(this) { cards.scan(ScannerActivity.KIND_FEED) } }
    private val mailboxDialogs by lazy { MailboxDialogs(this) { cards.scan(ScannerActivity.KIND_MAILBOX_INVITE) } }
    private val terms = TermsDialogs(this)
    private lateinit var look: Look
    private lateinit var rows: SettingsRowList
    private lateinit var nav: NavBar
    private var shown: SettingsScreen? = null

    /** What the owner just switched and when, until the saved settings say the same or the change failed. */
    private val pending = HashMap<SettingsSwitch, Pair<Boolean, Long>>()
    /** How many people are blocked; null until read. */
    private var blocked: Int? = null
    /** The node's last status while the network runs: a change of a node switch restarts the node for a moment. */
    private var lastStatus: JSONObject? = null
    private var blockedAt = 0L
    private var readingBlocked = false
    private var badgesAt = 0L
    // delivery check (D-94)
    private var deliveryCheckStatus = DeliveryCheckStatus.UNAVAILABLE
    private var deliveryCheckAt = 0L
    private var readingDeliveryCheck = false
    private val ownerChanges = OwnerChanges()
    private var deliveryCheckSheet: String? = null
    private var deliveryCheckDelete = true
    // iroh trial (D-97)
    private val directCheckTexts by lazy { ResourceDirectTexts(resources) }
    private var directCheckStatus = DirectStatus.UNAVAILABLE
    private var directCheckFailed = false
    /** What Android says about Pathweft in the background; read off the drawing path, again on every resume. */
    private var keepRunningState = KeepRunningState.UNKNOWN
    private var keepRunningAt = 0L
    private var readingKeepRunning = false
    private var keepRunningDialog: AlertDialog? = null
    private val keepRunningWorker = Executors.newSingleThreadExecutor { task ->
        Thread(task, "keep-running").apply { isDaemon = true }
    }
    /** Grows whenever the screen comes to the front or leaves it; an answer that belongs to an earlier one is dropped. */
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
        CheckPrefs.init(this)
        if (DeliveryCheck.bridgeForTest == null) {
            deliveryCheckStatus = CheckPrefs.deliveryOfflineStatus(DeliveryCheckKey.current())
        }
        if (DirectCheck.bridgeForTest == null) {
            directCheckStatus = CheckPrefs.directOfflineStatus(deliveryCheckStatus.on)
        }
        look = Look(this)
        val list = LinearLayout(this).apply {
            id = R.id.settings_list
            orientation = LinearLayout.VERTICAL
            setPadding(0, 0, 0, look.px(16f))
        }
        rows = SettingsRowList(list, look, actions)
        nav = placeScreen(look, NavBar.Place.SETTINGS, texts.text(SettingsMsg.TITLE), list)
        // delivery check (D-94): restore sheet across activity recreation.
        if (state != null) {
            deliveryCheckDelete = state.getBoolean("delivery_check_delete", true)
            when (state.getString("delivery_check_sheet")) {
                "on" -> openDeliveryCheckOnSheet()
                "off" -> openDeliveryCheckOffSheet()
            }
        }
        show()
    }

    override fun onSaveInstanceState(out: Bundle) {
        super.onSaveInstanceState(out)
        // delivery check (D-94)
        deliveryCheckSheet?.let { out.putString("delivery_check_sheet", it) }
        out.putBoolean("delivery_check_delete", deliveryCheckDelete)
    }

    override fun onResume() {
        super.onResume()
        generation++
        // Coming back from the list of people: who is blocked may have changed.
        blockedAt = 0
        badgesAt = 0
        // delivery check (D-94)
        deliveryCheckAt = 0
        // The battery state may have changed while Android's pages were open: read it again.
        keepRunningAt = 0
        handler.post(tick)
    }

    override fun onPause() {
        generation++
        readingBlocked = false
        // delivery check (D-94)
        readingDeliveryCheck = false
        readingKeepRunning = false
        handler.removeCallbacks(tick)
        super.onPause()
    }

    override fun onDestroy() {
        // delivery check (D-94)
        DeliveryCheckDialogs.dismiss()
        keepRunningDialog?.dismiss()
        keepRunningDialog = null
        keepRunningWorker.shutdownNow()
        super.onDestroy()
    }

    override fun onConfigurationChanged(newConfig: android.content.res.Configuration) {
        super.onConfigurationChanged(newConfig)
        // delivery check (D-94)
        DeliveryCheckDialogs.updateHeight(this)
    }

    // The data.

    private fun refresh() {
        val now = SystemClock.elapsedRealtime()
        val seq = generation
        if (!readingBlocked && now - blockedAt >= BLOCKED_MS) {
            readingBlocked = true
            blockedAt = now
            // The block list is read from the node, or from its files while it is stopped.
            try {
                NodeController.submit("contact_blocks") { reply ->
                    runOnUiThread {
                        if (seq != generation) return@runOnUiThread
                        readingBlocked = false
                        if (reply.optBoolean("ok")) { blocked = ContactBlocks.parseBlockedIds(reply).size; show() }
                        else blockedAt = SystemClock.elapsedRealtime() - BLOCKED_MS + RETRY_MS
                    }
                }
            } catch (_: RejectedExecutionException) {
                readingBlocked = false
                blockedAt = now - BLOCKED_MS + RETRY_MS
            }
        }
        if (now - badgesAt >= BADGES_MS) {
            badgesAt = now
            Places.badges(this) { unread, asking -> if (seq == generation) nav.showCounts(unread, asking, ResourceTexts(resources)) }
        }
        if (!readingKeepRunning && now - keepRunningAt >= KEEP_RUNNING_MS) {
            readingKeepRunning = true
            keepRunningAt = now
            try {
                keepRunningWorker.execute {
                    val state = KeepRunning.read(this@SettingsPlaceActivity)
                    runOnUiThread {
                        if (seq != generation || isFinishing || isDestroyed) return@runOnUiThread
                        readingKeepRunning = false
                        if (state != keepRunningState) {
                            keepRunningState = state
                            show()
                        }
                    }
                }
            } catch (_: RejectedExecutionException) {
                readingKeepRunning = false
                keepRunningAt = now - KEEP_RUNNING_MS + RETRY_MS
            }
        }
        // delivery check (D-94)
        if (!readingDeliveryCheck && now - deliveryCheckAt >= DELIVERY_CHECK_MS) {
            readingDeliveryCheck = true
            deliveryCheckAt = now
            // iroh trial (D-97): the trial's status is read with it.
            DirectCheck.readBoth(ownerChanges, DeliveryCheck::readStatus) { status, direct, outdated ->
                runOnUiThread {
                    if (seq != generation) return@runOnUiThread
                    readingDeliveryCheck = false
                    // The owner changed a switch meanwhile: the next tick reads again.
                    if (outdated()) return@runOnUiThread
                    deliveryCheckStatus = status
                    directCheckStatus = direct
                    show()
                }
            }
        }
    }

    private fun input(): SettingsInput {
        val settings = try { JSONObject(NodeController.settings()) } catch (_: Exception) { JSONObject() }
        // While a changed switch restarts the node, the service still runs and the rows keep what they said.
        val running = NodeController.running || PathweftService.active
        val live = NodeController.snapshot.takeIf { NodeController.running && it.optBoolean("running") }
        lastStatus = if (running) live ?: lastStatus else null
        val now = SystemClock.elapsedRealtime()
        // E-116: always show the test-messages and direct-connection rows whether Pathweft is
        // off, starting, or on. While off or waiting for the first live reply, read only the
        // saved app preferences (never start the network, open sockets or keys).
        val (effectiveDelivery, effectiveDirect) = SettingsModel.resolveCheckStatuses(
            running = running,
            liveDelivery = deliveryCheckStatus,
            liveDirect = directCheckStatus,
            hasDeliveryTestBridge = DeliveryCheck.bridgeForTest != null,
            hasDirectTestBridge = DirectCheck.bridgeForTest != null,
        )
        val base = SettingsInput(
            running = running,
            settings = settings,
            status = lastStatus,
            startByItself = StartByItself.on(this),
            showNames = NoticeNames.on(this),
            ownId = NodeController.publicIdentity.optString("id"),
            blocked = blocked,
            version = BuildConfig.VERSION_NAME,
            internetText = internetLabel(NodeController.internet),
            internetOn = NodeController.internet.enabled,
            internetAttention = NodeController.internet.attention,
            internetOff = !NodeController.internet.enabled && NodeController.internet.state == "off",
            // delivery check (D-94)
            deliveryCheck = effectiveDelivery,
            deliveryCheckTexts = deliveryCheckTexts,
            directCheck = effectiveDirect,
            directCheckTexts = directCheckTexts,
            directCheckFailed = directCheckFailed,
            keepRunning = keepRunningState,
        )
        // A change shows at once. It counts until what is saved says the same, or for a while: a refused change is
        // also reported when it fails (see toggle).
        pending.entries.removeAll { (switch, wanted) -> now - wanted.second > PENDING_MS || SettingsModel.settled(switch, wanted.first, base) }
        return base.copy(pending = pending.mapValues { it.value.first })
    }

    private fun show() {
        val screen = SettingsModel.build(input(), texts)
        if (screen == shown) return
        shown = screen
        rows.show(screen.items)
    }

    // What the owner does.

    private val actions = object : SettingsActions {
        override fun internetToggle(on: Boolean) {
            internetChange("internet_configure", JSONObject().put("enabled", on)) { show() }
            show()
        }

        override fun toggle(switch: SettingsSwitch, on: Boolean) {
            when {
                switch == SettingsSwitch.START_BY_ITSELF -> {
                    if (!StartByItself.set(this@SettingsPlaceActivity, on)) {
                        Toast.makeText(this@SettingsPlaceActivity, R.string.settings_not_saved, Toast.LENGTH_LONG).show()
                    }
                }
                // D-96: a plain app preference. Turning it off removes a message notice that is showing at once;
                // the chats stay unread and no name was in today's notice.
                switch == SettingsSwitch.SHOW_NAMES -> {
                    if (!NoticeNames.set(this@SettingsPlaceActivity, on)) {
                        Toast.makeText(this@SettingsPlaceActivity, R.string.settings_not_saved, Toast.LENGTH_LONG).show()
                    } else if (!on) {
                        ChatNotifications.clear(this@SettingsPlaceActivity, invitation = false)
                    }
                }
                // Turning it off strands secure messages from contacts that already have a session, so ask first.
                switch == SettingsSwitch.CHANGE_KEYS && !on -> {
                    AlertDialog.Builder(this@SettingsPlaceActivity).setTitle(R.string.settings_keys_off_title)
                        .setMessage(NodeSwitches.FORWARD_SECRECY_OFF_BODY)
                        .setPositiveButton(R.string.settings_keys_turn_off) { _, _ -> change(switch, false) }
                        .setNegativeButton(R.string.settings_keys_keep_on, null)
                        .show()
                }
                else -> change(switch, on)
            }
            show()
        }

        // delivery check (D-94)
        override fun deliveryCheckToggle(on: Boolean) {
            if (on) {
                openDeliveryCheckOnSheet()
            } else {
                deliveryCheckDelete = true
                openDeliveryCheckOffSheet()
            }
        }

        // iroh trial (D-97): turning it on asks first; turning it off does not.
        override fun directCheckToggle(on: Boolean) {
            if (on) {
                // Stopped after errors: the row says why, and asking again could not help.
                if (!directCheckStatus.stopped) {
                    directCheckFailed = false
                    setDirectCheck(true)
                }
            } else {
                ownerChanges.changed()
                directCheckStatus = directCheckStatus.copy(on = false, state = "off", reason = null)
                show()
                setDirectCheck(false)
            }
        }

        override fun keepRunning() {
            showKeepRunningSheet()
        }

        override fun open(target: SettingsTarget) {
            try {
                when (target) {
                    SettingsTarget.BLOCKED_PEOPLE -> startActivity(Intent(this@SettingsPlaceActivity, ContactsActivity::class.java))
                    SettingsTarget.INTERNET -> startActivity(Intent(this@SettingsPlaceActivity, InternetSettingsActivity::class.java))
                    SettingsTarget.MAILBOX -> mailboxDialogs.show()
                    SettingsTarget.FEEDS -> feedDialogs.showFeeds()
                    SettingsTarget.YOUR_ID -> copyId()
                    SettingsTarget.RAW -> startActivity(Intent(this@SettingsPlaceActivity, SettingsActivity::class.java))
                    SettingsTarget.GUIDE -> startActivity(Intent(this@SettingsPlaceActivity, GuideActivity::class.java))
                    SettingsTarget.REPORT -> terms.report()
                    SettingsTarget.TERMS -> terms.showTerms()
                    SettingsTarget.PRIVACY -> terms.showPrivacy()
                    SettingsTarget.LICENCES -> showLicences()
                    // delivery check (D-94)
                    SettingsTarget.DELIVERY_CHECK_SENT -> startActivity(Intent(this@SettingsPlaceActivity, DeliveryCheckSentActivity::class.java))
                }
            } catch (_: RejectedExecutionException) { busy() }
        }
    }

    /** The sheet behind "Keep Pathweft running": what to choose in Android's pages, and the way there. */
    private fun showKeepRunningSheet() {
        if (isFinishing || isDestroyed) return
        val allowed = keepRunningState == KeepRunningState.ALLOWED
        val dialog = AlertDialog.Builder(this)
            .setTitle(texts.text(SettingsMsg.KEEP_RUNNING))
            .setMessage(texts.text(KeepRunning.dialogMessage(Build.VERSION.SDK_INT, allowed)))
            .setPositiveButton(texts.text(SettingsMsg.KEEP_RUNNING_OPEN)) { _, _ ->
                if (!KeepRunning.openSettings(this) && !isFinishing && !isDestroyed) {
                    Toast.makeText(this, texts.text(SettingsMsg.KEEP_RUNNING_FAILED), Toast.LENGTH_LONG).show()
                }
            }
            .setNegativeButton(texts.text(SettingsMsg.KEEP_RUNNING_NOT_NOW), null)
            .create()
        dialog.setOnDismissListener { if (keepRunningDialog === dialog) keepRunningDialog = null }
        keepRunningDialog?.dismiss()
        keepRunningDialog = dialog
        dialog.show()
    }

    // iroh trial (D-97)
    private fun setDirectCheck(on: Boolean) {
        ownerChanges.changed()
        DirectCheck.set(on) { status ->
            runOnUiThread {
                if (isFinishing || isDestroyed) return@runOnUiThread
                ownerChanges.changed()
                directCheckStatus = status
                directCheckFailed = on && !status.on
                deliveryCheckAt = 0
                show()
            }
        }
    }

    // delivery check (D-94)
    private fun openDeliveryCheckOnSheet() {
        deliveryCheckSheet = "on"
        DeliveryCheckDialogs.showTurnOnSheet(
            activity = this,
            onConfirm = {
                deliveryCheckSheet = null
                ownerChanges.changed()
                DeliveryCheck.turnOn { status ->
                    runOnUiThread {
                        if (isFinishing || isDestroyed) return@runOnUiThread
                        ownerChanges.changed()
                        if (status.available) {
                            deliveryCheckStatus = status
                            if (!NodeController.running) {
                                directCheckStatus = CheckPrefs.directOfflineStatus(status.on)
                            }
                        } else {
                            Toast.makeText(this, R.string.delivery_check_failed, Toast.LENGTH_LONG).show()
                        }
                        deliveryCheckAt = 0
                        show()
                    }
                }
            },
            onDismiss = { if (deliveryCheckSheet == "on") deliveryCheckSheet = null },
        )
    }

    // delivery check (D-94)
    private fun openDeliveryCheckOffSheet() {
        deliveryCheckSheet = "off"
        DeliveryCheckDialogs.showTurnOffSheet(
            activity = this,
            initialDeleteChecked = deliveryCheckDelete,
            onDeleteCheckedChanged = { deliveryCheckDelete = it },
            onConfirm = { deleteResults ->
                deliveryCheckSheet = null
                ownerChanges.changed()
                DeliveryCheck.turnOff(deleteResults) { status ->
                    runOnUiThread {
                        if (isFinishing || isDestroyed) return@runOnUiThread
                        ownerChanges.changed()
                        if (status.available) {
                            deliveryCheckStatus = status
                            if (!NodeController.running) {
                                directCheckStatus = CheckPrefs.directOfflineStatus(status.on)
                            }
                        } else {
                            Toast.makeText(this, R.string.delivery_check_failed, Toast.LENGTH_LONG).show()
                        }
                        deliveryCheckAt = 0
                        show()
                    }
                }
            },
            onDismiss = { if (deliveryCheckSheet == "off") deliveryCheckSheet = null },
        )
    }

    /** A node switch: merged onto the latest saved settings, checked and saved on the worker; a running node starts again with it. */
    private fun change(switch: SettingsSwitch, on: Boolean) {
        val key = switch.nodeKey ?: return
        pending[switch] = on to SystemClock.elapsedRealtime()
        try {
            NodeController.setSwitch(key, on) { reply ->
                runOnUiThread {
                    if (pending[switch]?.first == on) pending.remove(switch)
                    if (!reply.optBoolean("ok") && !isFinishing && !isDestroyed) {
                        Toast.makeText(this, reply.optString("error", getString(R.string.settings_busy)), Toast.LENGTH_LONG).show()
                    }
                    show()
                }
            }
        } catch (_: RejectedExecutionException) {
            pending.remove(switch)
            busy()
        }
    }

    private fun copyId() {
        val id = NodeController.publicIdentity.optString("id")
        if (id.isEmpty()) return
        getSystemService(ClipboardManager::class.java).setPrimaryClip(ClipData.newPlainText(getString(R.string.settings_id_clip), id))
        // From Android 13 on, Android itself says that something was copied.
        if (Build.VERSION.SDK_INT < 33) Toast.makeText(this, R.string.settings_id_copied, Toast.LENGTH_SHORT).show()
    }

    private fun busy() = Toast.makeText(this, R.string.settings_busy, Toast.LENGTH_SHORT).show()

    @Deprecated("Plain Activity result API; this app has no AndroidX dependency.")
    override fun onActivityResult(code: Int, resultCode: Int, data: Intent?) {
        @Suppress("DEPRECATION") super.onActivityResult(code, resultCode, data)
        cards.onActivityResult(code, resultCode, data) { kind, card ->
            when (kind) {
                ScannerActivity.KIND_FEED -> feedDialogs.followScanned(card)
                ScannerActivity.KIND_MAILBOX_INVITE -> mailboxDialogs.handleScanned(card)
            }
        }
    }

    override fun onRequestPermissionsResult(code: Int, permissions: Array<out String>, results: IntArray) {
        super.onRequestPermissionsResult(code, permissions, results)
        cards.onPermissionResult(code, results)
    }

    private companion object {
        const val TICK_MS = 500L
        const val BLOCKED_MS = 10_000L
        const val RETRY_MS = 2_000L
        const val BADGES_MS = 10_000L
        // delivery check (D-94)
        const val DELIVERY_CHECK_MS = 5_000L
        const val KEEP_RUNNING_MS = 5_000L
        /** A node switch restarts a running node; after this long the saved value is shown again in any case. */
        const val PENDING_MS = 20_000L
    }
}

/** The notices of the software inside this app, written by `scripts/third_party_licenses.py`. */
internal fun Activity.showLicences() {
    val notices = safeText(assets.open("licenses.txt").bufferedReader().use { it.readText() }).apply {
        id = R.id.licenses_text
        textSize = 12f
    }
    safeDialog(getString(R.string.licenses), listOf(notices),
        listOf(SafeButton(Dialog.BUTTON_POSITIVE, getString(R.string.terms_close)))).show()
}
