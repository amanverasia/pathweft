package org.estudely.pathweft

import android.app.Dialog
import android.app.Activity
import android.app.AlertDialog
import android.content.Intent
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.widget.LinearLayout
import android.widget.Toast
import org.json.JSONObject
import java.util.concurrent.Executors
import java.util.concurrent.RejectedExecutionException

/**
 * The place Settings (D-56, D-136): how Pathweft starts and protects, who is blocked, Nearby,
 * "Developer & advanced" ([SettingsActivity] — log, mailbox, feeds, your ID, raw tools), and at
 * the end the guide, reports, terms, privacy policy, licences and the version.
 * [SettingsModel] decides what is shown.
 */
class SettingsPlaceActivity : Activity() {
    private val handler = Handler(Looper.getMainLooper())
    private val texts by lazy { ResourceSettingsTexts(resources) }
    // delivery check (D-94)
    private val deliveryCheckTexts by lazy { ResourceDeliveryCheckTexts(resources) }
    private val terms = TermsDialogs(this)
    private lateinit var look: Look
    private lateinit var rows: SettingsRowList
    private lateinit var nav: NavBar
    private var shown: SettingsScreen? = null

    /** How many people are blocked; null until read. */
    private var blocked: Int? = null
    /** The node's last status while the network runs: changed settings restart the node for a moment. */
    private var lastStatus: JSONObject? = null
    private var blockedAt = 0L
    private var readingBlocked = false
    private var badgesAt = 0L
    // delivery check (D-94)
    private var deliveryCheckStatus = DeliveryCheckStatus.UNAVAILABLE
    private var deliveryCheckAt = 0L
    private var readingDeliveryCheck = false
    private val ownerChanges = OwnerChanges()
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
    // Photos (point 13): space used for the Settings row, read on its own worker, stopped with the screen.
    private val photoWorker = Executors.newSingleThreadExecutor { task ->
        Thread(task, "photo-settings").apply { isDaemon = true }
    }
    private var photoSpace: Long? = null
    private var readingPhotos = false
    private var photosAt = 0L
    // Pages (E-142): the one row with the space used, read on its own worker.
    private val pageWorker = Executors.newSingleThreadExecutor { task ->
        Thread(task, "page-settings").apply { isDaemon = true }
    }
    private var pagesSpace: Long? = null
    private var readingPages = false
    private var pagesAt = 0L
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
        show()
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
        photosAt = 0
        pagesAt = 0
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
        keepRunningDialog?.dismiss()
        keepRunningDialog = null
        keepRunningWorker.shutdownNow()
        photoWorker.shutdownNow()
        pageWorker.shutdownNow()
        super.onDestroy()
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
        if (!readingPhotos && now - photosAt >= PHOTOS_MS) {
            readingPhotos = true
            photosAt = now
            try {
                photoWorker.execute {
                    val node = PhotoNodeHolder.node()
                    val bytes = try {
                        if (node.supported()) node.photoSpaceBytes() else null
                    } catch (_: Exception) { null }
                    runOnUiThread {
                        if (seq != generation || isFinishing || isDestroyed) return@runOnUiThread
                        readingPhotos = false
                        if (bytes != photoSpace) { photoSpace = bytes; show() }
                    }
                }
            } catch (_: RejectedExecutionException) {
                readingPhotos = false
                photosAt = now - PHOTOS_MS + RETRY_MS
            }
        }
        if (!readingPages && now - pagesAt >= PHOTOS_MS) {
            readingPages = true
            pagesAt = now
            try {
                pageWorker.execute {
                    val node = PageNodeHolder.node()
                    val bytes = try {
                        if (node.supported()) node.space()?.used else null
                    } catch (_: Exception) { null }
                    runOnUiThread {
                        if (seq != generation || isFinishing || isDestroyed) return@runOnUiThread
                        readingPages = false
                        if (bytes != pagesSpace) { pagesSpace = bytes; show() }
                    }
                }
            } catch (_: RejectedExecutionException) {
                readingPages = false
                pagesAt = now - PHOTOS_MS + RETRY_MS
            }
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
        // While changed settings restart the node, the service still runs and the rows keep what they said.
        val running = NodeController.running || PathweftService.active
        val live = NodeController.snapshot.takeIf { NodeController.running && it.optBoolean("running") }
        lastStatus = if (running) live ?: lastStatus else null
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
        val hasLiveInternet = NodeController.running && lastStatus != null && NodeController.internet.data.has("state")
        val internetRow = SettingsModel.resolveInternetState(
            running = running,
            model = NodeController.internet,
            liveLabel = internetLabel(NodeController.internet),
            stoppedLabel = getString(R.string.internet_stopped),
            offlineOn = { CheckPrefs.internetOfflineOn(NodeController.internetDirectory()) },
            hasLiveStatus = hasLiveInternet,
        )
        return SettingsInput(
            running = running,
            startByItself = StartByItself.on(this),
            showNames = NoticeNames.on(this),
            blocked = blocked,
            version = BuildConfig.VERSION_NAME,
            internetText = internetRow.text,
            internetOn = internetRow.on,
            internetAttention = internetRow.attention,
            internetOff = internetRow.off,
            // delivery check (D-94)
            deliveryCheck = effectiveDelivery,
            deliveryCheckTexts = deliveryCheckTexts,
            directCheck = effectiveDirect,
            directCheckTexts = directCheckTexts,
            directCheckFailed = directCheckFailed,
            keepRunning = keepRunningState,
            photoSpaceBytes = photoSpace,
            pagesSpaceBytes = pagesSpace,
        )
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
            CheckPrefs.saveInternetChoice(on)
            internetChange("internet_configure", JSONObject().put("enabled", on)) { show() }
            show()
        }

