package org.estudely.pathweft

import android.app.Activity
import android.bluetooth.BluetoothAdapter
import android.bluetooth.BluetoothManager
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.text.format.DateFormat
import android.view.Gravity
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import org.json.JSONObject
import java.net.Inet4Address
import java.net.NetworkInterface
import java.time.ZoneId
import java.util.Locale

/**
 * The Network screen: one switch for the network and Bluetooth, who can be reached and how, what waits for the owner.
 * It is the start of the app. Today's main screen with all its controls is [SettingsActivity].
 */
class MainActivity : Activity() {
    private val handler = Handler(Looper.getMainLooper())
    private val start = StartFlow(this) { show() }
    private val secureSessionDialogs by lazy { SecureSessionDialogs(this) }
    private val terms = TermsDialogs(this)
    private val texts by lazy { ResourceTexts(resources) }
    private lateinit var look: Look
    private lateinit var line: TextView
    private lateinit var power: PillSwitch
    private lateinit var scroll: ScrollView
    private lateinit var rows: RowList
    private lateinit var nav: NavBar
    private lateinit var updateRestart: TextView
    private lateinit var updates: UpdatePrompt
    private var shownScreen: NetworkScreen? = null
    private var lineColor = 0

    // What the screen was told last. Everything is read again where it lives; nothing here is a second memory.
    private var reply: NetworkReply? = null
    /** Null until they were read for the first time. */
    private var contacts: List<Contact>? = null
    private var contactsKey: String? = null
    /** A read of the contacts that failed is tried again then. */
    private var contactsRetryAt = 0L
    private var unread = 0
    private var invitations = 0
    private var appsAsking = 0
    private var wifi = false
    /** The owner switched it off and the node is still ending. */
    private var stopping = false
    private var stoppingAt = 0L
    private var networkAt = 0L
    private var slowAt = 0L
    private var inboxAt = 0L
    private var inboxRevision = -1L
    private var asking = false
    private var loadingInbox = false
    /** Grows whenever the screen comes to the front or leaves it; an answer that belongs to an earlier one is dropped. */
    private var generation = 0
    private var front = false

