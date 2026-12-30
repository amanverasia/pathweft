package org.estudely.pathweft

import android.annotation.SuppressLint
import android.bluetooth.*
import android.bluetooth.le.*
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.PackageManager
import android.os.Build
import android.os.ParcelUuid
import android.os.SystemClock
import org.json.JSONObject
import java.util.UUID
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicReference
import kotlin.concurrent.thread
import kotlin.random.Random

/** Android's LE L2CAP peripheral and (in protected mode) central. No pairing, device renaming or radio toggles. */
@SuppressLint("MissingPermission") // Every start checks runtime permissions before Bluetooth access.
internal class BleTransport(
    private val context: Context,
    private val slotEvents: LiveLinks? = null,
    /** Asked at every start of the radio; anything but the shipped numbers comes from a debug switch (E-100). */
    private val limits: () -> BleLinkLimits = { BleLinkLimits.SHIPPED },
    /** Where each link's bytes go. The link test screen answers them itself instead of the node (E-100). */
    private val connectLocal: (String) -> RawPipeStream = ::connectLocalSocketPipe,
    /** The link test screen has its own, so that it never dials somebody's everyday Pathweft. */
    private val serviceUuid: UUID = SERVICE,
) {
    companion object {
        val SERVICE: UUID = UUID.fromString("7e1f0001-5a7f-4c3b-9d1e-70a7f0e5b001")
        val PSM_CHARACTERISTIC: UUID = UUID.fromString("7e1f0002-5a7f-4c3b-9d1e-70a7f0e5b001")
    }
    private val lock = Any()
    private val bleTrace = BleTrace({ SystemClock.elapsedRealtime() })
    /** One daemon timer thread for the retry timer (E-129), kept for the process. */
    private val scheduler = BleThreadScheduler()
    private val radio = AndroidBleRadio(
        context = context,
        lock = lock,
        slotEvents = slotEvents,
        limitSource = limits,
        connectLocal = connectLocal,
        serviceUuid = serviceUuid,
        trace = bleTrace,
        attachAccepted = { socket, generation, mode, host ->
            attachAccepted(socket, generation, mode, host)
        },
    )
    private val core = BleStartCore(
        radio = radio,
        scheduler = scheduler,
        clock = { SystemClock.elapsedRealtime() },
        random = { minMs, maxMs ->
            if (maxMs <= minMs) minMs else Random.nextLong(minMs, maxMs + 1)
        },
        lock = lock,
    )
    private var adapterReceiverRegistered = false
    private val adapterReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            if (intent.action != BluetoothAdapter.ACTION_STATE_CHANGED) return
            when (intent.getIntExtra(BluetoothAdapter.EXTRA_STATE, -1)) {
                BluetoothAdapter.STATE_TURNING_OFF, BluetoothAdapter.STATE_OFF -> synchronized(lock) {
                    core.bluetoothOff()
                }
                // A start asks the Bluetooth service several times, so it stays off the main thread.
                BluetoothAdapter.STATE_ON -> thread(name = "pathweft-ble-resume", isDaemon = true) {
                    synchronized(lock) { core.bluetoothOn() }
                }
            }
        }
    }

    fun status(): JSONObject = core.status()

    /** What happened to the links lately (E-100). Only the debug control asks for it. */
    fun trace(): JSONObject = bleTrace.json()

    /** Whether the owner started Bluetooth and has not stopped it since. It may be waiting for Bluetooth to be on. */
    fun wanted(): Boolean = core.wanted()

    /**
     * Listen until [stop], also after Bluetooth was switched off and on. With [again], after a restart of the network,
     * this may also wait for Bluetooth; otherwise a problem is thrown for the owner to see.
     */
    fun listen(request: BleStart, again: Boolean = false): JSONObject = synchronized(lock) {
        registerAdapterReceiver()
        try {
            core.listen(request, again)
        } finally {
            if (!core.wanted()) unregisterAdapterReceiver()
        }
    }

    private fun attachAccepted(
        socket: BleRadioSocket, generation: Long, mode: BleLinkMode, host: BleLinkHost,
    ): Boolean = synchronized(lock) {
        if (!core.isCurrent(generation)) {
            runCatching { socket.close() }
            return@synchronized false
        }
        when (val result = host.attachAccepted(socket, mode)) {
            is BleLinkTable.AttachResult.Opened -> {
                TestingTelemetry.recordBleAccepted(host.budgets.total()) // testing telemetry (D-118)
                true
            }
            is BleLinkTable.AttachResult.Refused -> {
                core.noteError(result.error)
                false
            }
        }
    }

    private fun registerAdapterReceiver() {
        if (adapterReceiverRegistered) return
        val filter = IntentFilter(BluetoothAdapter.ACTION_STATE_CHANGED)
        if (Build.VERSION.SDK_INT >= 33) {
            context.registerReceiver(adapterReceiver, filter, Context.RECEIVER_NOT_EXPORTED)
        } else {
            context.registerReceiver(adapterReceiver, filter)
        }
        adapterReceiverRegistered = true
    }

    private fun unregisterAdapterReceiver() {
        if (!adapterReceiverRegistered) return
        adapterReceiverRegistered = false
        runCatching { context.unregisterReceiver(adapterReceiver) }
    }

    fun stop() = synchronized(lock) {
        unregisterAdapterReceiver()
        core.stop()
    }
}

