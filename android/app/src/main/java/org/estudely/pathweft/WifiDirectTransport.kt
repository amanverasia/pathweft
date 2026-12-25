package org.estudely.pathweft

import android.annotation.SuppressLint
import android.annotation.TargetApi
import android.app.Application
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.PackageManager
import android.net.wifi.WifiManager
import android.net.wifi.p2p.WifiP2pConfig
import android.net.wifi.p2p.WifiP2pGroup
import android.net.wifi.p2p.WifiP2pInfo
import android.net.wifi.p2p.WifiP2pManager
import android.net.wifi.p2p.nsd.WifiP2pDnsSdServiceInfo
import android.net.wifi.p2p.nsd.WifiP2pDnsSdServiceRequest
import android.os.Build
import android.os.Handler
import android.os.HandlerThread
import android.os.SystemClock
import org.estudely.pathweft.WifiDirectPolicy.Action
import org.estudely.pathweft.WifiDirectPolicy.Phase
import org.json.JSONObject
import java.net.Inet4Address
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.NetworkInterface
import java.net.ServerSocket
import java.net.Socket
import java.security.SecureRandom
import java.util.concurrent.atomic.AtomicLong
import java.util.concurrent.atomic.AtomicReference
import kotlin.concurrent.thread

/**
 * Direct Wi-Fi for phones without Wi-Fi Aware, over Android Wi-Fi Direct (E-80, D-71;
 * `docs/android-wifi-direct-design.md`). Android 13+ with `NEARBY_WIFI_DEVICES` (`neverForLocation`) only, so
 * Location is never asked for. Phones find each other in short windows with Wi-Fi P2P DNS-SD, the largest window
 * nonce creates a group, the others join it by its network name and passphrase, and each client's TCP socket to
 * the owner goes to the node's `adapter.sock` through [BleRawPipeBridge] with kind `direct_wifi`, so Protected
 * Links authenticates and encrypts every link inside Rust.
 *
 * Every change of state runs on one handler thread; [WifiDirectPolicy] makes the decisions. [lock] only guards the
 * switch and the status copy that other threads read, and no binder call or blocking I/O runs while it is held.
 */