    private val tick = object : Runnable {
        override fun run() {
            NodeController.poll()
            refresh()
            show()
            maybeAskKeepRunning()
            handler.postDelayed(this, TICK_MS)
        }
    }

    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        TestingTelemetry.installCrashHandler(this) // testing telemetry (D-118)
        NodeController.initialize(this)
        look = Look(this)
        line = look.label(15.5f, look.soft).apply { id = R.id.network_line }
        power = PillSwitch(this, look).apply {
            id = R.id.network_switch
            onToggle = { on -> turn(on) }
        }
        val name = LinearLayout(this).apply {
            gravity = Gravity.CENTER_VERTICAL
            addView(ImageView(this@MainActivity).apply {
                setImageResource(R.drawable.ic_mark)
                importantForAccessibility = android.view.View.IMPORTANT_FOR_ACCESSIBILITY_NO
            }, LinearLayout.LayoutParams(look.px(25f), look.px(25f)).apply { marginEnd = look.px(9f) })
            addView(look.label(25f, look.ink, look.bold).apply { setText(R.string.network_app_name); look.heading(this) })
        }
        val title = LinearLayout(this).apply {
            gravity = Gravity.CENTER_VERTICAL
            minimumHeight = look.px(72f)
            setPadding(look.px(20f), look.px(8f), look.px(20f), 0)
            addView(LinearLayout(this@MainActivity).apply { orientation = LinearLayout.VERTICAL; addView(name); addView(line) },
                LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f))
            addView(power)
        }
        val list = LinearLayout(this).apply {
            id = R.id.network_list
            orientation = LinearLayout.VERTICAL
            setPadding(0, look.px(4f), 0, look.px(16f))
        }
        scroll = ScrollView(this).apply { id = R.id.network_scroll; addView(list) }
        nav = NavBar(this, look, NavBar.Place.NETWORK) { open(it) }
        rows = RowList(list, look, actions)
        updateRestart = look.label(15.5f, look.ink, look.semibold).apply {
            id = R.id.update_restart
            setText(R.string.app_update_restart)
            gravity = Gravity.CENTER_VERTICAL
            minimumHeight = look.px(48f)
            setPadding(look.px(20f), 0, look.px(20f), 0)
            background = look.ripple(null)
            isClickable = true
            isFocusable = true
            visibility = View.GONE
            setOnClickListener { updates.restartTapped() }
        }
        updates = AppUpdate.prompt(this)
        AppUpdate.setActivity(this)
        updates.onRestartReady = { show ->
            runOnUiThread {
                if (!isFinishing && !isDestroyed) updateRestart.visibility = if (show) View.VISIBLE else View.GONE
            }
        }
        val root = LinearLayout(this).apply {
            id = R.id.network_screen
            orientation = LinearLayout.VERTICAL
            addView(title)
            addView(updateRestart, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
            addView(scroll, LinearLayout.LayoutParams(MATCH_PARENT, 0, 1f))
            addView(nav, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        }
        setScreen(root, bottomBar = { nav.setBottomInset(it) })
        show()
    }

    private fun showGuideIfNeeded() {
        if (Guide.shouldShow(Terms.agreed(this), Guide.seen(this))) {
            startActivity(Intent(this, GuideActivity::class.java))
        }
    }

    override fun onResume() {
        super.onResume()
        front = true
        NodeController.internetSync()
        terms.askOnce(::showGuideIfNeeded)
        generation++
        // Returning from Android's settings with access granted: the refusal is out of date.
        if (Build.VERSION.SDK_INT >= 37 && checkSelfPermission(StartFlow.LOCAL_NETWORK) == PackageManager.PERMISSION_GRANTED) {
            start.clearRefusal()
        }
        // The identity file can change while the app is closed; look again every time the screen returns.
        if (!NodeController.running) try { NodeController.submit("identity") }
            catch (_: java.util.concurrent.RejectedExecutionException) { }
        // E-54: what the owner wanted and is not running (a refused or failed start) comes back when the app opens.
        if (!PathweftService.active && NodeController.networkWanted(this) && Terms.agreed(this)) {
            try { startForegroundService(Intent(this, PathweftService::class.java)) } catch (_: Exception) { }
        }
        if (NodeController.running && start.missingDirectWifiPermissions().isEmpty()) {
            NodeController.refreshDirectWifi()
        }
        contactsKey = null
        networkAt = 0; inboxAt = 0; slowAt = 0
        handler.post(tick)
        updates.onMainResumed()
    }

    override fun onDestroy() {
        terms.close()
        AppUpdate.setActivity(null)
        updates.onRestartReady = {}
        updates.onMainPaused()
        super.onDestroy()
    }

    /** Nothing is asked of the node while the screen is away, so it stops looking for people without a path by itself. */
    override fun onPause() {
        front = false
        updates.onMainPaused()
        generation++
        asking = false
        loadingInbox = false
        handler.removeCallbacks(tick)
        super.onPause()
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (hasFocus) maybeAskKeepRunning()
    }

    // The data.

    private fun refresh() {
        val now = SystemClock.elapsedRealtime()
        val seq = generation
        if (!NodeController.running) { reply = null; networkAt = 0; unread = 0; invitations = 0; inboxRevision = -1 }
        // The stop of the owner should end within seconds; if the node still runs after a while, say so.
        if (stopping && ((!NodeController.running && !PathweftService.active) || now - stoppingAt > STOPPING_MS)) stopping = false
        if (NodeController.running && !asking && now - networkAt >= NETWORK_MS) {
            asking = true
            networkAt = now
            NodeController.loadNetwork { answer ->
                runOnUiThread {
                    if (seq != generation) return@runOnUiThread
                    asking = false
                    if (answer != null) { reply = NetworkReply.parse(answer); show() }
                }
            }
        }
        val revision = NodeController.chatRevision
        if (NodeController.running && !loadingInbox && (revision != inboxRevision || now - inboxAt >= INBOX_MS)) {
            loadingInbox = true
            inboxAt = now
            NodeController.loadInbox { snapshot ->
                runOnUiThread {
                    if (seq != generation) return@runOnUiThread
                    loadingInbox = false
                    inboxRevision = revision
                    if (snapshot != null) { unread = snapshot.unread; invitations = snapshot.invitations; show() }
                }
            }
        }
        if (now - slowAt >= SLOW_MS) {
            slowAt = now
            wifi = wifiConnected()
            appsAsking = try { AppAccessRegistry.summarize(AppAccess.list(this)).pending } catch (_: Exception) { 0 }
        }
        // The names, and who is blocked, are read again when the contacts or the names change.
        val key = NodeController.contactSettings() + ContactNames.read(this) + NodeController.running
        if (key != contactsKey && now >= contactsRetryAt) { contactsKey = key; loadContacts(seq) }
    }

    private fun loadContacts(seq: Int) {
        // Whatever goes wrong, the same read is tried again soon, and nothing is shown that was not read.
        fun failed() = runOnUiThread { if (seq == generation) { contactsKey = null; contactsRetryAt = SystemClock.elapsedRealtime() + SLOW_MS } }
        try {
            GroupsScreen.loadPinned(this) { pinned ->
                if (pinned == null) return@loadPinned failed()
                try {
                    NodeController.submit("contact_blocks") { blocks ->
                        if (!blocks.optBoolean("ok")) return@submit failed()
                        val blocked = ContactBlocks.parseBlockedIds(blocks)
                        runOnUiThread {
                            if (seq != generation) return@runOnUiThread
                            contacts = pinned.ids.filter { it !in blocked }.map { Contact(it, pinned.names[it]) }
                            show()
                            maybeAskKeepRunning()
                        }
                    }
                } catch (_: java.util.concurrent.RejectedExecutionException) { failed() }
            }
        } catch (_: java.util.concurrent.RejectedExecutionException) { failed() }
    }

    /**
     * E-147 (D-149): Android's own one-tap question once after the first contact. Never at all while the
     * main screen is not really showing, a dialog or another page is in front, the network is off, or
     * Android may not pause Pathweft. The decision is [KeepRunningAsk.shouldAsk].
     */
    private fun maybeAskKeepRunning() {
        val loaded = contacts ?: return
        val asked = KeepRunningAsk.asked(this)
        if (asked || loaded.isEmpty() || !front || isFinishing || isDestroyed || !hasWindowFocus()) return
        val networkOn = NodeController.networkWanted(this)
        val addingPerson = AppUpdateWork.addingPerson
        val termsAgreed = Terms.agreed(this)
        val guideShowing = Guide.shouldShow(termsAgreed, Guide.seen(this))
        val otherPage = addingPerson || KeepRunningAsk.otherPageInFront()
        val screen = when {
            !termsAgreed -> KeepRunningAsk.Screen.BEFORE_YOU_START
            guideShowing || otherPage -> KeepRunningAsk.Screen.OTHER
            else -> KeepRunningAsk.Screen.MAIN
        }
        KeepRunningAsk.maybeAsk(this, KeepRunningAsk.Conditions(
            contacts = loaded.size,
            state = KeepRunning.read(this),
            askedBefore = asked,
            networkOn = networkOn,
            appInFront = front && !isFinishing && !isDestroyed,
            screen = screen,
            dialogInFront = !hasWindowFocus(),
            addingPerson = addingPerson,
        ))
    }

    private fun wifiConnected(): Boolean = try {
        NetworkInterface.getNetworkInterfaces().toList().filter { it.name == "wlan0" }
            .flatMap { it.inetAddresses.toList() }.any { it is Inet4Address }
    } catch (_: Exception) { false }

    private fun granted(permission: String) = checkSelfPermission(permission) == PackageManager.PERMISSION_GRANTED

    private fun bluetoothInput(): BluetoothInput {
        val ble = NodeController.snapshot.optJSONObject("bluetooth") ?: JSONObject()
        val adapter = getSystemService(BluetoothManager::class.java)?.adapter
        val canLook = BlePermissions.centralSupported(Build.VERSION.SDK_INT) && start.centralWanted()
        return BluetoothInput(
            tooOld = Build.VERSION.SDK_INT < 29,
            adapter = when {
                adapter == null -> BluetoothInput.Adapter.MISSING
                adapter.isEnabled -> BluetoothInput.Adapter.ON
                else -> BluetoothInput.Adapter.OFF
            },
            missingPermission = start.missingBluetoothPermissions(central = false).isNotEmpty(),
            canLookForOthers = canLook,
            lookingNeedsPermission = canLook && !granted(BlePermissions.SCAN),
            listening = ble.optBoolean("listening"),
            wanted = ble.optBoolean("wanted"),
            retrying = ble.optBoolean("retrying"),
            links = ble.optJSONArray("links")?.length() ?: 0,
            maxLinks = ble.optInt("max_links", BleLinkLimits.SHIPPED.total),
            error = ble.optString("error").takeIf { it != "null" && it.isNotEmpty() },
        )
    }

    private fun show() {
        val running = NodeController.running && !stopping
        val internet = NodeController.internet
        val screen = NetworkModel.build(NetworkInput(
            internet = internet,
            internetText = internetLabel(internet),
            requestText = resources.getQuantityString(R.plurals.internet_waiting, internet.requests, internet.requests),
            changedContact = NodeController.snapshot.optString("internet_change").takeIf { it.isNotBlank() },
            running = running,
            starting = !stopping && start.starting(),
            reply = reply.takeIf { running },
            contacts = contacts,
            bluetooth = bluetoothInput(),
            wifiConnected = wifi,
            needs = Needs(NodeController.oldIdentity, NodeController.sessions.waitingRequests, invitations, start.localNetworkRefused),
            unreadChats = unread,
            appsAsking = appsAsking,
            nowMs = System.currentTimeMillis(),
            times = NetworkTimes(ZoneId.systemDefault(), Locale.getDefault(), DateFormat.is24HourFormat(this)),
            lan = if (running) LanInput.parse(NodeController.snapshot) else LanInput(),
            wifiAware = if (running) WifiAwareInput.parse(NodeController.snapshot) else WifiAwareInput(),
            wifiDirect = if (running) WifiDirectInput.parse(NodeController.snapshot) else WifiDirectInput(),
        ), texts)
        if (screen == shownScreen) return
        val before = shownScreen
        shownScreen = screen
        if (before?.status != screen.status) line.text = screen.status
        val color = if (screen.tone == Tone.ATTENTION) look.wait else look.soft
        if (color != lineColor) { lineColor = color; line.setTextColor(color) }
        line.typeface = if (screen.tone == Tone.ATTENTION) look.semibold else look.text
        power.checked = screen.switchOn
        power.contentDescription = screen.switchDescription
        rows.show(screen.items)
        nav.show(screen.unreadChats, screen.appsAsking, screen.chatsDescription, screen.appsDescription)
    }

    // What the owner does.

    private fun turn(on: Boolean) {
        if (on) { stopping = false; start.startNetwork(bluetooth = true) }
        else { stopping = true; stoppingAt = SystemClock.elapsedRealtime(); start.stopNetwork() }
        show()
    }

    private fun open(place: NavBar.Place) {
        when (place) {
            NavBar.Place.NETWORK -> scroll.smoothScrollTo(0, 0)
            else -> Places.open(this, place, fromBar = true)
        }
    }

    private val actions = object : NetworkActions {
        override fun run(action: Action) {
            when (action) {
                Action.INTERNET_SETTINGS -> startActivity(Intent(this@MainActivity, InternetSettingsActivity::class.java))
                Action.REVIEW_INTERNET_REQUESTS -> startActivity(Intent(this@MainActivity, InternetRequestsActivity::class.java))
                Action.REVIEW_INTERNET_RELAYS -> startActivity(Intent(this@MainActivity, InternetRequestsActivity::class.java)
                    .putExtra("changes", true))
                Action.TURN_ON_BLUETOOTH -> turnOnBluetooth()
                Action.ALLOW_BLUETOOTH -> start.allowBluetooth()
                Action.START_BLUETOOTH -> start.startBluetooth(wait = true)
                Action.OLDER_IDENTITY -> start.showOldIdentityDialog()
                Action.ANSWER_RESTART -> secureSessionDialogs.show()
                // With exactly one waiting, its review opens at once, as from Chats.
                Action.REVIEW_INVITATIONS -> startActivity(Intent(this@MainActivity, GroupsActivity::class.java)
                    .putExtra(GroupsActivity.EXTRA_REVIEW, true))
                Action.ALLOW_LOCAL_NETWORK -> start.startNetwork(bluetooth = true)
                Action.ALLOW_NEARBY_WIFI -> start.allowNearbyWifi()
            }
        }

        override fun openMap() = startActivity(Intent(this@MainActivity, NetworkMapActivity::class.java))

        override fun openPerson(id: String) = startActivity(Intent(this@MainActivity, PersonActivity::class.java)
            .putExtra(PersonActivity.EXTRA_CONTACT, id).putExtra(PersonActivity.EXTRA_NAME, contacts?.firstOrNull { it.id == id }?.name))

        override fun writeTo(id: String, name: String) = startActivity(Intent(this@MainActivity, GroupChatActivity::class.java)
            .putExtra(GroupChatActivity.EXTRA_CONTACT, id).putExtra("name", name))

        override fun addPerson() = startActivity(Intent(this@MainActivity, AddPersonActivity::class.java))
    }

    /** Android asks the owner itself; the phone needs the permission for Nearby devices to be allowed to ask. */
    @android.annotation.SuppressLint("MissingPermission") // The permission is checked on the line above, where Android needs it.
    private fun turnOnBluetooth() {
        if (Build.VERSION.SDK_INT >= 31 && !granted(BlePermissions.CONNECT)) return start.allowBluetooth()
        @Suppress("DEPRECATION")
        startActivityForResult(Intent(BluetoothAdapter.ACTION_REQUEST_ENABLE), ENABLE_BLUETOOTH)
    }

    override fun onRequestPermissionsResult(code: Int, permissions: Array<out String>, results: IntArray) {
        super.onRequestPermissionsResult(code, permissions, results)
        start.onPermissionResult(code, permissions, results)
    }

    private companion object {
        const val TICK_MS = 500L
        /** The node looks for people without a path while it is asked at least every 15 s; this is well inside. */
        const val NETWORK_MS = 2_000L
        const val SLOW_MS = 2_000L
        const val INBOX_MS = 10_000L
        const val STOPPING_MS = 20_000L
        const val ENABLE_BLUETOOTH = 60
    }
}
