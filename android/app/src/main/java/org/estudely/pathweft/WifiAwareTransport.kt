package org.estudely.pathweft

import android.annotation.SuppressLint
import android.annotation.TargetApi
import android.app.Application
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.PackageManager
import android.net.ConnectivityManager
import android.net.LinkProperties
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.net.wifi.aware.AttachCallback
import android.net.wifi.aware.DiscoverySession
import android.net.wifi.aware.DiscoverySessionCallback
import android.net.wifi.aware.PeerHandle
import android.net.wifi.aware.PublishConfig
import android.net.wifi.aware.PublishDiscoverySession
import android.net.wifi.aware.SubscribeConfig
import android.net.wifi.aware.SubscribeDiscoverySession
import android.net.wifi.aware.WifiAwareManager
import android.net.wifi.aware.WifiAwareNetworkInfo
import android.net.wifi.aware.WifiAwareNetworkSpecifier
import android.net.wifi.aware.WifiAwareSession
import android.os.Build
import android.os.Handler
import android.os.HandlerThread
import android.os.SystemClock
import org.json.JSONObject
import java.net.Inet6Address
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.NetworkInterface
import java.net.ServerSocket
import java.net.Socket
import java.security.SecureRandom
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicReference
import kotlin.concurrent.thread

/**
 * Router-free Direct Wi-Fi transport over Android Wi-Fi Aware (E-79, D-70).
 *
 * Restricted to Android 13+ (API 33+) with `NEARBY_WIFI_DEVICES` (`neverForLocation`) so Location
 * permission is never requested. Every authenticated link attaches a raw TCP socket over the
 * NAN data path to `pathweft-node`'s private `adapter_socket` via [BleRawPipeBridge] with
 * `kind = "direct_wifi"`, so Protected Links encrypts and authenticates every peer inside Rust.
 */