internal class WifiDirectTransport(
    private val app: Application,
    /** Shared atomic 4-link Direct Wi-Fi reservation budget across Wi-Fi Aware and Wi-Fi Direct. */
    private val budget: DirectWifiBudget,
    /** Open Wi-Fi Aware links: they share Direct Wi-Fi's places, and with one no window opens. */
    private val awareLinks: () -> Int,
    /** This phone uses Wi-Fi Aware for Direct Wi-Fi (advertised as `a=1`). */
    private val awareInUse: () -> Boolean,
    /** Whether a Wi-Fi Aware slot is still open (the node's `also_on`). */
    private val awareSlotActive: (String) -> Boolean,
    /** This phone has a working same-router Wi-Fi link (advertised as `l=1`). */
    private val lanLinked: () -> Boolean,
    /** Pauses idle Wi-Fi Aware before Wi-Fi Direct opens a window on single-slot radios. */
    private val pauseAware: ((WifiAwareTransport.PauseResult) -> Unit) -> Unit = { it(WifiAwareTransport.PauseResult.ALREADY_FREE) },
    /** Resumes Wi-Fi Aware once Wi-Fi Direct returns to idle. */
    private val resumeAware: () -> Unit = {},
) {
    private val hasFeature: Boolean = try {
        app.packageManager.hasSystemFeature(PackageManager.FEATURE_WIFI_DIRECT)
    } catch (_: Exception) {
        false
    }
    private val supported = WifiDirectPermissions.supported(Build.VERSION.SDK_INT, hasFeature)
    private val tooOld = WifiDirectPermissions.tooOld(Build.VERSION.SDK_INT, hasFeature)
    private val random = SecureRandom()
    private val policy = WifiDirectPolicy(
        newSession = { WifiDirectProtocol.newSession(random) },
        slotActiveElsewhere = { slot -> runCatching { awareSlotActive(slot) }.getOrDefault(false) },
    )

    private val lock = Any()
    private var shownEnabled = false
    private var shownPath: String? = null
    private var shownError: String? = null
    private var shownBlocked = false
    private var shownP2pOff = false
    private var handler: Handler? = null

    // From here on: the handler thread only (sockets and bridges post their results to it).
    private var channelError: String? = null
    private var discoveryError: String? = null
    private var adError: String? = null
    private var enabled = false
    private var adapterPath: String? = null
    private var channel: WifiP2pManager.Channel? = null
    private var receiverRegistered = false
    private var publishedAd: WifiDirectProtocol.Ad? = null
    private var requestAdded = false
    private var lastDiscoverMs = 0L
    private var ticking = false
    private var tickingSlow = false
    private var windowsScheduled = false
    private val lifecycle = DirectRadioLifecycle()
    private var awareReleaseTask: Runnable? = null
    /** Incremented whenever leaving discovery so late DNS-SD callbacks are ignored. */
    private var discoveryEpoch = 0L
    /** Only TXT callbacks bound to the active [discoveryEpoch] after `addServiceRequest` succeeds are accepted. */
    private var txtAcceptingEpoch = -1L
    /** Whether current Android P2P group state has been observed or probed for this session. */
    private var groupStateKnown = false
    private var probeTimeoutTask: Runnable? = null
    private val removalTimeoutTasks = HashMap<GroupKey, Runnable>()
    private var pendingProbeOpen: Boolean? = null
    private var pendingPostRemoveOpen: Boolean? = null
    /** A group that is not ours exists (another app, or the system): no window opens, and it is never touched. */
    private var foreignGroup = false
    /** The group we asked Android for (created or joined), until it ends. */
    private var request: GroupRequest? = null
    private var server: ServerSocket? = null
    private val bridges = HashMap<String, BleRawPipeBridge>()
    /** Confirmed Pathweft groups (created or joined by us) kept for removal or post-loss reconciliation. */
    private val confirmedGroups = LinkedHashSet<GroupKey>()
    /** Bumped whenever a group ends or everything stops: late results of sockets and Android are dropped. */
    private val generation = AtomicLong(0)
    private val pendingLock = Any()
    private val pendingSockets = LinkedHashMap<Socket, Long>()
    private var pendingDialSocket: Socket? = null

    private class GroupRequest(val owner: Boolean, val networkName: String) {
        var formed = false
        var groupInterface: String? = null
    }

    internal data class GroupKey(val name: String, val owner: Boolean)

    private class OwnerListener(val server: ServerSocket, val address: Inet4Address, val prefix: Int)

    private val manager: WifiP2pManager? by lazy {
        runCatching { app.getSystemService(WifiP2pManager::class.java) }.getOrNull()
    }

    private val wifi: WifiManager? by lazy {
        runCatching { app.getSystemService(WifiManager::class.java) }.getOrNull()
    }

    private val preferences by lazy { app.getSharedPreferences(PREFERENCES, Context.MODE_PRIVATE) }

    /** Runs on the handler thread (registered with it). */
    private val receiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            if (Build.VERSION.SDK_INT >= 33) onBroadcast(intent)
        }
    }

    private val tickTask = Runnable { onTick() }
    private val windowTask = Runnable { onScheduledWindow() }
    private val closeTask = Runnable { closeChannelWhenIdle() }
    private var giveUpTask: Runnable? = null
    private val reconcileTask = Runnable {
        lifecycle.cleanup.onScheduledRun()
        if (hasPermission() && (enabled || (!lifecycle.cleanup.exhausted && hasCleanupWork()))) {
            probeGroupState(openAfter = null)
        } else {
            abandonPendingCleanup()
        }
    }
    /** The last Wi-Fi P2P state Android reported; only true after an off transition from an active state. */
    private var p2pEnabled: Boolean? = null
    private var p2pOff = false
    /** Until then a `removeGroup` or `cancelConnect` may still be on its way: the channel stays open. */
    private var removingUntilMs = 0L

    /** Follows the switches (`NodeSwitches.wifiDirectEnabled`). [force]: the owner looked (screen, permission): a window opens. */
    fun setEnabled(on: Boolean, adapterSocketPath: String?, force: Boolean = false) {
        if (!supported || Build.VERSION.SDK_INT < 33) return
        val target: Handler
        synchronized(lock) {
            if (on && !force && shownEnabled && shownPath == adapterSocketPath) return
            if (!on && !shownEnabled) return
            shownEnabled = on
            shownPath = if (on) adapterSocketPath else null
            if (!on) {
                shownError = null
                shownBlocked = false
                shownP2pOff = false
            }
            target = ensureHandlerLocked()
        }
        target.post { if (on) enable(adapterSocketPath, force) else disable() }
    }

    /** Wi-Fi Direct links that are open now. */
    fun activeLinks(): Int = policy.linkCount()

    /** For `NodeController.snapshot` (`wifi_direct`): never an address, a name or a nonce. */
    fun status(): JSONObject {
        val json = JSONObject().put("supported", supported).put("too_old", tooOld)
        if (!supported) {
            return json.put("available", false).put("missing_permission", false)
                .put("blocked", false).put("active", false)
                .put("links", 0).put("max_links", WifiDirectPolicy.MAX_CLIENTS).put("role", "idle")
                .put("window", false).put("error", JSONObject.NULL)
        }
        val permitted = hasPermission()
        val wifiOn = wifiOn()
        val on: Boolean
        val error: String?
        val blocked: Boolean
        val p2pOff: Boolean
        synchronized(lock) {
            on = shownEnabled
            error = shownError
            blocked = shownBlocked
            p2pOff = shownP2pOff
        }
        val role = when (policy.phase()) {
            Phase.IDLE -> "idle"
            Phase.LOOKING, Phase.LISTED -> "looking"
            Phase.CREATING, Phase.OWNER -> "owner"
            Phase.JOINING, Phase.CLIENT -> "client"
        }
        val availableNow = wifiOn && !p2pOff
        val activeNow = on && permitted && availableNow && error.isNullOrEmpty() && !blocked
        return json.put("available", availableNow)
            .put("missing_permission", on && !permitted)
            .put("blocked", blocked)
            .put("active", activeNow)
            .put("links", policy.linkCount())
            .put("max_links", WifiDirectPolicy.MAX_CLIENTS)
            .put("role", role)
            .put("window", policy.windowOpen())
            .put("error", error ?: JSONObject.NULL)
    }

    private fun ensureHandlerLocked(): Handler {
        handler?.let { return it }
        val worker = HandlerThread("pathweft-wifi-direct").apply {
            isDaemon = true
            start()
        }
        return Handler(worker.looper).also { handler = it }
    }

    private fun post(task: () -> Unit): Boolean = handler?.post(task) == true

    private fun hasPermission(): Boolean =
        app.checkSelfPermission(WifiAwarePermissions.NEARBY_WIFI_DEVICES) == PackageManager.PERMISSION_GRANTED

    private fun wifiOn(): Boolean = runCatching { wifi?.isWifiEnabled == true }.getOrDefault(false)

    private fun readSelf(): WifiDirectPolicy.Self = WifiDirectPolicy.Self(
        aware = runCatching { awareInUse() }.getOrDefault(false),
        lan = runCatching { lanLinked() }.getOrDefault(false),
        awareLinks = runCatching { awareLinks() }.getOrDefault(0),
    )

    private fun publishError() {
        val combined = channelError ?: discoveryError ?: adError
        synchronized(lock) { shownError = combined }
    }

    private fun setChannelError(message: String?) {
        channelError = message
        publishError()
    }

    private fun setDiscoveryError(message: String?) {
        discoveryError = message
        publishError()
    }

    private fun setAdError(message: String?) {
        adError = message
        publishError()
    }

    private fun clearErrors() {
        channelError = null
        discoveryError = null
        adError = null
        publishError()
    }

    private fun setBlocked(blocked: Boolean) {
        foreignGroup = blocked
        synchronized(lock) { shownBlocked = blocked }
    }

    private fun setP2pOff(off: Boolean) {
        p2pOff = off
        synchronized(lock) { shownP2pOff = off }
    }

    // The switch.

    @TargetApi(33)
    private fun enable(path: String?, force: Boolean) {
        val changed = !enabled || adapterPath != path
        // A new node: the links of the old one are gone.
        if (changed && enabled) stopSession()
        enabled = true
        adapterPath = path
        lifecycle.clearPendingRemovals()
        cancelAllRemovalTimeouts()
        lifecycle.cleanup.startNewSession()
        cancelGiveUp()
        cancelReconcile()
        if (!hasPermission()) {
            stopSession()
            abandonPendingCleanup()
            return
        }
        registerReceiver()
        scheduleWindows()
        probeGroupState(openAfter = if (changed || force) true else null)
    }

    @TargetApi(33)
    private fun disable() {
        enabled = false
        adapterPath = null
        clearErrors()
        invalidateProbeAndTimeout()
        cancelAwareReleaseWait()
        pendingProbeOpen = null
        pendingPostRemoveOpen = null
        groupStateKnown = false
        setBlocked(false)
        p2pEnabled = null
        setP2pOff(false)
        stopSession()
        handler?.removeCallbacks(windowTask)
        handler?.removeCallbacks(tickTask)
        windowsScheduled = false
        ticking = false
        tickingSlow = false
        if (!wifiOn() || !hasPermission()) {
            abandonPendingCleanup()
            return
        }
        if (confirmedGroups.isNotEmpty() &&
            lifecycle.pendingRemovals.isEmpty() &&
            !lifecycle.cleanup.scheduled &&
            !lifecycle.cleanup.exhausted
        ) {
            scheduleReconcile()
        }
        // A forming owner group or pending cleanup must still be observed for a bounded time.
        if (!lifecycle.hasActiveDisabledCleanup(confirmedGroups.isNotEmpty())) {
            cancelGiveUp()
            unregisterReceiver()
        } else if (giveUpTask == null) {
            scheduleGiveUp(lifecycle.cleanup.generation)
        }
    }

    private fun cancelReconcile() {
        handler?.removeCallbacks(reconcileTask)
        lifecycle.cleanup.onScheduledRun()
    }

    private fun cancelGiveUp() {
        giveUpTask?.let { handler?.removeCallbacks(it) }
        giveUpTask = null
    }

    private fun scheduleGiveUp(cGen: Long) {
        cancelGiveUp()
        val task = Runnable {
            giveUpTask = null
            giveUpStale(cGen)
        }
        giveUpTask = task
        handler?.postDelayed(task, STALE_GIVE_UP_MS)
    }

    /**
     * An unconfirmed owner group creation that ended before forming has not shown up: make give-up terminal for
     * [cGen] while canceling any outstanding probe and retaining confirmed ownership on disk for future enabled sessions.
     */
    @TargetApi(33)
    private fun giveUpStale(cGen: Long) {
        if (!lifecycle.onGiveUp(cGen)) return
        cancelGiveUp()
        cancelReconcile()
        cancelProbeTimeout()
        cancelAllRemovalTimeouts()
        pendingProbeOpen = null
        closeChannelWhenIdle()
        if (!enabled) unregisterReceiver()
    }

    @TargetApi(33)
    private fun abandonPendingCleanup() {
        cancelGiveUp()
        cancelReconcile()
        cancelProbeTimeout()
        cancelAllRemovalTimeouts()
        pendingProbeOpen = null
        lifecycle.abandonPendingCleanup()
        closeChannelWhenIdle()
        if (!enabled) unregisterReceiver()
    }

    private fun cancelRemovalTimeout(key: GroupKey) {
        removalTimeoutTasks.remove(key)?.let { handler?.removeCallbacks(it) }
    }

    private fun cancelAllRemovalTimeouts() {
        for (task in removalTimeoutTasks.values) handler?.removeCallbacks(task)
        removalTimeoutTasks.clear()
    }

    @TargetApi(33)
    private fun scheduleRemovalTimeout(key: GroupKey, cGen: Long, token: Long) {
        cancelRemovalTimeout(key)
        lateinit var task: Runnable
        task = Runnable {
            if (removalTimeoutTasks[key] === task) removalTimeoutTasks.remove(key)
            onRemovalTimeout(key, cGen, token)
        }
        removalTimeoutTasks[key] = task
        if (handler?.postDelayed(task, REMOVAL_CALLBACK_TIMEOUT_MS) != true) {
            removalTimeoutTasks.remove(key)
            onRemovalTimeout(key, cGen, token)
        }
    }

    @TargetApi(33)
    private fun onRemovalTimeout(key: GroupKey, cGen: Long, token: Long) {
        if (!lifecycle.onRemovalCallbackTimeout(key, cGen, token)) return
        finishRemoval(key, succeeded = false, cGen = cGen)
    }

    private fun cancelProbeTimeout() {
        probeTimeoutTask?.let { handler?.removeCallbacks(it) }
        probeTimeoutTask = null
    }

    private fun invalidateProbeAndTimeout() {
        cancelProbeTimeout()
        lifecycle.invalidateProbe()
    }

    @TargetApi(33)
    private fun scheduleProbeTimeout(pGen: Long) {
        cancelProbeTimeout()
        val task = Runnable {
            probeTimeoutTask = null
            onProbeTimeout(pGen)
        }
        probeTimeoutTask = task
        if (handler?.postDelayed(task, PROBE_TIMEOUT_MS) != true) {
            probeTimeoutTask = null
        }
    }

    @TargetApi(33)
    private fun onProbeTimeout(pGen: Long) {
        if (!lifecycle.onProbeTimeout(pGen)) return
        pendingProbeOpen = null
        finishFailedProbe()
    }

    @TargetApi(33)
    private fun finishFailedProbe() {
        if (!lifecycle.cleanup.exhausted && hasCleanupWork() && hasPermission() && wifiOn()) {
            scheduleReconcile()
        } else {
            abandonPendingCleanup()
        }
    }

    /** Ends the group, the window and the channel, and forgets the window (but not the backoff). */
    @TargetApi(33)
    private fun stopSession() {
        cancelAwareReleaseWait()
        handler?.removeCallbacks(tickTask)
        ticking = false
        tickingSlow = false
        endGroup()
        policy.stop()
        endDiscovery(closeChannel = true)
    }

    @TargetApi(33)
    private fun registerReceiver() {
        if (receiverRegistered) return
        val filter = IntentFilter().apply {
            addAction(WifiP2pManager.WIFI_P2P_STATE_CHANGED_ACTION)
            addAction(WifiP2pManager.WIFI_P2P_CONNECTION_CHANGED_ACTION)
            addAction(Intent.ACTION_USER_PRESENT)
        }
        receiverRegistered = runCatching {
            app.registerReceiver(receiver, filter, null, handler, Context.RECEIVER_NOT_EXPORTED)
            true
        }.getOrDefault(false)
    }

    private fun unregisterReceiver() {
        if (!receiverRegistered) return
        receiverRegistered = false
        runCatching { app.unregisterReceiver(receiver) }
    }

    // Windows.

    private fun scheduleWindows() {
        if (windowsScheduled || !enabled) return
        windowsScheduled = true
        handler?.postDelayed(windowTask, WifiDirectPolicy.nextWindowDelay(System.currentTimeMillis()))
    }

    private fun onScheduledWindow() {
        windowsScheduled = false
        scheduleWindows()
        openWindow(forced = false)
    }

    @TargetApi(33)
    private fun openWindow(forced: Boolean) {
        if (!enabled || adapterPath.isNullOrBlank()) {
            closeChannelWhenIdle()
            return
        }
        if (!hasPermission()) {
            stopSession()
            abandonPendingCleanup()
            return
        }
        if (!wifiOn() || p2pOff) {
            closeChannelWhenIdle()
            return
        }
        if (policy.phase() == Phase.IDLE && (!groupStateKnown || foreignGroup)) {
            probeGroupState(openAfter = forced)
            return
        }
        if (foreignGroup) {
            onForeignGroupDetected()
            return
        }
        val wasIdle = policy.phase() == Phase.IDLE
        if (!policy.openWindow(forced, readSelf())) {
            closeChannelWhenIdle()
            return
        }
        if (wasIdle) {
            val pauseGen = lifecycle.awareYield.beginAcquire()
            if (pauseGen != null) {
                clearErrors()
                pauseAware { result ->
                    if (!post { onAwarePauseAcknowledged(pauseGen, result) } &&
                        result != WifiAwareTransport.PauseResult.BUSY
                    ) {
                        resumeAware()
                    }
                }
                return
            }
            if (!lifecycle.awareYield.waitingForRelease) {
                startWindowDiscovery()
            }
            return
        }
        if (!lifecycle.awareYield.waitingForRelease) ensureTicking()
    }

    @TargetApi(33)
    private fun onAwarePauseAcknowledged(pauseGen: Long, result: WifiAwareTransport.PauseResult) {
        val outcome = lifecycle.awareYield.onPauseAcknowledged(pauseGen, result) ?: return
        val eligible = enabled &&
            !adapterPath.isNullOrBlank() &&
            hasPermission() &&
            wifiOn() &&
            !p2pOff &&
            !foreignGroup &&
            policy.phase() == Phase.LOOKING
        when (outcome) {
            AwareYieldState.AcquireOutcome.BUSY -> {
                if (policy.phase() != Phase.IDLE) policy.stop()
                closeChannelWhenIdle()
            }
            AwareYieldState.AcquireOutcome.WAIT_FOR_RELEASE -> {
                if (!eligible) {
                    cancelAwareReleaseWait()
                    if (policy.phase() != Phase.IDLE) policy.stop()
                    closeChannelWhenIdle()
                } else {
                    scheduleAwareReleaseStart(pauseGen)
                }
            }
            AwareYieldState.AcquireOutcome.READY_NOW -> {
                if (!eligible) {
                    if (policy.phase() != Phase.IDLE) policy.stop()
                    closeChannelWhenIdle()
                } else {
                    startWindowDiscovery()
                }
            }
        }
    }

    private fun cancelAwareReleaseWait() {
        awareReleaseTask?.let { handler?.removeCallbacks(it) }
        awareReleaseTask = null
        lifecycle.awareYield.cancelReleaseWait()
    }

    @TargetApi(33)
    private fun scheduleAwareReleaseStart(waitGen: Long) {
        awareReleaseTask?.let { handler?.removeCallbacks(it) }
        val task = Runnable {
            awareReleaseTask = null
            onAwareReleased(waitGen)
        }
        awareReleaseTask = task
        if (handler?.postDelayed(task, AWARE_RELEASE_DELAY_MS) != true) {
            awareReleaseTask = null
            onAwareReleased(waitGen)
        }
    }

    @TargetApi(33)
    private fun onAwareReleased(waitGen: Long) {
        if (!lifecycle.awareYield.finishReleaseWait(waitGen)) return
        if (!enabled || adapterPath.isNullOrBlank() || !hasPermission() || !wifiOn() || p2pOff || foreignGroup) {
            if (policy.phase() != Phase.IDLE) policy.stop()
            closeChannelWhenIdle()
            return
        }
        if (policy.phase() != Phase.LOOKING) {
            closeChannelWhenIdle()
            return
        }
        startWindowDiscovery()
    }

    @TargetApi(33)
    private fun startWindowDiscovery() {
        if (ensureChannel() == null) {
            policy.stop()
            setChannelError("Wi-Fi Direct could not start.")
            closeChannelWhenIdle()
            return
        }
        clearErrors()
        startLooking()
        ensureTicking()
    }

    @TargetApi(33)
    private fun ensureTicking() {
        if (!enabled || policy.phase() == Phase.IDLE) return
        val slow = policy.phase() == Phase.OWNER || policy.phase() == Phase.CLIENT
        if (ticking) {
            if (tickingSlow && !slow) {
                handler?.removeCallbacks(tickTask)
                ticking = false
                tickingSlow = false
            } else {
                return
            }
        }
        ticking = true
        tickingSlow = slow
        handler?.postDelayed(tickTask, if (slow) SLOW_TICK_MS else TICK_MS)
    }

    @TargetApi(33)
    private fun onTick() {
        ticking = false
        tickingSlow = false
        if (!enabled) return
        if (!wifiOn()) {
            // Wi-Fi went off: Android ends every group with it.
            stopSession()
            return
        }
        if (foreignGroup) {
            onForeignGroupDetected()
            return
        }
        val self = readSelf()
        handle(policy.tick(self))
        val phase = policy.phase()
        val waitingForAware = lifecycle.awareYield.waitingForRelease
        if (channel != null && phase in ADVERTISING && !foreignGroup && !waitingForAware) syncAd(self)
        val discoverInterval = if (requestAdded) REDISCOVER_MS else REQUEST_RETRY_MS
        if ((phase == Phase.LOOKING || phase == Phase.LISTED) &&
            !foreignGroup &&
            !waitingForAware &&
            SystemClock.elapsedRealtime() - lastDiscoverMs >= discoverInterval
        ) {
            if (requestAdded) discover() else addRequest()
        }
        if (!waitingForAware) ensureTicking()
    }

    @TargetApi(33)
    private fun handle(action: Action) {
        when (action) {
            Action.None -> {}
            Action.EndWindow -> endDiscovery(closeChannel = true)
            Action.CreateGroup -> startCreate()
            is Action.Join -> startJoin(action.ad)
            is Action.EndGroup -> {
                endGroup()
                if (action.endWindow || foreignGroup) endDiscovery(closeChannel = true) else startLooking()
            }
        }
        ensureTicking()
    }

    // The channel, the advertisement and the search.

    private fun ensureChannel(): WifiP2pManager.Channel? {
        channel?.let { return it }
        val p2p = manager ?: return null
        val looper = handler?.looper ?: return null
        val made = AtomicReference<WifiP2pManager.Channel?>(null)
        val created = runCatching {
            p2p.initialize(app, looper) { onChannelLost(made.get()) }
        }.getOrNull() ?: return null
        made.set(created)
        channel = created
        return created
    }

    /** Android dropped our channel: keep confirmed/pending own group state and reconcile once re-initialized. */
    @TargetApi(33)
    private fun onChannelLost(lost: WifiP2pManager.Channel?) {
        if (lost == null || lost !== channel) return
        val former = request
        channel = null
        cancelProbeTimeout()
        cancelAllRemovalTimeouts()
        awareReleaseTask?.let { handler?.removeCallbacks(it) }
        awareReleaseTask = null
        discoveryEpoch += 1
        txtAcceptingEpoch = -1L
        generation.incrementAndGet()
        closeLinks()
        request = null
        val formerOwnerCreate = if (former != null) {
            if (former.formed) {
                addConfirmedGroup(GroupKey(former.networkName, former.owner))
                null
            } else if (former.owner) {
                former.networkName
            } else {
                null
            }
        } else {
            null
        }
        publishedAd = null
        requestAdded = false
        groupStateKnown = false
        setBlocked(false)
        policy.stop()
        val act = lifecycle.onChannelLost(
            formerOwnerCreate = formerOwnerCreate,
            hasOtherCleanupWork = confirmedGroups.isNotEmpty() || storedOwnedGroupName() != null,
            canReconcile = hasPermission() && wifiOn(),
        )
        if (act.armGiveUp && giveUpTask == null) scheduleGiveUp(lifecycle.cleanup.generation)
        if (act.reconcile) {
            scheduleReconcile()
        } else if (act.abandon) {
            abandonPendingCleanup()
        } else {
            closeChannelWhenIdle()
        }
    }

    private fun startLooking() {
        if (foreignGroup || channel == null || !hasPermission()) return
        discoveryEpoch += 1
        txtAcceptingEpoch = -1L
        publishedAd = null
        syncAd(readSelf())
        lastDiscoverMs = SystemClock.elapsedRealtime()
        addRequest()
    }

    /** Asks only for our record (a TXT query for `pathweft._pathweft._tcp`), then searches. */
    @SuppressLint("MissingPermission")
    private fun addRequest() {
        val ch = channel ?: return
        val p2p = manager ?: return
        if (foreignGroup || !hasPermission()) return
        val epoch = discoveryEpoch
        txtAcceptingEpoch = -1L
        requestAdded = false
        lastDiscoverMs = SystemClock.elapsedRealtime()
        runCatching { p2p.clearServiceRequests(ch, null) }
        val txt = WifiP2pManager.DnsSdTxtRecordListener { name, record, _ -> onTxt(ch, epoch, name, record) }
        val service = WifiP2pManager.DnsSdServiceResponseListener { _, _, _ -> }
        if (runCatching { p2p.setDnsSdResponseListeners(ch, service, txt) }.isFailure) {
            setDiscoveryError("Wi-Fi Direct could not start.")
            return
        }
        val query = WifiP2pDnsSdServiceRequest.newInstance(WifiDirectProtocol.INSTANCE_NAME, WifiDirectProtocol.SERVICE_TYPE)
        val asked = runCatching {
            p2p.addServiceRequest(
                ch,
                query,
                listener(
                    onSuccess = {
                        if (enabled &&
                            !foreignGroup &&
                            channel === ch &&
                            epoch == discoveryEpoch &&
                            policy.phase() in setOf(Phase.LOOKING, Phase.LISTED)
                        ) {
                            requestAdded = true
                            setDiscoveryError(null)
                            discover()
                        }
                    },
                    onFailure = {
                        if (channel === ch && epoch == discoveryEpoch) {
                            requestAdded = false
                            txtAcceptingEpoch = -1L
                            setDiscoveryError("Wi-Fi Direct could not start.")
                        }
                    },
                ),
            )
        }.isSuccess
        if (!asked) {
            requestAdded = false
            txtAcceptingEpoch = -1L
            setDiscoveryError("Wi-Fi Direct could not start.")
        }
    }

    @SuppressLint("MissingPermission")
    private fun discover() {
        val ch = channel ?: return
        val p2p = manager ?: return
        if (foreignGroup || !hasPermission()) return
        val epoch = discoveryEpoch
        lastDiscoverMs = SystemClock.elapsedRealtime()
        val asked = runCatching {
            p2p.discoverServices(
                ch,
                listener(
                    onSuccess = {
                        if (enabled &&
                            !foreignGroup &&
                            channel === ch &&
                            epoch == discoveryEpoch &&
                            policy.phase() in setOf(Phase.LOOKING, Phase.LISTED)
                        ) {
                            txtAcceptingEpoch = epoch
                            setDiscoveryError(null)
                        }
                    },
                    onFailure = { reason ->
                        if (channel === ch && epoch == discoveryEpoch) {
                            txtAcceptingEpoch = -1L
                            if (reason == WifiP2pManager.NO_SERVICE_REQUESTS) {
                                requestAdded = false
                            }
                            setDiscoveryError("Wi-Fi Direct could not start.")
                        }
                    },
                ),
            )
        }.isSuccess
        if (!asked) {
            txtAcceptingEpoch = -1L
            setDiscoveryError("Wi-Fi Direct could not start.")
        }
    }

    @SuppressLint("MissingPermission")
    private fun syncAd(self: WifiDirectPolicy.Self) {
        val wanted = policy.ad(self)
        if (wanted == null) setAdError(null)
        if (wanted == publishedAd) return
        val ch = channel ?: return
        val p2p = manager ?: return
        if (!hasPermission()) return
        val epoch = discoveryEpoch
        runCatching { p2p.clearLocalServices(ch, null) }
        publishedAd = wanted
        if (wanted == null) return
        val info = WifiP2pDnsSdServiceInfo.newInstance(
            WifiDirectProtocol.INSTANCE_NAME, WifiDirectProtocol.SERVICE_TYPE, WifiDirectProtocol.encode(wanted),
        )
        val asked = runCatching {
            p2p.addLocalService(
                ch,
                info,
                listener(
                    onSuccess = {
                        if (channel === ch && epoch == discoveryEpoch && publishedAd == wanted) {
                            setAdError(null)
                        }
                    },
                    onFailure = {
                        if (channel === ch && epoch == discoveryEpoch && publishedAd == wanted) {
                            publishedAd = null
                            setAdError("Wi-Fi Direct could not start.")
                        }
                    },
                ),
            )
        }.isSuccess
        if (!asked) {
            publishedAd = null
            setAdError("Wi-Fi Direct could not start.")
        }
    }

    private fun onTxt(
        source: WifiP2pManager.Channel,
        epoch: Long,
        fullDomainName: String?,
        record: Map<String, String>?,
    ) {
        if (!enabled ||
            foreignGroup ||
            channel !== source ||
            epoch != discoveryEpoch ||
            epoch != txtAcceptingEpoch ||
            policy.phase() !in setOf(Phase.LOOKING, Phase.LISTED) ||
            !WifiDirectProtocol.isOurRecord(fullDomainName)
        ) {
            return
        }
        WifiDirectProtocol.decode(record)?.let(policy::onAd)
    }

    /** Stops the search and the advertisement; [closeChannel] also lets Android switch the P2P interface off. */
    @TargetApi(33)
    private fun endDiscovery(closeChannel: Boolean) {
        discoveryEpoch += 1
        txtAcceptingEpoch = -1L
        val ch = channel
        val p2p = manager
        if (ch != null && p2p != null) {
            runCatching { p2p.stopPeerDiscovery(ch, null) }
            runCatching { p2p.clearServiceRequests(ch, null) }
            runCatching { p2p.clearLocalServices(ch, null) }
        }
        publishedAd = null
        requestAdded = false
        if (closeChannel) closeChannelWhenIdle()
    }

    /** Closes the channel once no group of ours is asked for, forming, or still being removed. */
    @TargetApi(33)
    private fun closeChannelWhenIdle() {
        handler?.removeCallbacks(closeTask)
        val ch = channel
        val phaseIsIdle = policy.phase() == Phase.IDLE
        if (!lifecycle.canCloseIdleChannel(hasRequest = request != null, phaseIsIdle = phaseIsIdle)) {
            return
        }
        val wait = removingUntilMs - SystemClock.elapsedRealtime()
        if (wait > 0 && ch != null) {
            handler?.postDelayed(closeTask, wait)
            return
        }
        if (ch != null) {
            runCatching { ch.close() }
            channel = null
            invalidateProbeAndTimeout()
        }
        lifecycle.tryReleaseAwareIfIdle(hasRequest = request != null, phaseIsIdle = phaseIsIdle, resumeAware = resumeAware)
        if (!enabled && !lifecycle.hasActiveDisabledCleanup(confirmedGroups.isNotEmpty())) {
            cancelGiveUp()
            unregisterReceiver()
        }
    }

    // Owning a group.

    @TargetApi(33)
    @SuppressLint("MissingPermission")
    private fun startCreate() {
        discoveryEpoch += 1
        txtAcceptingEpoch = -1L
        if (foreignGroup || !groupStateKnown) {
            onForeignGroupDetected()
            return
        }
        val session = policy.session()
        val ch = channel
        val p2p = manager
        if (session == null || ch == null || p2p == null || !hasPermission()) {
            handle(policy.onCreateFailed())
            return
        }
        val config = try {
            WifiP2pConfig.Builder()
                .setNetworkName(session.networkName)
                .setPassphrase(session.passphrase)
                .enablePersistentMode(false)
                .build()
        } catch (_: Exception) {
            handle(policy.onCreateFailed())
            return
        }
        request = GroupRequest(owner = true, networkName = session.networkName)
        val gen = generation.get()
        val asked = runCatching {
            p2p.createGroup(ch, config, listener(onFailure = { if (gen == generation.get()) handle(policy.onCreateFailed()) }))
        }.isSuccess
        if (!asked) handle(policy.onCreateFailed())
    }

    private fun ownerFormed(group: WifiP2pGroup, wanted: GroupRequest) {
        val groupName = group.networkName ?: wanted.networkName
        if (!policy.onGroupCreated()) {
            wanted.formed = true
            addConfirmedGroup(GroupKey(groupName, owner = true))
            handle(Action.EndGroup(endWindow = !policy.windowOpen()))
            return
        }
        wanted.formed = true
        wanted.groupInterface = group.`interface`
        addConfirmedGroup(GroupKey(groupName, owner = true))
        rememberOwnedGroupName(groupName)
        val session = policy.session()
        val name = group.`interface`
        if (session == null || name.isNullOrBlank()) {
            handle(policy.onCreateFailed())
            return
        }
        val gen = generation.get()
        thread(name = "pathweft-p2p-listen", isDaemon = true) {
            val listening = openOwnerListener(name, session.port)
            if (!post { onOwnerListening(gen, listening) }) listening?.server?.let { runCatching { it.close() } }
        }
    }

    private fun onOwnerListening(gen: Long, listening: OwnerListener?) {
        if (listening == null) {
            if (gen == generation.get()) handle(policy.onCreateFailed())
            return
        }
        if (gen != generation.get() || policy.phase() != Phase.OWNER) {
            runCatching { listening.server.close() }
            return
        }
        server = listening.server
        syncAd(readSelf())
        thread(name = "pathweft-p2p-accept", isDaemon = true) { acceptLoop(gen, listening) }
    }

    /** The group's own IPv4 address (Android configures it right after the group forms), then the advertised port. */
    private fun openOwnerListener(interfaceName: String, port: Int): OwnerListener? {
        val deadline = SystemClock.elapsedRealtime() + ADDRESS_WAIT_MS
        while (SystemClock.elapsedRealtime() < deadline) {
            val found = runCatching {
                NetworkInterface.getByName(interfaceName)?.interfaceAddresses
                    ?.firstOrNull { it.address is Inet4Address }
            }.getOrNull()
            if (found != null) {
                val address = found.address as Inet4Address
                return runCatching {
                    val socket = ServerSocket()
                    try {
                        socket.reuseAddress = true
                        socket.bind(InetSocketAddress(address, port), LISTEN_BACKLOG)
                    } catch (failure: Exception) {
                        runCatching { socket.close() }
                        throw failure
                    }
                    OwnerListener(socket, address, found.networkPrefixLength.toInt())
                }.getOrNull()
            }
            runCatching { Thread.sleep(ADDRESS_POLL_MS) }
        }
        return null
    }

    private fun acceptLoop(gen: Long, listening: OwnerListener) {
        while (gen == generation.get() && !listening.server.isClosed) {
            val client = try {
                listening.server.accept()
            } catch (_: Exception) {
                break
            }
            if (!isGroupPeer(client.inetAddress, listening.address, listening.prefix) || !policy.allowConnection()) {
                runCatching { client.close() }
                continue
            }
            val admitted = synchronized(pendingLock) {
                val activeForGen = pendingSockets.values.count { it == gen }
                if (gen == generation.get() && activeForGen < MAX_PENDING_PREAMBLES) {
                    pendingSockets[client] = gen
                    true
                } else {
                    false
                }
            }
            if (!admitted) {
                runCatching { client.close() }
                continue
            }
            thread(name = "pathweft-p2p-preamble", isDaemon = true) {
                var handedOff = false
                try {
                    val preamble = readPreamble(client)
                    if (preamble != null && post { onClientPreamble(gen, client, preamble) }) {
                        handedOff = true
                    } else {
                        runCatching { client.close() }
                    }
                } finally {
                    if (!handedOff) {
                        synchronized(pendingLock) { pendingSockets.remove(client) }
                    }
                }
            }
        }
        runCatching { listening.server.close() }
    }

    private fun onClientPreamble(gen: Long, client: Socket, preamble: WifiDirectProtocol.Preamble) {
        synchronized(pendingLock) { pendingSockets.remove(client) }
        val path = adapterPath
        if (gen != generation.get() || path.isNullOrBlank()) {
            runCatching { client.close() }
            return
        }
        val pendingToken = "p2p:in:$gen:${System.nanoTime()}"
        if (!budget.tryReserve(pendingToken, DirectWifiBudget.Kind.DIRECT)) {
            runCatching { client.close() }
            return
        }
        val slot = policy.admitClient(preamble, readSelf())
        if (slot == null) {
            budget.release(pendingToken)
            runCatching { client.close() }
            return
        }
        val budgetToken = "p2p:slot:$slot"
        if (!budget.promote(pendingToken, budgetToken, DirectWifiBudget.Kind.DIRECT)) {
            budget.release(pendingToken)
            runCatching { client.close() }
            handle(policy.onLinkClosed(slot, null))
            return
        }
        if (!startBridge(gen, client, slot, "responder", path)) {
            budget.release(budgetToken)
            handle(policy.onLinkClosed(slot, null))
        } else {
            syncAd(readSelf())
        }
    }

    // Joining a group.

    @TargetApi(33)
    @SuppressLint("MissingPermission")
    private fun startJoin(owner: WifiDirectProtocol.Ad) {
        discoveryEpoch += 1
        txtAcceptingEpoch = -1L
        if (foreignGroup || !groupStateKnown) {
            onForeignGroupDetected()
            return
        }
        val ch = channel
        val p2p = manager
        if (ch == null || p2p == null || !hasPermission()) {
            handle(policy.onJoinFailed())
            return
        }
        syncAd(readSelf())
        val config = try {
            WifiP2pConfig.Builder()
                .setNetworkName(owner.session.networkName)
                .setPassphrase(owner.session.passphrase)
                .build()
        } catch (_: Exception) {
            handle(policy.onJoinFailed())
            return
        }
        request = GroupRequest(owner = false, networkName = owner.session.networkName)
        val gen = generation.get()
        val asked = runCatching {
            p2p.connect(ch, config, listener(onFailure = { if (gen == generation.get()) handle(policy.onJoinFailed()) }))
        }.isSuccess
        if (!asked) handle(policy.onJoinFailed())
    }

    private fun clientFormed(group: WifiP2pGroup, info: WifiP2pInfo?, wanted: GroupRequest) {
        wanted.formed = true
        wanted.groupInterface = group.`interface`
        addConfirmedGroup(GroupKey(group.networkName ?: wanted.networkName, owner = false))
        val owner = policy.target()
        if (policy.phase() != Phase.JOINING || owner == null) {
            handle(Action.EndGroup(endWindow = !policy.windowOpen()))
            return
        }
        val gen = generation.get()
        val address = info?.groupOwnerAddress
        if (address != null) dialOwner(gen, address, owner, group.`interface`) else askOwnerAddress(gen, owner, group.`interface`, 1)
    }

    /** A client may learn the owner's address a moment after the group formed. */
    private fun askOwnerAddress(gen: Long, owner: WifiDirectProtocol.Ad, groupInterface: String?, attempt: Int) {
        val ch = channel
        val p2p = manager
        if (gen != generation.get() || ch == null || p2p == null) return
        if (attempt > OWNER_ADDRESS_TRIES) {
            handle(policy.onJoinFailed())
            return
        }
        runCatching {
            p2p.requestConnectionInfo(ch) { info ->
                if (gen != generation.get() || channel !== ch) return@requestConnectionInfo
                val address = info?.groupOwnerAddress
                if (info?.groupFormed == true && address != null) {
                    dialOwner(gen, address, owner, groupInterface)
                } else {
                    handler?.postDelayed({ askOwnerAddress(gen, owner, groupInterface, attempt + 1) }, OWNER_ADDRESS_POLL_MS)
                }
            }
        }.onFailure { handle(policy.onJoinFailed()) }
    }

    private fun dialOwner(gen: Long, address: InetAddress, owner: WifiDirectProtocol.Ad, groupInterface: String?) {
        val own = policy.session()
        if (own == null) {
            handle(policy.onJoinFailed())
            return
        }
        val preamble = WifiDirectProtocol.encodePreamble(own.nonce, owner.nonce)
        thread(name = "pathweft-p2p-dial", isDaemon = true) {
            val socket = dial(gen, address, owner.session.port, groupInterface, preamble)
            if (!post { onDialled(gen, socket) }) socket?.let { runCatching { it.close() } }
        }
    }

    /** Up to [DIAL_TRIES] dials clamped to [DIAL_BUDGET_MS]; the socket must run on the group's interface. */
    private fun dial(gen: Long, address: InetAddress, port: Int, groupInterface: String?, preamble: ByteArray): Socket? {
        val deadlineNs = System.nanoTime() + DIAL_BUDGET_MS * 1_000_000L
        repeat(DIAL_TRIES) { attempt ->
            if (gen != generation.get()) return null
            if (attempt > 0) {
                val sleepMs = minOf(DIAL_GAP_MS, (deadlineNs - System.nanoTime()) / 1_000_000L)
                if (sleepMs <= 0L) return null
                runCatching { Thread.sleep(sleepMs) }
            }
            val remainingMs = (deadlineNs - System.nanoTime()) / 1_000_000L
            if (gen != generation.get() || remainingMs <= 0L) return null
            val socket = Socket()
            val tracked = synchronized(pendingLock) {
                if (gen == generation.get()) {
                    pendingDialSocket = socket
                    true
                } else {
                    false
                }
            }
            if (!tracked) {
                runCatching { socket.close() }
                return null
            }
            try {
                socket.connect(
                    InetSocketAddress(address, port),
                    minOf(CONNECT_TIMEOUT_MS.toLong(), remainingMs).toInt(),
                )
                val local = runCatching { NetworkInterface.getByInetAddress(socket.localAddress)?.name }.getOrNull()
                if (!onGroupInterface(local, groupInterface)) {
                    synchronized(pendingLock) { if (pendingDialSocket === socket) pendingDialSocket = null }
                    runCatching { socket.close() }
                    return null
                }
                socket.tcpNoDelay = true
                socket.getOutputStream().apply {
                    write(preamble)
                    flush()
                }
                if (gen != generation.get()) {
                    synchronized(pendingLock) { if (pendingDialSocket === socket) pendingDialSocket = null }
                    runCatching { socket.close() }
                    return null
                }
                return socket
            } catch (_: Exception) {
                synchronized(pendingLock) { if (pendingDialSocket === socket) pendingDialSocket = null }
                runCatching { socket.close() }
            }
        }
        return null
    }

    private fun onDialled(gen: Long, socket: Socket?) {
        if (socket != null) synchronized(pendingLock) { if (pendingDialSocket === socket) pendingDialSocket = null }
        if (socket == null) {
            if (gen == generation.get()) handle(policy.onJoinFailed())
            return
        }
        val path = adapterPath
        if (gen != generation.get() || path.isNullOrBlank()) {
            runCatching { socket.close() }
            return
        }
        val pendingToken = "p2p:out:$gen:${System.nanoTime()}"
        if (!budget.tryReserve(pendingToken, DirectWifiBudget.Kind.DIRECT)) {
            runCatching { socket.close() }
            handle(policy.onJoinFailed())
            return
        }
        val slot = policy.admitOwner(readSelf())
        if (slot == null) {
            budget.release(pendingToken)
            runCatching { socket.close() }
            handle(policy.onJoinFailed())
            return
        }
        val budgetToken = "p2p:slot:$slot"
        if (!budget.promote(pendingToken, budgetToken, DirectWifiBudget.Kind.DIRECT)) {
            budget.release(pendingToken)
            runCatching { socket.close() }
            handle(policy.onLinkClosed(slot, null))
            return
        }
        if (!startBridge(gen, socket, slot, "initiator", path)) {
            budget.release(budgetToken)
            handle(policy.onLinkClosed(slot, null))
        }
    }

    // Links.

    private fun startBridge(gen: Long, socket: Socket, slot: String, role: String, path: String): Boolean {
        val made = AtomicReference<BleRawPipeBridge?>(null)
        return try {
            socket.tcpNoDelay = true
            socket.soTimeout = 0
            val bridge = BleRawPipeBridge(
                radioInput = socket.getInputStream(),
                radioOutput = socket.getOutputStream(),
                radio = socket,
                connectLocal = { connectLocalSocketPipe(path) },
                slot = slot,
                role = role,
                expectedPeer = null,
                event = {},
                closed = { alsoOn ->
                    val closing = made.get()
                    post { onBridgeClosed(gen, slot, closing, alsoOn) }
                },
                kind = "direct_wifi",
                transport = "wifi_direct",
            )
            made.set(bridge)
            bridges[slot] = bridge
            bridge.start()
            TestingTelemetry.recordP2pOk() // testing telemetry (D-118)
            true
        } catch (_: Exception) {
            TestingTelemetry.recordP2pFail("p2p_bridge_failed") // testing telemetry (D-118)
            made.get()?.let { if (bridges[slot] === it) bridges.remove(slot) }
            runCatching { socket.close() }
            false
        }
    }

    @TargetApi(33)
    private fun onBridgeClosed(gen: Long, slot: String, bridge: BleRawPipeBridge?, alsoOn: String?) {
        if (gen != generation.get() || bridge == null || bridges[slot] !== bridge) return
        bridges.remove(slot)
        budget.release("p2p:slot:$slot")
        handle(policy.onLinkClosed(slot, alsoOn))
        if (policy.phase() == Phase.OWNER) syncAd(readSelf())
    }

    private fun closeLinks() {
        val open = bridges.values.toList()
        bridges.clear()
        budget.releaseAll(DirectWifiBudget.Kind.DIRECT)
        val (pendingToClose, dialToClose) = synchronized(pendingLock) {
            pendingSockets.keys.toList().also { pendingSockets.clear() } to
                pendingDialSocket.also { pendingDialSocket = null }
        }
        for (sock in pendingToClose) runCatching { sock.close() }
        dialToClose?.let { runCatching { it.close() } }
        for (bridge in open) runCatching { bridge.close() }
        server?.let { runCatching { it.close() } }
        server = null
    }

    // The group as Android sees it.

    @TargetApi(33)
    private fun onBroadcast(intent: Intent) {
        when (intent.action) {
            WifiP2pManager.WIFI_P2P_STATE_CHANGED_ACTION -> onP2pState(
                intent.getIntExtra(WifiP2pManager.EXTRA_WIFI_STATE, -1) == WifiP2pManager.WIFI_P2P_STATE_ENABLED,
            )
            WifiP2pManager.WIFI_P2P_CONNECTION_CHANGED_ACTION -> onConnectionChanged(
                intent.getParcelableExtra(WifiP2pManager.EXTRA_WIFI_P2P_INFO, WifiP2pInfo::class.java),
                intent.getParcelableExtra(WifiP2pManager.EXTRA_WIFI_P2P_GROUP, WifiP2pGroup::class.java),
            )
            Intent.ACTION_USER_PRESENT -> openWindow(forced = true)
        }
    }

    /**
     * Wi-Fi P2P went from on to off (Wi-Fi switched off): the window and any group are over. The first, sticky report
     * after registering only sets the state: some Android versions report "off" until an app opens a channel.
     */
    @TargetApi(33)
    private fun onP2pState(on: Boolean) {
        val before = p2pEnabled
        p2pEnabled = on
        setP2pOff(before == true && !on)
        if (before == true && !on && (channel != null || policy.phase() != Phase.IDLE)) stopSession()
        if (on && before == false && enabled) probeGroupState(openAfter = null)
    }

    private fun classifyCurrent(group: WifiP2pGroup): GroupMatch {
        val wanted = request
        return classifyGroup(
            groupName = group.networkName,
            isOwner = group.isGroupOwner,
            wantedName = wanted?.networkName,
            wantedOwner = wanted?.owner,
            confirmed = confirmedGroups.map { it.name to it.owner },
            pendingOwnerCreates = lifecycle.pendingOwnerCreates,
            storedOwnedName = storedOwnedGroupName(),
        )
    }

    private fun hasCleanupWork(): Boolean =
        confirmedGroups.isNotEmpty() ||
            lifecycle.pendingOwnerCreates.isNotEmpty() ||
            lifecycle.pendingRemovals.isNotEmpty() ||
            storedOwnedGroupName() != null

    private fun addConfirmedGroup(key: GroupKey) {
        if (confirmedGroups.contains(key)) return
        while (confirmedGroups.size >= MAX_STALE_NAMES) {
            val oldest = confirmedGroups.firstOrNull() ?: break
            confirmedGroups.remove(oldest)
        }
        confirmedGroups.add(key)
    }

    private fun addPendingOwnerCreate(name: String) {
        lifecycle.addPendingOwnerCreate(name, MAX_STALE_NAMES)
    }

    private fun scheduleReconcile() {
        when (lifecycle.onReconcileRequested(hasPermission() && wifiOn())) {
            DirectRadioLifecycle.ReconcileOutcome.SCHEDULED -> {
                handler?.removeCallbacks(reconcileTask)
                handler?.postDelayed(reconcileTask, RECONCILE_AFTER_LOSS_MS)
            }
            DirectRadioLifecycle.ReconcileOutcome.ALREADY_SCHEDULED -> {}
            DirectRadioLifecycle.ReconcileOutcome.ABANDONED -> abandonPendingCleanup()
        }
    }

    @TargetApi(33)
    private fun onForeignGroupDetected() {
        cancelAwareReleaseWait()
        setBlocked(true)
        if (request != null) invalidateLostRequest()
        if (policy.phase() != Phase.IDLE) {
            handler?.removeCallbacks(tickTask)
            ticking = false
            tickingSlow = false
            policy.stop()
            endDiscovery(closeChannel = true)
        } else {
            closeChannelWhenIdle()
        }
    }

    @TargetApi(33)
    @SuppressLint("MissingPermission")
    private fun probeGroupState(openAfter: Boolean?) {
        if (!enabled && (lifecycle.cleanup.exhausted || !hasCleanupWork())) {
            abandonPendingCleanup()
            return
        }
        if (enabled && adapterPath.isNullOrBlank()) {
            closeChannelWhenIdle()
            return
        }
        if (!hasPermission()) {
            pendingProbeOpen = null
            abandonPendingCleanup()
            return
        }
        if (!wifiOn() || p2pOff) {
            pendingProbeOpen = null
            abandonPendingCleanup()
            return
        }
        if (enabled && openAfter != null) {
            pendingProbeOpen = (pendingProbeOpen == true) || openAfter
        } else if (!enabled) {
            pendingProbeOpen = null
        }
        val p2p = manager ?: run {
            pendingProbeOpen = null
            finishFailedProbe()
            return
        }
        val ch = ensureChannel() ?: run {
            if (enabled) setChannelError("Wi-Fi Direct could not start.")
            pendingProbeOpen = null
            finishFailedProbe()
            return
        }
        if (enabled) setChannelError(null)
        val pGen = lifecycle.beginProbe() ?: return
        scheduleProbeTimeout(pGen)
        val requested = runCatching {
            p2p.requestGroupInfo(ch) { current ->
                val currentProbe = lifecycle.completeProbe(pGen)
                if (currentProbe) cancelProbeTimeout()
                if (channel !== ch ||
                    !currentProbe ||
                    (!enabled && (lifecycle.cleanup.exhausted || !hasCleanupWork()))
                ) {
                    closeChannelWhenIdle()
                    return@requestGroupInfo
                }
                val openWanted = if (enabled) pendingProbeOpen else null
                pendingProbeOpen = null
                if (current == null) {
                    setBlocked(false)
                    groupStateKnown = true
                    confirmedGroups.clear()
                    lifecycle.pendingOwnerCreates.clear()
                    if (request != null && request?.formed == true) {
                        invalidateLostRequest()
                    }
                    if (request == null && lifecycle.pendingRemovals.isEmpty()) {
                        forgetOwnedGroupName()
                    }
                    if (confirmedGroups.isEmpty() &&
                        lifecycle.pendingOwnerCreates.isEmpty() &&
                        lifecycle.pendingRemovals.isEmpty() &&
                        !lifecycle.cleanup.scheduled
                    ) {
                        lifecycle.cleanup.onCleanupComplete()
                        cancelGiveUp()
                    }
                    if (enabled && openWanted != null && policy.phase() == Phase.IDLE) {
                        openWindow(forced = openWanted)
                    } else {
                        closeChannelWhenIdle()
                    }
                    return@requestGroupInfo
                }
                when (classifyCurrent(current)) {
                    GroupMatch.STALE_OURS -> {
                        setBlocked(false)
                        groupStateKnown = true
                        if (enabled && openWanted != null) {
                            pendingPostRemoveOpen = (pendingPostRemoveOpen == true) || openWanted
                        }
                        removeStaleGroup(current.networkName!!, current.isGroupOwner)
                    }
                    GroupMatch.FOREIGN, GroupMatch.ROLE_MISMATCH_WANTED -> {
                        groupStateKnown = true
                        confirmedGroups.clear()
                        lifecycle.pendingOwnerCreates.clear()
                        forgetOwnedGroupName()
                        if (lifecycle.pendingRemovals.isEmpty() && !lifecycle.cleanup.scheduled) {
                            lifecycle.cleanup.onCleanupComplete()
                            cancelGiveUp()
                        }
                        if (!enabled) {
                            setBlocked(true)
                            closeChannelWhenIdle()
                        } else {
                            onForeignGroupDetected()
                        }
                    }
                    GroupMatch.MATCHES_WANTED -> {
                        setBlocked(false)
                        groupStateKnown = true
                    }
                }
            }
        }.isSuccess
        if (!requested) {
            invalidateProbeAndTimeout()
            pendingProbeOpen = null
            if (enabled) setChannelError("Wi-Fi Direct could not start.")
            finishFailedProbe()
        }
    }

    /**
     * Our active request vanished or was superseded by another app's group: drop local links and policy
     * without ever issuing `removeGroup()` against the current foreign group.
     */
    @TargetApi(33)
    private fun invalidateLostRequest() {
        val had = request ?: return
        request = null
        generation.incrementAndGet()
        closeLinks()
        confirmedGroups.remove(GroupKey(had.networkName, had.owner))
        if (had.owner) {
            lifecycle.pendingOwnerCreates.remove(had.networkName)
            if (storedOwnedGroupName() == had.networkName) forgetOwnedGroupName()
        }
        val action = when {
            had.formed -> policy.onGroupGone()
            had.owner -> policy.onCreateFailed()
            else -> policy.onJoinFailed()
        }
        handle(action)
    }

    @SuppressLint("MissingPermission")
    @TargetApi(33)
    private fun onConnectionChanged(info: WifiP2pInfo?, group: WifiP2pGroup?) {
        val wanted = request
        if (info?.groupFormed != true) {
            setBlocked(false)
            groupStateKnown = true
            if (wanted != null && wanted.formed) handle(policy.onGroupGone())
            if (request == null && lifecycle.pendingOwnerCreates.isEmpty() && lifecycle.pendingRemovals.isEmpty()) {
                confirmedGroups.clear()
                forgetOwnedGroupName()
            }
            if (!enabled ||
                (policy.phase() == Phase.IDLE && !lifecycle.probeInFlight && !lifecycle.awareYield.waitingForRelease)
            ) {
                closeChannelWhenIdle()
            }
            return
        }
        if (group == null) {
            // Android did not send the group along: ask for it using our current channel.
            val ch = channel
            if (ch == null) {
                groupStateKnown = false
                onForeignGroupDetected()
                return
            }
            if (!hasPermission()) {
                stopSession()
                closeChannelWhenIdle()
                return
            }
            val requested = runCatching {
                manager?.requestGroupInfo(ch) { found ->
                    if (channel !== ch) return@requestGroupInfo
                    if (found != null) {
                        onConnectionChanged(info, found)
                    } else {
                        groupStateKnown = false
                        onForeignGroupDetected()
                    }
                }
            }.isSuccess
            if (!requested) {
                groupStateKnown = false
                onForeignGroupDetected()
            }
            return
        }
        groupStateKnown = true
        when (classifyCurrent(group)) {
            GroupMatch.MATCHES_WANTED -> {
                setBlocked(false)
                if (wanted != null && !wanted.formed) {
                    if (wanted.owner) ownerFormed(group, wanted) else clientFormed(group, info, wanted)
                }
            }
            GroupMatch.ROLE_MISMATCH_WANTED, GroupMatch.FOREIGN -> onForeignGroupDetected()
            GroupMatch.STALE_OURS -> {
                setBlocked(false)
                group.networkName?.let { name -> removeStaleGroup(name, group.isGroupOwner) }
            }
        }
    }

    /** Ends our group: closes its links and listener, then removes it (owner) or leaves it (client) after verifying identity. */
    @TargetApi(33)
    @SuppressLint("MissingPermission")
    private fun endGroup() {
        generation.incrementAndGet()
        closeLinks()
        val wanted = request ?: return
        request = null
        val ch = channel
        val p2p = manager
        if (wanted.formed) {
            val key = GroupKey(wanted.networkName, wanted.owner)
            addConfirmedGroup(key)
            lifecycle.clearPendingRemovals()
            cancelAllRemovalTimeouts()
            lifecycle.cleanup.startNewCleanup()
            cancelGiveUp()
            cancelReconcile()
            if (hasPermission() && wifiOn()) {
                scheduleGiveUp(lifecycle.cleanup.generation)
            }
            if (ch == null || p2p == null || !hasPermission()) {
                if (hasPermission() && wifiOn()) scheduleReconcile() else abandonPendingCleanup()
                return
            }
            lifecycle.pendingRemovals.add(key)
            removeVerifiedGroup(ch, key, attempt = 1, cGen = lifecycle.cleanup.generation)
        } else if (wanted.owner) {
            // Own unconfirmed createGroup: only remove later if Android actually forms it with owner role.
            addPendingOwnerCreate(wanted.networkName)
            scheduleGiveUp(lifecycle.cleanup.generation)
        } else if (ch != null && p2p != null && hasPermission()) {
            // Never record an unconfirmed client target name as removal evidence; only cancel the pending connect.
            runCatching { p2p.cancelConnect(ch, null) }
        }
    }

    @TargetApi(33)
    @SuppressLint("MissingPermission")
    private fun removeStaleGroup(name: String, isOwner: Boolean) {
        if (!lifecycle.cleanup.canStartRemoval() || !hasPermission()) {
            abandonPendingCleanup()
            return
        }
        val p2p = manager ?: run {
            finishFailedProbe()
            return
        }
        val ch = ensureChannel() ?: run {
            finishFailedProbe()
            return
        }
        val key = GroupKey(name, isOwner)
        if (key in lifecycle.pendingRemovals) return
        if (giveUpTask == null && wifiOn()) scheduleGiveUp(lifecycle.cleanup.generation)
        lifecycle.pendingRemovals.add(key)
        removeVerifiedGroup(ch, key, attempt = 1, cGen = lifecycle.cleanup.generation)
    }

    @TargetApi(33)
    @SuppressLint("MissingPermission")
    private fun removeVerifiedGroup(ch: WifiP2pManager.Channel, key: GroupKey, attempt: Int, cGen: Long) {
        if (!lifecycle.cleanup.isCurrent(cGen)) return
        val p2p = manager
        if (channel !== ch || p2p == null || !hasPermission()) {
            finishRemoval(key, succeeded = false, cGen = cGen)
            return
        }
        val infoToken = lifecycle.beginRemovalAttempt(key, cGen) ?: return
        scheduleRemovalTimeout(key, cGen, infoToken)
        val asked = runCatching {
            p2p.requestGroupInfo(ch) { current ->
                if (!lifecycle.isCurrentRemovalAttempt(key, cGen, infoToken)) {
                    closeChannelWhenIdle()
                    return@requestGroupInfo
                }
                cancelRemovalTimeout(key)
                if (channel !== ch) {
                    lifecycle.removePendingRemoval(key)
                    closeChannelWhenIdle()
                    return@requestGroupInfo
                }
                if (current == null) {
                    finishRemoval(key, succeeded = true, cGen = cGen)
                    return@requestGroupInfo
                }
                if (current.networkName != key.name || current.isGroupOwner != key.owner) {
                    // Android's active group is not the one we intended to remove (e.g. another app's group).
                    val match = classifyCurrent(current)
                    finishRemoval(key, succeeded = true, cGen = cGen)
                    if (match == GroupMatch.FOREIGN || match == GroupMatch.ROLE_MISMATCH_WANTED) {
                        groupStateKnown = true
                        if (enabled) onForeignGroupDetected() else setBlocked(true)
                    }
                    return@requestGroupInfo
                }
                val removeToken = lifecycle.beginRemovalAttempt(key, cGen) ?: run {
                    closeChannelWhenIdle()
                    return@requestGroupInfo
                }
                scheduleRemovalTimeout(key, cGen, removeToken)
                removingUntilMs = SystemClock.elapsedRealtime() + REMOVE_GRACE_MS
                val removed = runCatching {
                    p2p.removeGroup(ch, listener(
                        onSuccess = {
                            if (!lifecycle.isCurrentRemovalAttempt(key, cGen, removeToken)) {
                                closeChannelWhenIdle()
                                return@listener
                            }
                            cancelRemovalTimeout(key)
                            if (channel === ch) {
                                finishRemoval(key, succeeded = true, cGen = cGen)
                            } else {
                                lifecycle.removePendingRemoval(key)
                                closeChannelWhenIdle()
                            }
                        },
                        onFailure = {
                            if (!lifecycle.isCurrentRemovalAttempt(key, cGen, removeToken)) {
                                closeChannelWhenIdle()
                                return@listener
                            }
                            cancelRemovalTimeout(key)
                            if (channel !== ch) {
                                lifecycle.removePendingRemoval(key)
                                closeChannelWhenIdle()
                                return@listener
                            }
                            if (attempt < MAX_REMOVE_RETRIES && hasPermission() && wifiOn()) {
                                handler?.postDelayed(
                                    {
                                        if (!lifecycle.isCurrentRemovalAttempt(key, cGen, removeToken)) {
                                            closeChannelWhenIdle()
                                            return@postDelayed
                                        }
                                        if (channel === ch) {
                                            removeVerifiedGroup(ch, key, attempt + 1, cGen)
                                        } else {
                                            lifecycle.removePendingRemoval(key)
                                            closeChannelWhenIdle()
                                        }
                                    },
                                    REMOVE_RETRY_MS,
                                )
                            } else {
                                finishRemoval(key, succeeded = false, cGen = cGen)
                            }
                        },
                    ))
                }.isSuccess
                if (!removed) {
                    cancelRemovalTimeout(key)
                    finishRemoval(key, succeeded = false, cGen = cGen)
                }
            }
        }.isSuccess
        if (!asked) {
            cancelRemovalTimeout(key)
            finishRemoval(key, succeeded = false, cGen = cGen)
        }
    }

    @TargetApi(33)
    private fun finishRemoval(key: GroupKey, succeeded: Boolean, cGen: Long) {
        if (!lifecycle.cleanup.isCurrent(cGen)) return
        cancelRemovalTimeout(key)
        lifecycle.removePendingRemoval(key)
        if (succeeded) {
            confirmedGroups.remove(key)
            if (key.owner) {
                lifecycle.pendingOwnerCreates.remove(key.name)
                if (storedOwnedGroupName() == key.name) forgetOwnedGroupName()
            }
            if (confirmedGroups.isEmpty() &&
                lifecycle.pendingOwnerCreates.isEmpty() &&
                lifecycle.pendingRemovals.isEmpty() &&
                !lifecycle.cleanup.scheduled
            ) {
                lifecycle.cleanup.onCleanupComplete()
                cancelGiveUp()
            }
        } else if (hasPermission() && wifiOn()) {
            scheduleReconcile()
        } else {
            abandonPendingCleanup()
        }
        closeChannelWhenIdle()
        val reopen = pendingPostRemoveOpen
        if (reopen != null) {
            pendingPostRemoveOpen = null
            if (succeeded &&
                enabled &&
                request == null &&
                confirmedGroups.isEmpty() &&
                lifecycle.pendingOwnerCreates.isEmpty() &&
                lifecycle.pendingRemovals.isEmpty()
            ) {
                openWindow(forced = reopen)
            }
        }
    }

    /** The name of the owner group we asked for, kept on disk so a group left behind by a crash is still known as ours. */
    private fun rememberOwnedGroupName(name: String) {
        runCatching { preferences.edit().putString(KEY_GROUP, name).apply() }
    }

    private fun forgetOwnedGroupName() {
        runCatching { preferences.edit().remove(KEY_GROUP).apply() }
    }

    private fun storedOwnedGroupName(): String? = runCatching { preferences.getString(KEY_GROUP, null) }.getOrNull()

    private fun listener(
        onSuccess: () -> Unit = {},
        onFailure: (Int) -> Unit = {},
    ) = object : WifiP2pManager.ActionListener {
        override fun onSuccess() = onSuccess()
        override fun onFailure(reason: Int) {
            TestingTelemetry.recordWifiError("p2p_$reason") // testing telemetry (D-118)
            onFailure(reason)
        }
    }

    internal enum class GroupMatch { MATCHES_WANTED, ROLE_MISMATCH_WANTED, STALE_OURS, FOREIGN }

    /**
     * Tracks this transport's async-acknowledged lease on pausing idle Wi-Fi Aware (`aware_nmi0`) so a single-slot
     * Wi-Fi chip can run Wi-Fi Direct windows and groups, then resumes Wi-Fi Aware once Wi-Fi Direct returns to idle.
     */
    internal class AwareYieldState {
        enum class Phase { IDLE, PAUSING, SETTLING, READY }
        enum class AcquireOutcome { READY_NOW, WAIT_FOR_RELEASE, BUSY }

        var phase: Phase = Phase.IDLE
            private set
        val holding: Boolean get() = phase != Phase.IDLE
        val waitingForRelease: Boolean get() = phase == Phase.PAUSING || phase == Phase.SETTLING
        var waitGeneration: Long = 0L
            private set

        fun beginAcquire(): Long? {
            if (holding) return null
            phase = Phase.PAUSING
            waitGeneration += 1L
            return waitGeneration
        }

        fun onPauseAcknowledged(gen: Long, result: WifiAwareTransport.PauseResult): AcquireOutcome? {
            if (phase != Phase.PAUSING || gen != waitGeneration) return null
            return when (result) {
                WifiAwareTransport.PauseResult.BUSY -> {
                    phase = Phase.IDLE
                    waitGeneration += 1L
                    AcquireOutcome.BUSY
                }
                WifiAwareTransport.PauseResult.ALREADY_FREE -> {
                    phase = Phase.READY
                    AcquireOutcome.READY_NOW
                }
                WifiAwareTransport.PauseResult.PAUSED_WAIT -> {
                    phase = Phase.SETTLING
                    AcquireOutcome.WAIT_FOR_RELEASE
                }
            }
        }

        fun finishReleaseWait(gen: Long): Boolean {
            if (phase != Phase.SETTLING || gen != waitGeneration) return false
            phase = Phase.READY
            return true
        }

        fun cancelReleaseWait() {
            if (phase == Phase.PAUSING || phase == Phase.SETTLING) {
                phase = Phase.READY
                waitGeneration += 1L
            }
        }

        fun releaseIfHeld(resumeAware: () -> Unit): Boolean {
            if (phase == Phase.IDLE) return false
            phase = Phase.IDLE
            waitGeneration += 1L
            resumeAware()
            return true
        }
    }

    /** Single source of truth for P2P cleanup, probe, reconciliation, and Wi-Fi Aware pause coordination. */
    internal class DirectRadioLifecycle(maxReconcileAttempts: Int = MAX_RECONCILE_AFTER_LOSS) {
        data class ChannelLostAction(val armGiveUp: Boolean, val reconcile: Boolean, val abandon: Boolean)
        enum class ReconcileOutcome { SCHEDULED, ALREADY_SCHEDULED, ABANDONED }

        val cleanup = CleanupReconciler(maxReconcileAttempts)
        val awareYield = AwareYieldState()
        var probeInFlight: Boolean = false
            private set
        var probeGeneration: Long = 0L
            private set
        val pendingOwnerCreates = ArrayDeque<String>()
        val pendingRemovals = HashSet<GroupKey>()
        private var nextRemovalToken = 0L
        private val removalTokens = HashMap<GroupKey, Long>()

        fun beginRemovalAttempt(key: GroupKey, cGen: Long): Long? {
            if (!cleanup.isCurrent(cGen)) return null
            pendingRemovals.add(key)
            nextRemovalToken += 1L
            removalTokens[key] = nextRemovalToken
            return nextRemovalToken
        }

        fun isCurrentRemovalAttempt(key: GroupKey, cGen: Long, token: Long): Boolean =
            cleanup.isCurrent(cGen) && removalTokens[key] == token

        fun removePendingRemoval(key: GroupKey) {
            pendingRemovals.remove(key)
            removalTokens.remove(key)
        }

        fun clearPendingRemovals() {
            pendingRemovals.clear()
            removalTokens.clear()
        }

        fun onRemovalCallbackTimeout(key: GroupKey, cGen: Long, token: Long): Boolean {
            if (!isCurrentRemovalAttempt(key, cGen, token)) return false
            removePendingRemoval(key)
            return true
        }

        fun beginProbe(): Long? {
            if (probeInFlight) return null
            probeInFlight = true
            return probeGeneration
        }

        fun completeProbe(pGen: Long): Boolean {
            if (pGen != probeGeneration) return false
            probeInFlight = false
            return true
        }

        fun invalidateProbe() {
            probeInFlight = false
            probeGeneration += 1L
        }

        fun onProbeTimeout(pGen: Long): Boolean {
            if (!probeInFlight || pGen != probeGeneration) return false
            invalidateProbe()
            return true
        }

        fun addPendingOwnerCreate(name: String, maxNames: Int = MAX_STALE_NAMES) {
            if (name in pendingOwnerCreates) return
            while (pendingOwnerCreates.size >= maxNames) pendingOwnerCreates.removeFirst()
            pendingOwnerCreates.addLast(name)
        }

        fun abandonPendingCleanup() {
            cleanup.onScheduledRun()
            invalidateProbe()
            pendingOwnerCreates.clear()
            clearPendingRemovals()
        }

        fun onGiveUp(cGen: Long): Boolean {
            if (!cleanup.tryGiveUp(cGen)) return false
            abandonPendingCleanup()
            return true
        }

        fun onChannelLost(
            formerOwnerCreate: String?,
            hasOtherCleanupWork: Boolean,
            canReconcile: Boolean,
        ): ChannelLostAction {
            invalidateProbe()
            awareYield.cancelReleaseWait()
            clearPendingRemovals()
            if (formerOwnerCreate != null) addPendingOwnerCreate(formerOwnerCreate)
            if (!canReconcile || cleanup.exhausted) {
                abandonPendingCleanup()
                return ChannelLostAction(armGiveUp = false, reconcile = false, abandon = true)
            }
            if (hasOtherCleanupWork || pendingOwnerCreates.isNotEmpty()) {
                return ChannelLostAction(armGiveUp = pendingOwnerCreates.isNotEmpty(), reconcile = true, abandon = false)
            }
            return ChannelLostAction(armGiveUp = false, reconcile = false, abandon = false)
        }

        fun onReconcileRequested(canReconcile: Boolean): ReconcileOutcome {
            if (!canReconcile) {
                abandonPendingCleanup()
                return ReconcileOutcome.ABANDONED
            }
            if (!cleanup.trySchedule()) {
                if (cleanup.exhausted) {
                    abandonPendingCleanup()
                    return ReconcileOutcome.ABANDONED
                }
                return ReconcileOutcome.ALREADY_SCHEDULED
            }
            return ReconcileOutcome.SCHEDULED
        }

        fun canCloseIdleChannel(hasRequest: Boolean, phaseIsIdle: Boolean): Boolean =
            !hasRequest &&
                pendingOwnerCreates.isEmpty() &&
                pendingRemovals.isEmpty() &&
                !probeInFlight &&
                !awareYield.waitingForRelease &&
                phaseIsIdle

        fun tryReleaseAwareIfIdle(hasRequest: Boolean, phaseIsIdle: Boolean, resumeAware: () -> Unit): Boolean {
            if (!canCloseIdleChannel(hasRequest, phaseIsIdle) || cleanup.scheduled) return false
            return awareYield.releaseIfHeld(resumeAware)
        }

        fun hasActiveDisabledCleanup(hasConfirmedGroups: Boolean): Boolean =
            pendingOwnerCreates.isNotEmpty() ||
                pendingRemovals.isNotEmpty() ||
                cleanup.scheduled ||
                (hasConfirmedGroups && !cleanup.exhausted)
    }

    internal class CleanupReconciler(private val maxAttempts: Int = MAX_RECONCILE_AFTER_LOSS) {
        var generation: Long = 0L
            private set
        var attempts: Int = 0
            private set
        var scheduled: Boolean = false
            private set
        var exhausted: Boolean = false
            private set

        fun startNewSession() {
            generation += 1L
            attempts = 0
            scheduled = false
            exhausted = false
        }

        fun startNewCleanup() {
            generation += 1L
            attempts = 0
            scheduled = false
            exhausted = false
        }

        fun onCleanupComplete() {
            attempts = 0
            exhausted = false
        }

        fun trySchedule(): Boolean {
            if (exhausted || scheduled) return false
            if (attempts >= maxAttempts) {
                exhausted = true
                return false
            }
            scheduled = true
            attempts += 1
            return true
        }

        fun onScheduledRun() {
            scheduled = false
        }

        fun canStartRemoval(): Boolean = !exhausted

        fun tryGiveUp(gen: Long): Boolean {
            if (gen != generation) return false
            giveUp()
            return true
        }

        fun giveUp() {
            generation += 1L
            exhausted = true
            scheduled = false
        }

        fun isCurrent(gen: Long): Boolean = gen == generation
    }

    companion object {
        private const val PREFERENCES = "wifi_direct"
        private const val KEY_GROUP = "group"
        private const val AWARE_RELEASE_DELAY_MS = 600L
        private const val TICK_MS = 1_000L
        private const val SLOW_TICK_MS = 5_000L
        private const val REDISCOVER_MS = 5_000L
        private const val REQUEST_RETRY_MS = 2_000L
        private const val ADDRESS_WAIT_MS = 5_000L
        private const val ADDRESS_POLL_MS = 200L
        private const val OWNER_ADDRESS_TRIES = 10
        private const val OWNER_ADDRESS_POLL_MS = 1_000L
        private const val LISTEN_BACKLOG = 4
        private const val MAX_PENDING_PREAMBLES = 2
        private const val PREAMBLE_TIMEOUT_MS = 5_000
        private const val CONNECT_TIMEOUT_MS = 10_000
        private const val DIAL_TRIES = 3
        private const val DIAL_GAP_MS = 2_000L
        private const val DIAL_BUDGET_MS = 20_000L
        private const val MAX_STALE_NAMES = 4
        private const val STALE_GIVE_UP_MS = 30_000L
        private const val REMOVE_GRACE_MS = 2_000L
        private const val REMOVE_RETRY_MS = 1_000L
        private const val MAX_REMOVE_RETRIES = 3
        private const val RECONCILE_AFTER_LOSS_MS = 2_000L
        private const val MAX_RECONCILE_AFTER_LOSS = 3
        private const val PROBE_TIMEOUT_MS = 10_000L
        private const val REMOVAL_CALLBACK_TIMEOUT_MS = 10_000L
        private val ADVERTISING = setOf(Phase.LOOKING, Phase.LISTED, Phase.CREATING, Phase.OWNER)

        internal fun classifyGroup(
            groupName: String?,
            isOwner: Boolean,
            wantedName: String?,
            wantedOwner: Boolean?,
            confirmed: Collection<Pair<String, Boolean>>,
            pendingOwnerCreates: Collection<String>,
            storedOwnedName: String?,
        ): GroupMatch {
            if (groupName == null) return GroupMatch.FOREIGN
            if (wantedName != null && wantedOwner != null && groupName == wantedName) {
                return if (isOwner == wantedOwner) GroupMatch.MATCHES_WANTED else GroupMatch.ROLE_MISMATCH_WANTED
            }
            if (confirmed.any { it.first == groupName && it.second == isOwner }) return GroupMatch.STALE_OURS
            if (isOwner && (groupName in pendingOwnerCreates || storedOwnedName == groupName)) return GroupMatch.STALE_OURS
            return GroupMatch.FOREIGN
        }

        /** The first 21 bytes of a client's connection within one monotonic [timeoutMs] deadline; nothing more is read. */
        internal fun readPreamble(
            socket: Socket,
            timeoutMs: Int = PREAMBLE_TIMEOUT_MS,
        ): WifiDirectProtocol.Preamble? {
            return try {
                val input = socket.getInputStream()
                val bytes = ByteArray(WifiDirectProtocol.PREAMBLE_LEN)
                val deadlineNs = System.nanoTime() + timeoutMs.toLong() * 1_000_000L
                var read = 0
                while (read < bytes.size) {
                    val remainingMs = (deadlineNs - System.nanoTime()) / 1_000_000L
                    if (remainingMs <= 0L) return null
                    socket.soTimeout = remainingMs.coerceAtMost(Int.MAX_VALUE.toLong()).toInt()
                    val n = input.read(bytes, read, bytes.size - read)
                    if (n <= 0) break
                    read += n
                }
                if (read == bytes.size) WifiDirectProtocol.decodePreamble(bytes) else null
            } catch (_: Exception) {
                null
            }
        }

        /**
         * Whether a caller of the owner's listener is another member of the group: an IPv4 address in the group's
         * subnet that is neither the owner's own address nor the subnet's network or broadcast address.
         */
        internal fun isGroupPeer(remote: InetAddress?, owner: Inet4Address, prefix: Int): Boolean {
            if (remote !is Inet4Address || remote == owner) return false
            val bits = if (prefix in 8..30) prefix else 24
            val mask = (-1 shl (32 - bits))
            val r = toInt(remote)
            val o = toInt(owner)
            if ((r and mask) != (o and mask)) return false
            val host = r and mask.inv()
            return host != 0 && host != mask.inv()
        }

        /** The client's socket must leave through the group's interface: a router on 192.168.49.0/24 cannot take it. */
        internal fun onGroupInterface(local: String?, groupInterface: String?): Boolean =
            !groupInterface.isNullOrBlank() && local == groupInterface

        private fun toInt(address: Inet4Address): Int =
            address.address.fold(0) { acc, byte -> (acc shl 8) or (byte.toInt() and 0xff) }
    }
}