        override fun toggle(switch: SettingsSwitch, on: Boolean) {
            when (switch) {
                SettingsSwitch.START_BY_ITSELF -> {
                    if (!StartByItself.set(this@SettingsPlaceActivity, on)) {
                        Toast.makeText(this@SettingsPlaceActivity, R.string.settings_not_saved, Toast.LENGTH_LONG).show()
                    }
                }
                // D-96: a plain app preference. Turning it off removes a message notice that is showing at once;
                // the chats stay unread and no name was in today's notice.
                SettingsSwitch.SHOW_NAMES -> {
                    if (!NoticeNames.set(this@SettingsPlaceActivity, on)) {
                        Toast.makeText(this@SettingsPlaceActivity, R.string.settings_not_saved, Toast.LENGTH_LONG).show()
                    } else if (!on) {
                        ChatNotifications.clear(this@SettingsPlaceActivity, invitation = false)
                    }
                }
            }
            show()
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
                    SettingsTarget.NEARBY -> startActivity(Intent(this@SettingsPlaceActivity, NearbySettingsActivity::class.java))
                    SettingsTarget.INTERNET -> startActivity(Intent(this@SettingsPlaceActivity, InternetSettingsActivity::class.java))
                    SettingsTarget.RAW -> startActivity(Intent(this@SettingsPlaceActivity, SettingsActivity::class.java))
                    SettingsTarget.GUIDE -> startActivity(Intent(this@SettingsPlaceActivity, GuideActivity::class.java))
                    SettingsTarget.REPORT -> terms.report()
                    SettingsTarget.TERMS -> terms.showTerms()
                    SettingsTarget.PRIVACY -> terms.showPrivacy()
                    SettingsTarget.LICENCES -> showLicences()
                    // delivery check (D-94)
                    SettingsTarget.DELIVERY_CHECK_SENT -> startActivity(Intent(this@SettingsPlaceActivity, DeliveryCheckSentActivity::class.java))
                    SettingsTarget.PHOTOS_DELETE -> confirmDeleteAllPhotos()
                    SettingsTarget.PAGES_DELETE -> startActivity(Intent(this@SettingsPlaceActivity, PageSettingsActivity::class.java))
                }
            } catch (_: RejectedExecutionException) { busy() }
        }
    }

    /** Delete every photo on this phone, after asking; photos on other phones stay (point 13). */
    private fun confirmDeleteAllPhotos() {
        if (isFinishing || isDestroyed) return
        AlertDialog.Builder(this)
            .setMessage(R.string.photo_delete_all_ask)
            .setNegativeButton(R.string.photo_cancel, null)
            .setPositiveButton(R.string.photo_delete_all) { _, _ ->
                photoWorker.execute {
                    val ok = try { PhotoNodeHolder.node().deleteAllPhotos() } catch (_: Exception) { false }
                    runOnUiThread {
                        if (!isFinishing && !isDestroyed) Toast.makeText(
                            this@SettingsPlaceActivity,
                            if (ok) getString(R.string.photo_deleted_all) else getString(R.string.photo_could_not_delete),
                            Toast.LENGTH_LONG).show()
                        photosAt = 0 // read the new space at once
                    }
                }
            }
            .show()
    }

    /** Delete every page on this phone, after asking; they stay on other phones and in the network (E-142). */
    private fun confirmDeleteAllPages() {
        if (isFinishing || isDestroyed) return
        AlertDialog.Builder(this)
            .setTitle(R.string.pages_delete_all)
            .setMessage(R.string.pages_delete_all_ask)
            .setNegativeButton(R.string.pages_cancel, null)
            .setPositiveButton(R.string.pages_delete_all) { _, _ ->
                pageWorker.execute {
                    val ok = try { PageNodeHolder.node().deleteAll() } catch (_: Exception) { false }
                    runOnUiThread {
                        if (!isFinishing && !isDestroyed) Toast.makeText(
                            this@SettingsPlaceActivity,
                            if (ok) getString(R.string.pages_deleted_all) else getString(R.string.pages_could_not_delete),
                            Toast.LENGTH_LONG).show()
                        pagesAt = 0
                    }
                }
            }
            .show()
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

    private fun busy() = Toast.makeText(this, R.string.settings_busy, Toast.LENGTH_SHORT).show()

    private companion object {
        const val TICK_MS = 500L
        const val BLOCKED_MS = 10_000L
        const val RETRY_MS = 2_000L
        const val BADGES_MS = 10_000L
        // delivery check (D-94)
        const val DELIVERY_CHECK_MS = 5_000L
        const val KEEP_RUNNING_MS = 5_000L
        const val PHOTOS_MS = 30_000L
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