/** The Android side behind [BleStartCore]: L2CAP listener, GATT server, advertiser and protected central. */
@SuppressLint("MissingPermission") // BleStartCore/BleTransport checks permissions before [open].
internal class AndroidBleRadio(
    private val context: Context,
    private val lock: Any,
    private val slotEvents: LiveLinks?,
    private val limitSource: () -> BleLinkLimits,
    private val connectLocal: (String) -> RawPipeStream,
    private val serviceUuid: UUID,
    private val trace: BleTrace,
    /** Attaches an accepted socket through BleTransport's generation check (same as before E-129). */
    private val attachAccepted: (BleRadioSocket, Long, BleLinkMode, BleLinkHost) -> Boolean,
) : BleRadio {
    /** Kept for the lifetime of the process, so limits and scan-start history survive stop and start. */
    private var host: BleLinkHost? = null

    override fun isEnabled(): Boolean {
        val manager = context.getSystemService(BluetoothManager::class.java) ?: return false
        return manager.adapter?.isEnabled == true
    }

    override fun links(): List<BleLinkTable.LinkStatus> = synchronized(lock) {
        host?.let { runCatching { it.table.snapshot() }.getOrDefault(emptyList()) } ?: emptyList()
    }

    override fun centralStatus(): BleCentralStatus? = synchronized(lock) {
        host?.let { runCatching { it.currentCentral()?.status() }.getOrNull() }
    }

    override fun dialled(): Int = synchronized(lock) {
        host?.budgets?.used(BleLinkBudgets.Origin.DIALLED) ?: 0
    }

    override fun limits(): BleLinkLimits = synchronized(lock) { host?.limits ?: limitSource() }

    override fun open(request: BleStart, generation: Long, events: BleRadioEvents): BleRadioSession {
        if (Build.VERSION.SDK_INT < 29) throw BleStartProblem.Permanent("Bluetooth links need Android 10 or later")
        val mode = request.mode
        val centralRequested = request.central && mode is BleLinkMode.Protected && Build.VERSION.SDK_INT >= 31
        for (permission in BlePermissions.transport(Build.VERSION.SDK_INT, centralRequested)) {
            if (context.checkSelfPermission(permission) != PackageManager.PERMISSION_GRANTED) {
                throw BleStartProblem.Permanent("Allow Nearby devices for Bluetooth first")
            }
        }
        val manager = context.getSystemService(BluetoothManager::class.java)
            ?: throw BleStartProblem.Permanent("No Bluetooth adapter")
        val adapter = manager.adapter ?: throw BleStartProblem.Permanent("No Bluetooth adapter")
        if (!adapter.isEnabled) throw BluetoothOff()
        val le = adapter.bluetoothLeAdvertiser ?: throw BleStartCore.advertiserUnavailable()
        val wanted = limitSource()
        // Every link was closed when the radio stopped, so a host with other numbers can take over.
        val activeHost = host?.takeIf { it.limits == wanted } ?: BleLinkHost(
            lock = lock,
            connectLocal = connectLocal,
            slotEvents = slotEvents,
            limits = wanted,
            scanStartHistory = host?.scanStartHistory ?: BleScanStartHistory(),
            trace = trace,
            clock = { SystemClock.elapsedRealtime() },
        ).also { host = it }
        val guard = Any()
        val stopped = AtomicBoolean(false)
        val centralScheduler = if (centralRequested) BleThreadScheduler() else null
        val sessionRef = AtomicReference<AndroidBleSession?>()
        var server: BluetoothServerSocket? = null
        var gatt: BluetoothGattServer? = null
        var session: AndroidBleSession? = null
        try {
            val openedServer = adapter.listenUsingInsecureL2capChannel()
            server = openedServer
            val psm = openedServer.psm
            val channelBytes = byteArrayOf((psm and 255).toByte(), (psm shr 8).toByte())
            // Keep each legacy packet below 31 bytes. The service UUID
            // is in the main packet; its channel data is in the scan response.
            val data = AdvertiseData.Builder().addServiceUuid(ParcelUuid(serviceUuid)).build()
            val response = AdvertiseData.Builder().addServiceData(ParcelUuid(serviceUuid), channelBytes).build()
            val settings = AdvertiseSettings.Builder().setConnectable(true)
                .setAdvertiseMode(AdvertiseSettings.ADVERTISE_MODE_LOW_LATENCY).build()
            val advertiseCallback = object : AdvertiseCallback() {
                override fun onStartSuccess(settings: AdvertiseSettings) {
                    if (stopped.get()) return
                    events.onAdvertisingStarted(generation)
                }
                override fun onStartFailure(errorCode: Int) {
                    TestingTelemetry.recordBleError("adv_$errorCode") // testing telemetry (D-118)
                    if (stopped.get()) return
                    events.onAdvertisingFailed(generation, errorCode)
                }
            }
            var requestAdvertisement: () -> Int? = { null }
            requestAdvertisement = {
                synchronized(guard) {
                    if (stopped.get()) {
                        null
                    } else {
                        runCatching { le.stopAdvertising(advertiseCallback) }
                        try {
                            le.startAdvertising(settings, data, response, advertiseCallback)
                            null
                        } catch (_: Exception) {
                            BleStartCore.ADVERTISE_UNKNOWN_CODE
                        }
                    }
                }
            }
            val gattCallback = object : BluetoothGattServerCallback() {
                override fun onServiceAdded(status: Int, service: BluetoothGattService) {
                    if (stopped.get()) return
                    if (status != BluetoothGatt.GATT_SUCCESS) {
                        TestingTelemetry.recordBleError("gatt_$status") // testing telemetry (D-118)
                        events.onServiceRegistrationFailed(generation, status)
                        return
                    }
                    val failure = requestAdvertisement()
                    if (failure != null && !stopped.get()) events.onAdvertisingFailed(generation, failure)
                }

                override fun onCharacteristicReadRequest(
                    device: BluetoothDevice, requestId: Int, offset: Int, characteristic: BluetoothGattCharacteristic,
                ) {
                    if (stopped.get()) return
                    sessionRef.get()?.respondToRead(device, requestId, offset, characteristic)
                }
            }
            val service = BluetoothGattService(serviceUuid, BluetoothGattService.SERVICE_TYPE_PRIMARY)
            service.addCharacteristic(BluetoothGattCharacteristic(
                BleTransport.PSM_CHARACTERISTIC,
                BluetoothGattCharacteristic.PROPERTY_READ,
                BluetoothGattCharacteristic.PERMISSION_READ,
            ))
            val openedGatt = manager.openGattServer(context, gattCallback)
                ?: throw BleStartProblem.Retryable("Could not open Bluetooth service")
            gatt = openedGatt
            val openedSession = AndroidBleSession(
                generation = generation,
                events = events,
                advertiser = le,
                advertiseCallback = advertiseCallback,
                gatt = openedGatt,
                server = openedServer,
                psm = psm,
                mode = mode,
                host = activeHost,
                centralScheduler = centralScheduler,
                guard = guard,
                stopped = stopped,
                requestAdvertisement = requestAdvertisement,
                channelBytes = channelBytes,
                attachAccepted = attachAccepted,
            )
            session = openedSession
            sessionRef.set(openedSession)
            if (!openedGatt.addService(service)) throw BleStartProblem.Retryable("Could not register Bluetooth service")
            if (centralRequested) {
                val protected = mode as BleLinkMode.Protected
                val cs = checkNotNull(centralScheduler)
                val centralInstance = BleCentral(
                    ownPsm = psm,
                    linkTable = activeHost.table,
                    budgets = activeHost.budgets,
                    adapterSocketPath = protected.adapterSocketPath,
                    scanner = AndroidBleScanner(adapter, serviceUuid),
                    dialer = BleL2capDialer(AndroidBleL2capConnector(adapter), cs),
                    scheduler = cs,
                    clock = { SystemClock.elapsedRealtime() },
                    randomDelayMs = { minMs, maxMs ->
                        if (maxMs <= minMs) minMs else Random.nextLong(minMs, maxMs + 1)
                    },
                    scanStartHistory = activeHost.scanStartHistory,
                    lock = lock,
                    trace = trace,
                )
                activeHost.setCentral(centralInstance)
                centralInstance.start()
            }
            openedSession.startAcceptLoop()
            return openedSession
        } catch (failure: Exception) {
            val created = session
            if (created != null) {
                created.stop()
            } else {
                stopped.set(true)
                runCatching { activeHost.shutdown() }
                runCatching { gatt?.close() }
                runCatching { server?.close() }
                runCatching { centralScheduler?.close() }
            }
            throw when (failure) {
                is BluetoothOff, is BleStartProblem -> failure
                is SecurityException ->
                    BleStartProblem.Permanent(failure.message ?: "Allow Nearby devices for Bluetooth first")
                else -> BleStartProblem.Retryable(failure.message ?: "Bluetooth did not start")
            }
        }
    }

    /**
     * One radio start. Never call `cancelConnection`: Android reports every Low Energy connection of
     * the phone to our GATT server callback, including other apps' links and our own outgoing L2CAP
     * channels, so cancelling one can end a watch's link or our own dialled link (E-129 phone log).
     */
    @SuppressLint("MissingPermission")
    private class AndroidBleSession(
        val generation: Long,
        private val events: BleRadioEvents,
        private val advertiser: BluetoothLeAdvertiser,
        private val advertiseCallback: AdvertiseCallback,
        private val gatt: BluetoothGattServer,
        private val server: BluetoothServerSocket,
        override val psm: Int,
        private val mode: BleLinkMode,
        private val host: BleLinkHost,
        private val centralScheduler: BleThreadScheduler?,
        private val guard: Any,
        private val stopped: AtomicBoolean,
        private val requestAdvertisement: () -> Int?,
        private val channelBytes: ByteArray,
        private val attachAccepted: (BleRadioSocket, Long, BleLinkMode, BleLinkHost) -> Boolean,
    ) : BleRadioSession {
        override val protectedMode: Boolean = mode is BleLinkMode.Protected

        override fun startAdvertising() {
            val failure = requestAdvertisement()
            if (failure != null && !stopped.get()) events.onAdvertisingFailed(generation, failure)
        }

        override fun stop() {
            val first = synchronized(guard) { stopped.compareAndSet(false, true) }
            if (!first) return
            synchronized(guard) { runCatching { advertiser.stopAdvertising(advertiseCallback) } }
            runCatching { host.shutdown() }
            runCatching { centralScheduler?.close() }
            runCatching { gatt.close() }
            runCatching { server.close() }
        }

        fun respondToRead(
            device: BluetoothDevice, requestId: Int, offset: Int, characteristic: BluetoothGattCharacteristic,
        ) = synchronized(guard) {
            if (stopped.get()) return@synchronized
            val valid = characteristic.uuid == BleTransport.PSM_CHARACTERISTIC && offset in 0..channelBytes.size
            runCatching {
                gatt.sendResponse(
                    device, requestId,
                    if (valid) BluetoothGatt.GATT_SUCCESS else BluetoothGatt.GATT_INVALID_OFFSET,
                    offset, if (valid) channelBytes.copyOfRange(offset, channelBytes.size) else null,
                )
            }
        }

        fun startAcceptLoop() {
            thread(name = "pathweft-ble-listen", isDaemon = true) {
                try {
                    while (!stopped.get()) {
                        val socket = server.accept()
                        if (stopped.get()) {
                            runCatching { socket.close() }
                            break
                        }
                        val radio = AndroidBleRadioSocket(socket)
                        attachAccepted(radio, generation, mode, host)
                    }
                } catch (failure: Exception) {
                    if (!stopped.get()) {
                        TestingTelemetry.recordBleError("listener_stopped") // testing telemetry (D-118)
                        events.onListenerStopped(generation, failure.message ?: "Bluetooth listener stopped")
                    }
                }
            }
        }

    }
}