internal class WifiAwareTransport(
    private val app: Application,
    private val budget: DirectWifiBudget = DirectWifiBudget(),
) {
    internal enum class PauseResult { ALREADY_FREE, PAUSED_WAIT, BUSY }
    private val hasFeature: Boolean = try {
        app.packageManager.hasSystemFeature(PackageManager.FEATURE_WIFI_AWARE)
    } catch (_: Exception) {
        false
    }
    private val supported: Boolean = WifiAwarePermissions.supported(Build.VERSION.SDK_INT, hasFeature)
    private val tooOld: Boolean = WifiAwarePermissions.tooOld(Build.VERSION.SDK_INT, hasFeature)

    private val random = SecureRandom()
    private val messageIds = AtomicInteger(1)
    private val lock = Any()

    private var workerThread: HandlerThread? = null
    private var awareHandler: Handler? = null

    private var enabled = false
    private var adapterSocketPath: String? = null
    private var generation = 0L
    private var available = false
    private var missingPermission = false
    private var active = false
    private val attachGate = AwareAttachGate()
    private var lastError: String? = null
    private var hardwareMaxLinks = WifiAwarePolicy.MAX_TOTAL_LINKS
    private var attachBackoffUntilMs = 0L
    private var attachBackoffStepMs = 0L
    private var attachRetryTask: Runnable? = null
    private var initializedOnce = false

    private var localNonce: ByteArray? = null
    private var policy: WifiAwarePolicy? = null
    private var session: WifiAwareSession? = null
    private var publishSession: PublishDiscoverySession? = null
    private var subscribeSession: SubscribeDiscoverySession? = null
    private var receiverRegistered = false
    private var sweepScheduled = false

    private class CallbackHandle(
        val callback: ConnectivityManager.NetworkCallback,
        val unregistered: AtomicBoolean = AtomicBoolean(false),
    )

    private class PendingInbound(
        val attemptHex: String,
        val attemptId: ByteArray,
        val initiatorNonce: ByteArray,
        val slot: String,
        val createdAtMs: Long,
        val serverSocket: AtomicReference<ServerSocket?> = AtomicReference(null),
        val expectedPeerIpv6: AtomicReference<Inet6Address?> = AtomicReference(null),
        val awareInterfaceName: AtomicReference<String?> = AtomicReference(null),
        val peerInfoReady: CountDownLatch = CountDownLatch(1),
        var callbackHandle: CallbackHandle? = null,
        val cancelled: AtomicBoolean = AtomicBoolean(false),
    )

    private class PendingOutbound(
        val attemptHex: String,
        val attemptId: ByteArray,
        val remoteNonce: ByteArray,
        val peerHandle: PeerHandle,
        val createdAtMs: Long,
        var ackPort: Int = 0,
        var slot: String? = null,
        var networkRequested: Boolean = false,
        var callbackHandle: CallbackHandle? = null,
        val dialing: AtomicBoolean = AtomicBoolean(false),
        val socket: AtomicReference<Socket?> = AtomicReference(null),
        val cancelled: AtomicBoolean = AtomicBoolean(false),
    )

    private class ActiveBridge(
        val slot: String,
        val peerHex: String,
        val bridge: BleRawPipeBridge,
        val callbackHandle: CallbackHandle,
    )

    private class DiscoveredPeer(
        val peerHex: String,
        val remoteNonce: ByteArray,
        var peerHandle: PeerHandle,
        var lastSeenMs: Long,
        var consecutiveFailures: Int = 0,
    )

    private class InflightMessage(
        val gen: Long,
        val attemptHex: String,
        val inbound: Boolean,
        val sentAtMs: Long,
    )

    private class TeardownHandles(
        val inbounds: List<PendingInbound>,
        val outbounds: List<PendingOutbound>,
        val bridges: List<ActiveBridge>,
        val pub: PublishDiscoverySession?,
        val sub: SubscribeDiscoverySession?,
        val sess: WifiAwareSession?,
        val handler: Handler?,
        val retryTask: Runnable?,
    )

    private val pendingInbound = HashMap<String, PendingInbound>()
    private val pendingOutbound = HashMap<String, PendingOutbound>()
    private val activeBridges = HashMap<String, ActiveBridge>()
    private val discoveredPeers = LinkedHashMap<String, DiscoveredPeer>()
    private val inflightMessages = HashMap<Int, InflightMessage>()

    private val connectivity: ConnectivityManager? by lazy {
        app.getSystemService(ConnectivityManager::class.java)
    }

    private val awareManager: WifiAwareManager? by lazy {
        if (Build.VERSION.SDK_INT >= 26) app.getSystemService(WifiAwareManager::class.java) else null
    }

    private val stateReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            if (Build.VERSION.SDK_INT >= 33) onAwareStateChanged()
        }
    }

    private val sweepTask = object : Runnable {
        override fun run() {
            if (Build.VERSION.SDK_INT < 33) return
            runSweep()
            val handler: Handler?
            val keepGoing: Boolean
            synchronized(lock) {
                keepGoing = enabled && session != null && sweepScheduled
                handler = if (keepGoing) awareHandler else null
                if (!keepGoing) sweepScheduled = false
            }
            handler?.postDelayed(this, SWEEP_INTERVAL_MS)
        }
    }

    fun setEnabled(on: Boolean, adapterSocketPath: String?, force: Boolean = false) {
        if (!supported || Build.VERSION.SDK_INT < 33) return
        if (!on) {
            val unregister: Boolean
            synchronized(lock) {
                enabled = false
                this.adapterSocketPath = null
                initializedOnce = false
                attachBackoffUntilMs = 0L
                attachBackoffStepMs = 0L
                unregister = receiverRegistered
                receiverRegistered = false
            }
            if (unregister) runCatching { app.unregisterReceiver(stateReceiver) }
            teardownSession(clearError = true)
            return
        }
        val needRegister: Boolean
        val skipStart: Boolean
        val now = SystemClock.elapsedRealtime()
        synchronized(lock) {
            val samePath = enabled && this.adapterSocketPath == adapterSocketPath
            enabled = true
            this.adapterSocketPath = adapterSocketPath
            if (force) {
                attachBackoffUntilMs = 0L
                attachBackoffStepMs = 0L
            }
            needRegister = !receiverRegistered
            skipStart = attachGate.pausedForDirect || (
                !force && samePath && initializedOnce && (
                    attachGate.attaching ||
                        session != null ||
                        !available ||
                        missingPermission ||
                        now < attachBackoffUntilMs
                    )
                )
        }
        if (needRegister) registerStateReceiver()
        if (skipStart) return
        ensureStarted(force = force)
    }

    /**
     * Releases any idle Wi-Fi Aware session and fences any queued attach submission through [awareHandler],
     * invoking [onResult] strictly outside [lock] once the radio handoff is complete (or immediately with [PauseResult.BUSY]).
     */
    fun pauseForWifiDirect(onResult: (PauseResult) -> Unit) {
        if (!supported || Build.VERSION.SDK_INT < 33) {
            onResult(PauseResult.ALREADY_FREE)
            return
        }
        var handlesToClose: TeardownHandles? = null
        var oldRetry: Runnable? = null
        var handler: Handler? = null
        val result: PauseResult
        synchronized(lock) {
            val isBusy = activeBridges.isNotEmpty() ||
                pendingInbound.isNotEmpty() ||
                pendingOutbound.isNotEmpty() ||
                budget.count(DirectWifiBudget.Kind.AWARE) > 0
            val hasRadioSession = session != null || publishSession != null || subscribeSession != null
            result = attachGate.pause(isBusy, hasRadioSession)
            when (result) {
                PauseResult.BUSY -> {}
                PauseResult.PAUSED_WAIT -> {
                    handlesToClose = teardownLocked(clearError = true)
                    handler = handlesToClose?.handler ?: awareHandler
                }
                PauseResult.ALREADY_FREE -> {
                    generation += 1
                    active = false
                    lastError = null
                    oldRetry = attachRetryTask.also { attachRetryTask = null }
                    handler = awareHandler
                }
            }
        }
        if (result == PauseResult.BUSY) {
            onResult(PauseResult.BUSY)
            return
        }
        val finish = Runnable {
            handlesToClose?.let(::closeHandles)
            oldRetry?.let { handler?.removeCallbacks(it) }
            onResult(result)
        }
        if (handler == null || !handler!!.post(finish)) {
            finish.run()
        }
    }

    /** Resumes Wi-Fi Aware once Wi-Fi Direct returns to idle. */
    fun resumeFromWifiDirect() {
        if (!supported || Build.VERSION.SDK_INT < 33) return
        val shouldStart: Boolean
        synchronized(lock) {
            if (!attachGate.resume()) return
            attachBackoffUntilMs = 0L
            attachBackoffStepMs = 0L
            lastError = null
            shouldStart = enabled && !adapterSocketPath.isNullOrBlank()
        }
        if (shouldStart) ensureStarted(force = true)
    }

    fun activeLinks(): Int = synchronized(lock) { activeBridges.size }

    fun hasActiveSlot(slot: String): Boolean = synchronized(lock) { activeBridges.containsKey(slot) }

    /** Whether Wi-Fi Aware is configured, permitted and running for Direct Wi-Fi (`a=1` in Wi-Fi Direct ads). */
    fun inUse(): Boolean {
        if (!supported || Build.VERSION.SDK_INT < 33) return false
        val on = synchronized(lock) { enabled }
        return on && hasNearbyWifiPermission()
    }

    fun status(): JSONObject {
        if (!supported || Build.VERSION.SDK_INT < 33) {
            return JSONObject()
                .put("supported", false)
                .put("too_old", tooOld)
                .put("available", false)
                .put("missing_permission", false)
                .put("active", false)
                .put("links", 0)
                .put("max_links", WifiAwarePolicy.MAX_TOTAL_LINKS)
                .put("error", JSONObject.NULL)
        }
        val permitted = hasNearbyWifiPermission()
        val manager = awareManager
        val isAvail = runCatching { manager?.isAvailable == true }.getOrDefault(false)
        synchronized(lock) {
            missingPermission = enabled && !permitted
            available = isAvail
            val currentPolicy = policy
            return JSONObject()
                .put("supported", true)
                .put("too_old", tooOld)
                .put("available", available)
                .put("missing_permission", missingPermission)
                .put("active", active)
                .put("links", activeBridges.size)
                .put("max_links", currentPolicy?.maxLinks() ?: hardwareMaxLinks)
                .put("error", lastError ?: JSONObject.NULL)
        }
    }

    private fun hasNearbyWifiPermission(): Boolean =
        app.checkSelfPermission(WifiAwarePermissions.NEARBY_WIFI_DEVICES) == PackageManager.PERMISSION_GRANTED

    @TargetApi(33)
    private fun registerStateReceiver() {
        val registered = runCatching {
            app.registerReceiver(
                stateReceiver,
                IntentFilter(WifiAwareManager.ACTION_WIFI_AWARE_STATE_CHANGED),
                Context.RECEIVER_NOT_EXPORTED,
            )
            true
        }.getOrDefault(false)
        if (!registered) return
        val keep: Boolean
        synchronized(lock) {
            keep = enabled && !receiverRegistered
            if (keep) receiverRegistered = true
        }
        if (!keep) runCatching { app.unregisterReceiver(stateReceiver) }
    }

    @TargetApi(33)
    private fun onAwareStateChanged() {
        val isAvail = runCatching { awareManager?.isAvailable == true }.getOrDefault(false)
        if (!isAvail) {
            synchronized(lock) {
                available = false
                active = false
            }
            teardownSession(clearError = false)
            return
        }
        val shouldStart: Boolean
        synchronized(lock) {
            available = true
            attachBackoffUntilMs = 0L
            attachBackoffStepMs = 0L
            shouldStart = !attachGate.pausedForDirect
        }
        if (shouldStart) ensureStarted(force = true)
    }

    @TargetApi(33)
    private fun ensureStarted(force: Boolean = false) {
        val manager = awareManager ?: run {
            synchronized(lock) {
                available = false
                active = false
                lastError = "Direct Wi-Fi is unavailable on this phone."
            }
            return
        }
        val permitted = hasNearbyWifiPermission()
        if (!permitted) {
            synchronized(lock) {
                initializedOnce = true
                missingPermission = true
                active = false
            }
            teardownSession(clearError = true)
            return
        }
        val isAvail = runCatching { manager.isAvailable }.getOrDefault(false)
        val hwMax = runCatching {
            manager.characteristics?.numberOfSupportedDataPaths?.coerceIn(1, WifiAwarePolicy.MAX_TOTAL_LINKS)
        }.getOrNull() ?: WifiAwarePolicy.MAX_TOTAL_LINKS

        val now = SystemClock.elapsedRealtime()
        val gen: Long
        val attachEpoch: Long
        val handler: Handler
        val oldRetry: Runnable?
        synchronized(lock) {
            initializedOnce = true
            missingPermission = false
            available = isAvail
            hardwareMaxLinks = hwMax
            if (!enabled || attachGate.pausedForDirect || !isAvail || adapterSocketPath.isNullOrBlank()) return
            if (!force && now < attachBackoffUntilMs) return
            attachEpoch = attachGate.beginAttach(enabled = true, hasSession = session != null) ?: return
            lastError = null
            generation += 1
            gen = generation
            oldRetry = attachRetryTask.also { attachRetryTask = null }
            handler = ensureHandlerLocked()
        }
        oldRetry?.let { handler.removeCallbacks(it) }
        if (!handler.post { performAttachOnHandler(manager, handler, gen, attachEpoch) }) {
            synchronized(lock) {
                if (generation == gen && attachGate.attachEpoch == attachEpoch) {
                    attachGate.invalidateAttach()
                }
            }
        }
    }

    @TargetApi(33)
    private fun performAttachOnHandler(
        manager: WifiAwareManager,
        handler: Handler,
        gen: Long,
        attachEpoch: Long,
    ) {
        val allow = synchronized(lock) {
            generation == gen && attachGate.shouldSubmitAttach(attachEpoch, enabled = enabled, hasSession = session != null)
        }
        if (!allow) return
        val callback = object : AttachCallback() {
            override fun onAttached(session: WifiAwareSession) {
                TestingTelemetry.recordAwareOk() // testing telemetry (D-118)
                onSessionAttached(gen, session)
            }

            override fun onAttachFailed() {
                TestingTelemetry.recordAwareFail("aware_attach_failed") // testing telemetry (D-118)
                failAttachAndScheduleRetry(gen, "Could not start Direct Wi-Fi.")
            }
        }
        attachSafely(manager, callback, handler, gen)
    }

    @TargetApi(33)
    @SuppressLint("MissingPermission")
    private fun attachSafely(
        manager: WifiAwareManager,
        callback: AttachCallback,
        handler: Handler,
        gen: Long,
    ) {
        if (!hasNearbyWifiPermission()) {
            synchronized(lock) {
                if (generation == gen) {
                    attachGate.onAttachSettled()
                    missingPermission = true
                }
            }
            return
        }
        try {
            // Two-argument attach avoids IdentityChangedListener MAC/location callbacks.
            manager.attach(callback, handler)
        } catch (_: SecurityException) {
            synchronized(lock) {
                if (generation == gen) {
                    attachGate.onAttachSettled()
                    missingPermission = true
                    lastError = null
                }
            }
        } catch (_: Exception) {
            failAttachAndScheduleRetry(gen, "Could not start Direct Wi-Fi.")
        }
    }

    @TargetApi(33)
    private fun failAttachAndScheduleRetry(gen: Long, message: String) {
        val handles: TeardownHandles
        var retryTask: Runnable? = null
        var retryHandler: Handler? = null
        var retryDelay = 0L
        synchronized(lock) {
            if (generation != gen) return
            val stillUsable = enabled && !attachGate.pausedForDirect && available
            active = false
            lastError = message
            recordAttachFailureLocked()
            val delay = attachBackoffStepMs
            handles = teardownLocked(clearError = false)
            if (stillUsable && delay > 0L) {
                val retryGen = generation
                val task = Runnable { onAttachRetry(retryGen) }
                attachRetryTask = task
                retryTask = task
                retryHandler = ensureHandlerLocked()
                retryDelay = delay
            }
        }
        closeHandles(handles)
        if (retryHandler != null && retryTask != null && retryDelay > 0L) {
            val shouldPost = synchronized(lock) {
                attachRetryTask === retryTask && enabled && !attachGate.pausedForDirect
            }
            if (shouldPost) retryHandler!!.postDelayed(retryTask!!, retryDelay)
        }
    }

    @TargetApi(33)
    private fun onAttachRetry(retryGen: Long) {
        var repostDelay = 0L
        var repostTask: Runnable? = null
        var repostHandler: Handler? = null
        var shouldStart = false
        synchronized(lock) {
            if (generation != retryGen) return
            attachRetryTask = null
            if (!enabled ||
                attachGate.pausedForDirect ||
                !available ||
                attachGate.attaching ||
                session != null ||
                adapterSocketPath.isNullOrBlank()
            ) {
                return
            }
            val remaining = attachBackoffUntilMs - SystemClock.elapsedRealtime()
            if (remaining > 0L) {
                val task = Runnable { onAttachRetry(retryGen) }
                attachRetryTask = task
                repostTask = task
                repostDelay = remaining
                repostHandler = ensureHandlerLocked()
            } else {
                shouldStart = true
            }
        }
        if (repostTask != null && repostHandler != null && repostDelay > 0L) {
            val stillCurrent = synchronized(lock) {
                attachRetryTask === repostTask && enabled && !attachGate.pausedForDirect
            }
            if (stillCurrent) repostHandler!!.postDelayed(repostTask!!, repostDelay)
            return
        }
        if (shouldStart) ensureStarted(force = false)
    }

    private fun recordAttachFailureLocked() {
        val next = if (attachBackoffStepMs == 0L) {
            INITIAL_ATTACH_BACKOFF_MS
        } else {
            minOf(attachBackoffStepMs * 2, MAX_ATTACH_BACKOFF_MS)
        }
        attachBackoffStepMs = next
        attachBackoffUntilMs = SystemClock.elapsedRealtime() + next
    }

    private fun ensureHandlerLocked(): Handler {
        awareHandler?.let { return it }
        val thread = HandlerThread("pathweft-wifi-aware").apply {
            isDaemon = true
            start()
        }
        workerThread = thread
        return Handler(thread.looper).also { awareHandler = it }
    }

    @TargetApi(33)
    private fun onSessionAttached(gen: Long, attachedSession: WifiAwareSession) {
        if (!hasNearbyWifiPermission()) {
            runCatching { attachedSession.close() }
            teardownSession(clearError = true)
            return
        }
        val nonce = ByteArray(WifiAwareProtocol.NONCE_LEN).also { random.nextBytes(it) }
        var handler: Handler? = null
        synchronized(lock) {
            if (enabled && !attachGate.pausedForDirect && generation == gen) {
                attachGate.onAttachSettled()
                session = attachedSession
                localNonce = nonce
                policy = WifiAwarePolicy(nonce, hardwareMaxLinks)
                handler = ensureHandlerLocked()
                if (!sweepScheduled) {
                    sweepScheduled = true
                    handler!!.postDelayed(sweepTask, SWEEP_INTERVAL_MS)
                }
            }
        }
        val activeHandler = handler
        if (activeHandler == null) {
            runCatching { attachedSession.close() }
            return
        }

        val publishConfig = PublishConfig.Builder()
            .setServiceName(WifiAwareProtocol.SERVICE_NAME)
            .setPublishType(PublishConfig.PUBLISH_TYPE_UNSOLICITED)
            .setServiceSpecificInfo(WifiAwareProtocol.encodeSsi(nonce))
            .build()
        val subscribeConfig = SubscribeConfig.Builder()
            .setServiceName(WifiAwareProtocol.SERVICE_NAME)
            .setSubscribeType(SubscribeConfig.SUBSCRIBE_TYPE_PASSIVE)
            .build()

        publishSafely(attachedSession, publishConfig, gen, activeHandler)
        subscribeSafely(attachedSession, subscribeConfig, gen, activeHandler)
    }

    @TargetApi(33)
    @SuppressLint("MissingPermission")
    private fun publishSafely(
        awareSession: WifiAwareSession,
        config: PublishConfig,
        gen: Long,
        handler: Handler,
    ) {
        if (!hasNearbyWifiPermission()) return
        val callback = object : DiscoverySessionCallback() {
            override fun onPublishStarted(session: PublishDiscoverySession) {
                val closeStale: Boolean
                synchronized(lock) {
                    closeStale = !enabled || attachGate.pausedForDirect || generation != gen
                    if (!closeStale) {
                        publishSession = session
                        active = true
                        lastError = null
                        attachBackoffUntilMs = 0L
                        attachBackoffStepMs = 0L
                    }
                }
                if (closeStale) runCatching { session.close() }
            }

            override fun onSessionConfigFailed() {
                onDiscoveryFailed(gen, "Direct Wi-Fi advertising could not start.")
            }

            override fun onSessionTerminated() {
                onDiscoveryTerminated(gen, isPublish = true)
            }

            override fun onMessageReceived(peerHandle: PeerHandle, message: ByteArray) {
                onPublisherMessage(gen, peerHandle, message)
            }

            override fun onMessageSendSucceeded(messageId: Int) {
                synchronized(lock) { inflightMessages.remove(messageId) }
            }

            override fun onMessageSendFailed(messageId: Int) {
                handleMessageSendFailed(gen, messageId)
            }
        }
        try {
            awareSession.publish(config, callback, handler)
        } catch (_: SecurityException) {
            synchronized(lock) {
                if (generation == gen) missingPermission = true
            }
        } catch (_: Exception) {
            onDiscoveryFailed(gen, "Direct Wi-Fi advertising could not start.")
        }
    }

    @TargetApi(33)
    @SuppressLint("MissingPermission")
    private fun subscribeSafely(
        awareSession: WifiAwareSession,
        config: SubscribeConfig,
        gen: Long,
        handler: Handler,
    ) {
        if (!hasNearbyWifiPermission()) return
        val callback = object : DiscoverySessionCallback() {
            override fun onSubscribeStarted(session: SubscribeDiscoverySession) {
                val closeStale: Boolean
                synchronized(lock) {
                    closeStale = !enabled || attachGate.pausedForDirect || generation != gen
                    if (!closeStale) {
                        subscribeSession = session
                        active = true
                        lastError = null
                        attachBackoffUntilMs = 0L
                        attachBackoffStepMs = 0L
                    }
                }
                if (closeStale) runCatching { session.close() }
            }

            override fun onSessionConfigFailed() {
                onDiscoveryFailed(gen, "Direct Wi-Fi search could not start.")
            }

            override fun onSessionTerminated() {
                onDiscoveryTerminated(gen, isPublish = false)
            }

            override fun onServiceDiscovered(
                peerHandle: PeerHandle,
                serviceSpecificInfo: ByteArray,
                matchFilter: List<ByteArray>,
            ) {
                onPeerDiscovered(gen, peerHandle, serviceSpecificInfo)
            }

            override fun onServiceLost(peerHandle: PeerHandle, reason: Int) {
                onPeerLost(gen, peerHandle)
            }

            override fun onMessageReceived(peerHandle: PeerHandle, message: ByteArray) {
                onSubscriberMessage(gen, peerHandle, message)
            }

            override fun onMessageSendSucceeded(messageId: Int) {
                synchronized(lock) { inflightMessages.remove(messageId) }
            }

            override fun onMessageSendFailed(messageId: Int) {
                handleMessageSendFailed(gen, messageId)
            }
        }
        try {
            awareSession.subscribe(config, callback, handler)
        } catch (_: SecurityException) {
            synchronized(lock) {
                if (generation == gen) missingPermission = true
            }
        } catch (_: Exception) {
            onDiscoveryFailed(gen, "Direct Wi-Fi search could not start.")
        }
    }

    @TargetApi(33)
    private fun onDiscoveryFailed(gen: Long, message: String) {
        failAttachAndScheduleRetry(gen, message)
    }

    @TargetApi(33)
    private fun onDiscoveryTerminated(gen: Long, isPublish: Boolean) {
        val permitted = hasNearbyWifiPermission()
        var shouldRestart = false
        synchronized(lock) {
            if (generation != gen) return
            if (isPublish) publishSession = null else subscribeSession = null
            if (publishSession == null && subscribeSession == null) {
                active = false
                shouldRestart = enabled && !attachGate.pausedForDirect && available && permitted
            }
        }
        if (shouldRestart) {
            teardownSession(clearError = false)
            ensureStarted()
        }
    }

    private fun handleMessageSendFailed(gen: Long, messageId: Int) {
        val entry: InflightMessage? = synchronized(lock) {
            inflightMessages.remove(messageId)?.takeIf { it.gen == gen && generation == gen }
        }
        if (entry == null) return
        if (entry.inbound) {
            failPendingInbound(gen, entry.attemptHex)
        } else {
            failPendingOutbound(gen, entry.attemptHex)
        }
    }

    @TargetApi(33)
    private fun onPeerLost(gen: Long, peerHandle: PeerHandle) {
        synchronized(lock) {
            if (generation != gen) return
            val iter = discoveredPeers.entries.iterator()
            while (iter.hasNext()) {
                if (iter.next().value.peerHandle == peerHandle) iter.remove()
            }
        }
    }

    @TargetApi(33)
    private fun onPeerDiscovered(gen: Long, peerHandle: PeerHandle, serviceSpecificInfo: ByteArray) {
        val remoteNonce = WifiAwareProtocol.decodeSsi(serviceSpecificInfo) ?: return
        val peerHex = WifiAwareProtocol.toHex(remoteNonce)
        val now = SystemClock.elapsedRealtime()
        val initiate: Boolean
        synchronized(lock) {
            if (!enabled || generation != gen || !active) return
            val existing = discoveredPeers[peerHex]
            if (existing != null) {
                existing.peerHandle = peerHandle
                existing.lastSeenMs = now
                existing.consecutiveFailures = 0
            } else {
                if (discoveredPeers.size >= WifiAwarePolicy.MAX_PEERS) {
                    val oldestIdle = discoveredPeers.values
                        .filter { candidate ->
                            activeBridges.values.none { it.peerHex == candidate.peerHex } &&
                                pendingOutbound.values.none {
                                    WifiAwareProtocol.toHex(it.remoteNonce) == candidate.peerHex
                                } &&
                                pendingInbound.values.none {
                                    WifiAwareProtocol.toHex(it.initiatorNonce) == candidate.peerHex
                                }
                        }
                        .minByOrNull { it.lastSeenMs }
                    if (oldestIdle != null) {
                        discoveredPeers.remove(oldestIdle.peerHex)
                    }
                }
                if (discoveredPeers.size < WifiAwarePolicy.MAX_PEERS) {
                    discoveredPeers[peerHex] = DiscoveredPeer(peerHex, remoteNonce, peerHandle, now)
                }
            }
            val currentNonce = localNonce
            initiate = currentNonce != null && WifiAwareProtocol.shouldInitiate(currentNonce, remoteNonce)
        }
        if (initiate) {
            tryInitiateToPeer(gen, peerHex)
        }
    }

    @TargetApi(33)
    private fun tryInitiateToPeer(gen: Long, peerHex: String) {
        val attemptId = ByteArray(WifiAwareProtocol.ATTEMPT_LEN).also { random.nextBytes(it) }
        val attemptHex = WifiAwareProtocol.toHex(attemptId)
        val msgId = messageIds.getAndIncrement()
        val now = SystemClock.elapsedRealtime()
        val subSession: SubscribeDiscoverySession
        val nonce: ByteArray
        val remoteNonce: ByteArray
        val peerHandle: PeerHandle
        synchronized(lock) {
            if (!enabled || generation != gen || !active) return
            val peer = discoveredPeers[peerHex] ?: return
            val currentPolicy = policy ?: return
            subSession = subscribeSession ?: return
            nonce = localNonce ?: return
            if (!currentPolicy.onPeerDiscovered(peer.remoteNonce, attemptId)) return
            if (!budget.tryReserve("aware:out:$attemptHex", DirectWifiBudget.Kind.AWARE)) {
                currentPolicy.onPendingFailed(attemptId, peer.remoteNonce)
                return
            }
            remoteNonce = peer.remoteNonce
            peerHandle = peer.peerHandle
            pendingOutbound[attemptHex] = PendingOutbound(attemptHex, attemptId, remoteNonce, peerHandle, now)
            inflightMessages[msgId] = InflightMessage(gen, attemptHex, inbound = false, sentAtMs = now)
        }
        val reqBytes = WifiAwareProtocol.encodeReq(nonce, remoteNonce, attemptId)
        try {
            subSession.sendMessage(peerHandle, msgId, reqBytes)
        } catch (_: Exception) {
            synchronized(lock) { inflightMessages.remove(msgId) }
            failPendingOutbound(gen, attemptHex)
        }
    }

    @TargetApi(33)
    private fun onPublisherMessage(gen: Long, peerHandle: PeerHandle, message: ByteArray) {
        val req = WifiAwareProtocol.decodeReq(message) ?: return
        val attemptHex = WifiAwareProtocol.toHex(req.attemptId)
        val now = SystemClock.elapsedRealtime()
        val pubSession: PublishDiscoverySession
        val nonce: ByteArray
        val slot: String
        val pending: PendingInbound
        synchronized(lock) {
            if (!enabled || generation != gen || !active) return
            val currentPolicy = policy ?: return
            pubSession = publishSession ?: return
            nonce = localNonce ?: return
            if (!currentPolicy.onReqReceived(req.initiatorNonce, req.expectedResponderNonce, req.attemptId)) return
            val reserved = currentPolicy.reservedSlot(req.attemptId) ?: return
            if (!budget.tryReserve("aware:in:$attemptHex", DirectWifiBudget.Kind.AWARE)) {
                currentPolicy.onPendingFailed(req.attemptId, req.initiatorNonce)
                return
            }
            slot = reserved
            pending = PendingInbound(attemptHex, req.attemptId, req.initiatorNonce, slot, now)
            pendingInbound[attemptHex] = pending
        }

        val serverSocket = try {
            ServerSocket(0).apply { soTimeout = ACCEPT_TIMEOUT_MS }
        } catch (_: Exception) {
            failPendingInbound(gen, attemptHex)
            return
        }
        pending.serverSocket.set(serverSocket)
        val stillAlive = synchronized(lock) {
            enabled && generation == gen && !pending.cancelled.get() && pendingInbound[attemptHex] === pending
        }
        if (!stillAlive) {
            runCatching { serverSocket.close() }
            failPendingInbound(gen, attemptHex)
            return
        }

        val port = serverSocket.localPort
        val psk = WifiAwareProtocol.generatePsk(random)
        val specifier = try {
            WifiAwareNetworkSpecifier.Builder(pubSession, peerHandle)
                .setPskPassphrase(psk)
                .setPort(port)
                .setTransportProtocol(TCP_PROTOCOL)
                .build()
        } catch (_: Exception) {
            failPendingInbound(gen, attemptHex)
            return
        }
        val request = NetworkRequest.Builder()
            .addTransportType(NetworkCapabilities.TRANSPORT_WIFI_AWARE)
            .setNetworkSpecifier(specifier)
            .build()
        val cb = object : ConnectivityManager.NetworkCallback() {
            override fun onCapabilitiesChanged(network: Network, capabilities: NetworkCapabilities) {
                val info = capabilities.transportInfo as? WifiAwareNetworkInfo ?: return
                info.peerIpv6Addr?.let { addr ->
                    pending.expectedPeerIpv6.set(addr)
                    pending.peerInfoReady.countDown()
                }
            }

            override fun onLinkPropertiesChanged(network: Network, linkProperties: LinkProperties) {
                linkProperties.interfaceName?.let { name ->
                    pending.awareInterfaceName.set(name)
                }
            }

            override fun onUnavailable() {
                failPendingInbound(gen, attemptHex)
            }

            override fun onLost(network: Network) {
                onNetworkLostForSlot(gen, slot, this, pendingAttempt = attemptHex, inbound = true)
            }
        }
        val handle = CallbackHandle(cb)
        var handler: Handler? = null
        synchronized(lock) {
            if (enabled && generation == gen && !pending.cancelled.get() && pendingInbound[attemptHex] === pending) {
                pending.callbackHandle = handle
                handler = ensureHandlerLocked()
            }
        }
        val activeHandler = handler
        if (activeHandler == null) {
            failPendingInbound(gen, attemptHex)
            return
        }

        val conn = connectivity
        if (conn == null) {
            failPendingInbound(gen, attemptHex)
            return
        }
        val requested = try {
            conn.requestNetwork(request, cb, activeHandler, NETWORK_TIMEOUT_MS)
            true
        } catch (_: Exception) {
            false
        }
        if (!requested) {
            failPendingInbound(gen, attemptHex)
            return
        }
        if (handle.unregistered.get() || pending.cancelled.get()) {
            runCatching { conn.unregisterNetworkCallback(cb) }
            failPendingInbound(gen, attemptHex)
            return
        }

        val ackMsgId = messageIds.getAndIncrement()
        val canSendAck = synchronized(lock) {
            if (enabled && generation == gen && !pending.cancelled.get() && pendingInbound[attemptHex] === pending) {
                inflightMessages[ackMsgId] = InflightMessage(gen, attemptHex, inbound = true, sentAtMs = SystemClock.elapsedRealtime())
                true
            } else {
                false
            }
        }
        if (!canSendAck) {
            failPendingInbound(gen, attemptHex)
            return
        }
        val sentAck = try {
            pubSession.sendMessage(
                peerHandle,
                ackMsgId,
                WifiAwareProtocol.encodeAck(req.attemptId, nonce, port, psk),
            )
            true
        } catch (_: Exception) {
            synchronized(lock) { inflightMessages.remove(ackMsgId) }
            false
        }
        if (!sentAck) {
            failPendingInbound(gen, attemptHex)
            return
        }

        thread(name = "pathweft-aware-accept", isDaemon = true) {
            acceptMatchingNanPeer(gen, pending, serverSocket, handle)
        }
    }

    @TargetApi(33)
    private fun acceptMatchingNanPeer(
        gen: Long,
        pending: PendingInbound,
        serverSocket: ServerSocket,
        handle: CallbackHandle,
    ) {
        var acceptedClient: Socket? = null
        try {
            val deadlineMs = SystemClock.elapsedRealtime() + ACCEPT_TIMEOUT_MS
            while (!pending.cancelled.get()) {
                val remaining = deadlineMs - SystemClock.elapsedRealtime()
                if (remaining <= 0L) break
                serverSocket.soTimeout = remaining.toInt().coerceAtLeast(1)
                val client = serverSocket.accept()
                val remoteAddr = client.inetAddress
                if (remoteAddr !is Inet6Address || !remoteAddr.isLinkLocalAddress) {
                    runCatching { client.close() }
                    runCatching { Thread.sleep(REJECT_PAUSE_MS) }
                    continue
                }
                if (pending.expectedPeerIpv6.get() == null) {
                    val waitMs = minOf(PEER_INFO_WAIT_MS, (deadlineMs - SystemClock.elapsedRealtime()).coerceAtLeast(1L))
                    pending.peerInfoReady.await(waitMs, TimeUnit.MILLISECONDS)
                }
                val resolvedIf = runCatching { NetworkInterface.getByInetAddress(client.localAddress)?.name }.getOrNull()
                if (isMatchingNanPeer(
                        remoteAddress = remoteAddr,
                        localAddress = client.localAddress,
                        expectedPeer = pending.expectedPeerIpv6.get(),
                        awareInterfaceName = pending.awareInterfaceName.get(),
                        resolvedInterfaceName = resolvedIf,
                    )
                ) {
                    acceptedClient = client
                    break
                }
                runCatching { client.close() }
                runCatching { Thread.sleep(REJECT_PAUSE_MS) }
            }
        } catch (_: Exception) {
        } finally {
            pending.serverSocket.compareAndSet(serverSocket, null)
            runCatching { serverSocket.close() }
        }

        val client = acceptedClient
        if (client == null) {
            failPendingInbound(gen, pending.attemptHex)
            return
        }
        val configured = runCatching {
            client.tcpNoDelay = true
            client.soTimeout = 0
        }.isSuccess
        if (!configured) {
            runCatching { client.close() }
            failPendingInbound(gen, pending.attemptHex)
            return
        }
        promoteAcceptedSocket(gen, pending, client, handle)
    }

    @TargetApi(33)
    private fun onSubscriberMessage(gen: Long, peerHandle: PeerHandle, message: ByteArray) {
        val ack = WifiAwareProtocol.decodeAck(message) ?: return
        val attemptHex = WifiAwareProtocol.toHex(ack.attemptId)
        val subSession: SubscribeDiscoverySession
        val pending: PendingOutbound
        val slot: String
        val cb: ConnectivityManager.NetworkCallback
        val handle: CallbackHandle
        val handler: Handler
        synchronized(lock) {
            if (!enabled || generation != gen || !active) return
            val currentPolicy = policy ?: return
            subSession = subscribeSession ?: return
            val existing = pendingOutbound[attemptHex] ?: return
            if (!ack.responderNonce.contentEquals(existing.remoteNonce)) return
            if (existing.networkRequested || existing.cancelled.get()) return
            if (!currentPolicy.onAckReceived(ack.attemptId, ack.responderNonce)) {
                pendingOutbound.remove(attemptHex)
                budget.release("aware:out:$attemptHex")
                currentPolicy.onPendingFailed(ack.attemptId, existing.remoteNonce)
                return
            }
            val reserved = currentPolicy.reservedSlot(ack.attemptId)
            if (reserved == null) {
                pendingOutbound.remove(attemptHex)
                budget.release("aware:out:$attemptHex")
                currentPolicy.onPendingFailed(ack.attemptId, existing.remoteNonce)
                return
            }
            pending = existing
            slot = reserved
            pending.networkRequested = true
            pending.slot = slot
            pending.ackPort = ack.port
            handler = ensureHandlerLocked()
            cb = object : ConnectivityManager.NetworkCallback() {
                override fun onCapabilitiesChanged(network: Network, capabilities: NetworkCapabilities) {
                    val info = capabilities.transportInfo as? WifiAwareNetworkInfo ?: return
                    val peerIpv6 = info.peerIpv6Addr ?: return
                    if (info.port != 0 && info.port != pending.ackPort) return
                    if (!pending.dialing.compareAndSet(false, true)) return
                    thread(name = "pathweft-aware-dial", isDaemon = true) {
                        dialOverAwareNetwork(gen, pending, network, peerIpv6, pending.ackPort)
                    }
                }

                override fun onUnavailable() {
                    failPendingOutbound(gen, attemptHex)
                }

                override fun onLost(network: Network) {
                    onNetworkLostForSlot(gen, slot, this, pendingAttempt = attemptHex, inbound = false)
                }
            }
            handle = CallbackHandle(cb)
            pending.callbackHandle = handle
        }

        val specifier = try {
            WifiAwareNetworkSpecifier.Builder(subSession, peerHandle)
                .setPskPassphrase(ack.psk)
                .build()
        } catch (_: Exception) {
            failPendingOutbound(gen, attemptHex)
            return
        }
        val request = NetworkRequest.Builder()
            .addTransportType(NetworkCapabilities.TRANSPORT_WIFI_AWARE)
            .setNetworkSpecifier(specifier)
            .build()
        val conn = connectivity
        if (conn == null) {
            failPendingOutbound(gen, attemptHex)
            return
        }
        try {
            conn.requestNetwork(request, cb, handler, NETWORK_TIMEOUT_MS)
        } catch (_: Exception) {
            failPendingOutbound(gen, attemptHex)
            return
        }
        if (handle.unregistered.get() || pending.cancelled.get()) {
            runCatching { conn.unregisterNetworkCallback(cb) }
            failPendingOutbound(gen, attemptHex)
            return
        }
    }

    private fun dialOverAwareNetwork(
        gen: Long,
        pending: PendingOutbound,
        network: Network,
        peerIpv6: Inet6Address,
        port: Int,
    ) {
        val sockPath: String? = synchronized(lock) {
            if (!enabled || generation != gen || pending.cancelled.get() || pendingOutbound[pending.attemptHex] !== pending) {
                null
            } else {
                adapterSocketPath
            }
        }
        if (sockPath.isNullOrBlank()) {
            failPendingOutbound(gen, pending.attemptHex)
            return
        }
        val socket = try {
            network.socketFactory.createSocket()
        } catch (_: Exception) {
            failPendingOutbound(gen, pending.attemptHex)
            return
        }
        pending.socket.set(socket)
        if (pending.cancelled.get()) {
            runCatching { socket.close() }
            failPendingOutbound(gen, pending.attemptHex)
            return
        }
        try {
            socket.connect(InetSocketAddress(peerIpv6, port), CONNECT_TIMEOUT_MS)
            socket.tcpNoDelay = true
            socket.soTimeout = 0
        } catch (_: Exception) {
            runCatching { socket.close() }
            failPendingOutbound(gen, pending.attemptHex)
            return
        }
        promoteDialledSocket(gen, pending, socket)
    }

    private fun promoteAcceptedSocket(
        gen: Long,
        pending: PendingInbound,
        client: Socket,
        handle: CallbackHandle,
    ) {
        val peerHex = WifiAwareProtocol.toHex(pending.initiatorNonce)
        var bridge: BleRawPipeBridge? = null
        synchronized(lock) {
            val path = adapterSocketPath
            if (enabled &&
                generation == gen &&
                !pending.cancelled.get() &&
                pendingInbound[pending.attemptHex] === pending &&
                !path.isNullOrBlank() &&
                !activeBridges.containsKey(pending.slot) &&
                policy?.onLinkOpened(pending.slot, pending.initiatorNonce, WifiAwarePolicy.Origin.ACCEPTED) == true
            ) {
                val slotToken = "aware:slot:${pending.slot}"
                val created = runCatching {
                    BleRawPipeBridge(
                        radioInput = client.inputStream,
                        radioOutput = client.outputStream,
                        radio = client,
                        connectLocal = { connectLocalSocketPipe(path) },
                        slot = pending.slot,
                        role = "responder",
                        expectedPeer = null,
                        event = {},
                        closed = { alsoOn -> onBridgeClosed(gen, pending.slot, alsoOn) },
                        kind = "direct_wifi",
                        transport = "wifi_aware",
                    )
                }.getOrNull()
                if (created == null || !budget.promote("aware:in:${pending.attemptHex}", slotToken, DirectWifiBudget.Kind.AWARE)) {
                    policy?.onLinkClosed(pending.slot, null)
                } else {
                    pendingInbound.remove(pending.attemptHex)
                    activeBridges[pending.slot] = ActiveBridge(pending.slot, peerHex, created, handle)
                    discoveredPeers[peerHex]?.lastSeenMs = SystemClock.elapsedRealtime()
                    bridge = created
                }
            }
        }
        if (bridge == null) {
            runCatching { client.close() }
            failPendingInbound(gen, pending.attemptHex)
            return
        }
        bridge!!.start()
    }

    private fun promoteDialledSocket(gen: Long, pending: PendingOutbound, socket: Socket) {
        val slot = pending.slot
        val handle = pending.callbackHandle
        if (slot == null || handle == null) {
            runCatching { socket.close() }
            failPendingOutbound(gen, pending.attemptHex)
            return
        }
        val peerHex = WifiAwareProtocol.toHex(pending.remoteNonce)
        var bridge: BleRawPipeBridge? = null
        synchronized(lock) {
            val path = adapterSocketPath
            if (enabled &&
                generation == gen &&
                !pending.cancelled.get() &&
                pendingOutbound[pending.attemptHex] === pending &&
                !path.isNullOrBlank() &&
                !activeBridges.containsKey(slot) &&
                policy?.onLinkOpened(slot, pending.remoteNonce, WifiAwarePolicy.Origin.DIALLED) == true
            ) {
                val slotToken = "aware:slot:$slot"
                val created = runCatching {
                    BleRawPipeBridge(
                        radioInput = socket.inputStream,
                        radioOutput = socket.outputStream,
                        radio = socket,
                        connectLocal = { connectLocalSocketPipe(path) },
                        slot = slot,
                        role = "initiator",
                        expectedPeer = null,
                        event = {},
                        closed = { alsoOn -> onBridgeClosed(gen, slot, alsoOn) },
                        kind = "direct_wifi",
                        transport = "wifi_aware",
                    )
                }.getOrNull()
                if (created == null || !budget.promote("aware:out:${pending.attemptHex}", slotToken, DirectWifiBudget.Kind.AWARE)) {
                    policy?.onLinkClosed(slot, null)
                } else {
                    pendingOutbound.remove(pending.attemptHex)
                    activeBridges[slot] = ActiveBridge(slot, peerHex, created, handle)
                    discoveredPeers[peerHex]?.let { cached ->
                        cached.consecutiveFailures = 0
                        cached.lastSeenMs = SystemClock.elapsedRealtime()
                    }
                    bridge = created
                }
            }
        }
        if (bridge == null) {
            runCatching { socket.close() }
            failPendingOutbound(gen, pending.attemptHex)
            return
        }
        bridge!!.start()
    }

    private fun onNetworkLostForSlot(
        gen: Long,
        slot: String,
        callback: ConnectivityManager.NetworkCallback,
        pendingAttempt: String,
        inbound: Boolean,
    ) {
        val activeBridge: BleRawPipeBridge? = synchronized(lock) {
            if (generation != gen) null
            else activeBridges[slot]?.takeIf { it.callbackHandle.callback === callback }?.bridge
        }
        if (activeBridge != null) {
            runCatching { activeBridge.close() }
            return
        }
        if (inbound) failPendingInbound(gen, pendingAttempt) else failPendingOutbound(gen, pendingAttempt)
    }

    private fun onBridgeClosed(gen: Long, slot: String, alsoOn: String?) {
        val removed: ActiveBridge?
        synchronized(lock) {
            removed = if (generation == gen) activeBridges.remove(slot) else null
            if (generation == gen) {
                budget.release("aware:slot:$slot")
                policy?.onLinkClosed(slot, alsoOn)
                removed?.let {
                    discoveredPeers[it.peerHex]?.lastSeenMs = SystemClock.elapsedRealtime()
                }
            }
        }
        removed?.let { unregisterCallback(it.callbackHandle) }
    }

    private fun failPendingInbound(gen: Long, attemptHex: String) {
        val removed: PendingInbound?
        synchronized(lock) {
            removed = pendingInbound.remove(attemptHex)?.also {
                it.cancelled.set(true)
                it.peerInfoReady.countDown()
                if (generation == gen) {
                    budget.release("aware:in:$attemptHex")
                    policy?.onPendingFailed(it.attemptId, it.initiatorNonce)
                }
            }
        }
        if (removed != null) {
            removed.serverSocket.getAndSet(null)?.let { runCatching { it.close() } }
            removed.callbackHandle?.let(::unregisterCallback)
        }
    }

    private fun failPendingOutbound(gen: Long, attemptHex: String) {
        val removed: PendingOutbound?
        synchronized(lock) {
            removed = pendingOutbound.remove(attemptHex)?.also {
                it.cancelled.set(true)
                if (generation == gen) {
                    budget.release("aware:out:$attemptHex")
                    policy?.onPendingFailed(it.attemptId, it.remoteNonce)
                    val peerHex = WifiAwareProtocol.toHex(it.remoteNonce)
                    discoveredPeers[peerHex]?.let { cached ->
                        cached.consecutiveFailures += 1
                        if (cached.consecutiveFailures >= MAX_REDIAL_FAILURES) {
                            discoveredPeers.remove(peerHex)
                        }
                    }
                }
            }
        }
        if (removed != null) {
            removed.socket.getAndSet(null)?.let { runCatching { it.close() } }
            removed.callbackHandle?.let(::unregisterCallback)
        }
    }

    @TargetApi(33)
    private fun runSweep() {
        val now = SystemClock.elapsedRealtime()
        val removedIn = ArrayList<PendingInbound>()
        val removedOut = ArrayList<PendingOutbound>()
        val candidatePeers = ArrayList<String>()
        val gen: Long
        synchronized(lock) {
            val currentPolicy = policy ?: return
            gen = generation
            val sweepHexes = LinkedHashSet<String>(currentPolicy.sweepExpired())
            for ((hex, item) in pendingInbound) {
                if (now - item.createdAtMs >= WifiAwarePolicy.PENDING_TIMEOUT_MS) sweepHexes.add(hex)
            }
            for ((hex, item) in pendingOutbound) {
                if (now - item.createdAtMs >= WifiAwarePolicy.PENDING_TIMEOUT_MS) sweepHexes.add(hex)
            }
            for (hex in sweepHexes) {
                pendingInbound.remove(hex)?.let {
                    it.cancelled.set(true)
                    it.peerInfoReady.countDown()
                    budget.release("aware:in:$hex")
                    currentPolicy.onPendingFailed(it.attemptId, it.initiatorNonce)
                    removedIn.add(it)
                }
                pendingOutbound.remove(hex)?.let {
                    it.cancelled.set(true)
                    budget.release("aware:out:$hex")
                    currentPolicy.onPendingFailed(it.attemptId, it.remoteNonce)
                    val peerHex = WifiAwareProtocol.toHex(it.remoteNonce)
                    discoveredPeers[peerHex]?.let { cached ->
                        cached.consecutiveFailures += 1
                        if (cached.consecutiveFailures >= MAX_REDIAL_FAILURES) {
                            discoveredPeers.remove(peerHex)
                        }
                    }
                    removedOut.add(it)
                }
            }
            val msgIter = inflightMessages.entries.iterator()
            while (msgIter.hasNext()) {
                if (now - msgIter.next().value.sentAtMs >= INFLIGHT_MSG_TIMEOUT_MS) msgIter.remove()
            }
            val peerIter = discoveredPeers.entries.iterator()
            while (peerIter.hasNext()) {
                val peer = peerIter.next().value
                val inUse = activeBridges.values.any { it.peerHex == peer.peerHex } ||
                    pendingOutbound.values.any { WifiAwareProtocol.toHex(it.remoteNonce) == peer.peerHex } ||
                    pendingInbound.values.any { WifiAwareProtocol.toHex(it.initiatorNonce) == peer.peerHex }
                if (!inUse && now - peer.lastSeenMs >= DISCOVERED_PEER_MAX_AGE_MS) {
                    peerIter.remove()
                }
            }
            val nonce = localNonce
            if (enabled && !attachGate.pausedForDirect && active && nonce != null && subscribeSession != null) {
                for (peer in discoveredPeers.values) {
                    if (WifiAwareProtocol.shouldInitiate(nonce, peer.remoteNonce)) {
                        candidatePeers.add(peer.peerHex)
                    }
                }
            }
        }
        for (item in removedIn) {
            item.serverSocket.getAndSet(null)?.let { runCatching { it.close() } }
            item.callbackHandle?.let(::unregisterCallback)
        }
        for (item in removedOut) {
            item.socket.getAndSet(null)?.let { runCatching { it.close() } }
            item.callbackHandle?.let(::unregisterCallback)
        }
        for (peerHex in candidatePeers) {
            tryInitiateToPeer(gen, peerHex)
        }
    }

    private fun teardownLocked(clearError: Boolean): TeardownHandles {
        generation += 1
        attachGate.invalidateAttach()
        active = false
        if (clearError) lastError = null
        localNonce = null
        policy = null
        val pub = publishSession.also { publishSession = null }
        val sub = subscribeSession.also { subscribeSession = null }
        val sess = session.also { session = null }
        val bridges = activeBridges.values.toList().also { activeBridges.clear() }
        val inbounds = pendingInbound.values.toList().also { pendingInbound.clear() }
        val outbounds = pendingOutbound.values.toList().also { pendingOutbound.clear() }
        budget.releaseAll(DirectWifiBudget.Kind.AWARE)
        discoveredPeers.clear()
        inflightMessages.clear()
        sweepScheduled = false
        val retry = attachRetryTask.also { attachRetryTask = null }
        for (item in inbounds) {
            item.cancelled.set(true)
            item.peerInfoReady.countDown()
        }
        for (item in outbounds) {
            item.cancelled.set(true)
        }
        return TeardownHandles(inbounds, outbounds, bridges, pub, sub, sess, awareHandler, retry)
    }

    private fun closeHandles(handles: TeardownHandles) {
        handles.handler?.removeCallbacks(sweepTask)
        handles.retryTask?.let { handles.handler?.removeCallbacks(it) }
        for (item in handles.inbounds) {
            item.cancelled.set(true)
            item.peerInfoReady.countDown()
            item.serverSocket.getAndSet(null)?.let { runCatching { it.close() } }
            item.callbackHandle?.let(::unregisterCallback)
        }
        for (item in handles.outbounds) {
            item.cancelled.set(true)
            item.socket.getAndSet(null)?.let { runCatching { it.close() } }
            item.callbackHandle?.let(::unregisterCallback)
        }
        for (activeBridge in handles.bridges) {
            runCatching { activeBridge.bridge.close() }
            unregisterCallback(activeBridge.callbackHandle)
        }
        runCatching { handles.pub?.close() }
        runCatching { handles.sub?.close() }
        runCatching { handles.sess?.close() }
    }

    private fun teardownSession(clearError: Boolean) {
        val handles = synchronized(lock) { teardownLocked(clearError) }
        closeHandles(handles)
    }

    private fun unregisterCallback(handle: CallbackHandle) {
        if (handle.unregistered.compareAndSet(false, true)) {
            runCatching { connectivity?.unregisterNetworkCallback(handle.callback) }
        }
    }

    /** Serializes attach submission and Wi-Fi Direct pause leases so obsolete attaches cannot reach Android after pause. */
    internal class AwareAttachGate {
        var pausedForDirect: Boolean = false
            private set
        var attachEpoch: Long = 0L
            private set
        var attaching: Boolean = false
            private set

        fun beginAttach(enabled: Boolean, hasSession: Boolean): Long? {
            if (!enabled || pausedForDirect || attaching || hasSession) return null
            attaching = true
            attachEpoch += 1L
            return attachEpoch
        }

        fun shouldSubmitAttach(epoch: Long, enabled: Boolean, hasSession: Boolean): Boolean =
            enabled && !pausedForDirect && attaching && epoch == attachEpoch && !hasSession

        fun onAttachSettled() {
            attaching = false
        }

        fun invalidateAttach() {
            attaching = false
            attachEpoch += 1L
        }

        fun pause(isBusy: Boolean, hasRadioSession: Boolean): PauseResult {
            if (isBusy) return PauseResult.BUSY
            val hadRadio = attaching || hasRadioSession
            pausedForDirect = true
            attaching = false
            attachEpoch += 1L
            return if (hadRadio) PauseResult.PAUSED_WAIT else PauseResult.ALREADY_FREE
        }

        fun resume(): Boolean {
            if (!pausedForDirect) return false
            pausedForDirect = false
            return true
        }
    }

    companion object {
        private const val TCP_PROTOCOL = 6
        private const val ACCEPT_TIMEOUT_MS = 15_000
        private const val PEER_INFO_WAIT_MS = 2_000L
        private const val REJECT_PAUSE_MS = 5L
        private const val CONNECT_TIMEOUT_MS = 10_000
        private const val NETWORK_TIMEOUT_MS = 20_000
        private const val SWEEP_INTERVAL_MS = 5_000L
        private const val INFLIGHT_MSG_TIMEOUT_MS = 30_000L
        private const val DISCOVERED_PEER_MAX_AGE_MS = 600_000L
        private const val MAX_REDIAL_FAILURES = 5
        private const val INITIAL_ATTACH_BACKOFF_MS = 15_000L
        private const val MAX_ATTACH_BACKOFF_MS = 60_000L

        /**
         * Verifies an accepted TCP socket's peer and interface against the NAN data path's
         * `WifiAwareNetworkInfo.peerIpv6Addr` and optional `LinkProperties.interfaceName` (M1).
         */
        internal fun isMatchingNanPeer(
            remoteAddress: InetAddress?,
            localAddress: InetAddress?,
            expectedPeer: Inet6Address?,
            awareInterfaceName: String?,
            resolvedInterfaceName: String? = null,
        ): Boolean {
            if (expectedPeer == null) return false
            val remote = remoteAddress as? Inet6Address ?: return false
            if (!remote.isLinkLocalAddress || !expectedPeer.isLinkLocalAddress) return false
            if (!remote.address.contentEquals(expectedPeer.address)) return false
            val expectedIf = expectedPeer.scopedInterface?.name
            val remoteIf = remote.scopedInterface?.name
            if (expectedIf != null && remoteIf != null && expectedIf != remoteIf) return false
            if (expectedPeer.scopeId != 0 && remote.scopeId != 0 && expectedPeer.scopeId != remote.scopeId) return false
            val actualIf = (localAddress as? Inet6Address)?.scopedInterface?.name ?: remoteIf ?: resolvedInterfaceName
            if (awareInterfaceName != null && actualIf != null && actualIf != awareInterfaceName) return false
            return true
        }
    }
}
