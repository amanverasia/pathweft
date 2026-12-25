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
    private val trace = BleTrace({ SystemClock.elapsedRealtime() })
    private var epoch = 0L
    private var listener: BluetoothServerSocket? = null
    private var gatt: BluetoothGattServer? = null
    private var advertiser: BluetoothLeAdvertiser? = null
    private var advertisement: AdvertiseCallback? = null
    private var advertising = false
    private var protectedMode = false
    private var psm = 0
    private var error: String? = null
    private var host: BleLinkHost? = null
    private var centralScheduler: BleThreadScheduler? = null
    private val wish = BleWish(::startRadio, ::stopRadio) { listener != null }
    private var adapterReceiverRegistered = false
    private val adapterReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            if (intent.action != BluetoothAdapter.ACTION_STATE_CHANGED) return
            when (intent.getIntExtra(BluetoothAdapter.EXTRA_STATE, -1)) {
                BluetoothAdapter.STATE_TURNING_OFF, BluetoothAdapter.STATE_OFF ->
                    synchronized(lock) { wish.switchedOff()?.let { error = it } }
                // A start asks the Bluetooth service several times, so it stays off the main thread.
                BluetoothAdapter.STATE_ON -> thread(name = "pathweft-ble-resume", isDaemon = true) {
                    synchronized(lock) { wish.resume()?.let { error = it } }
                }
            }
        }
    }

    fun status(): JSONObject = synchronized(lock) {
        val currentHost = host
        val centralStatus = currentHost?.let { runCatching { it.currentCentral()?.status() }.getOrNull() }
        val links = currentHost?.let { runCatching { it.table.snapshot() }.getOrDefault(emptyList()) }
            ?: emptyList()
        val dialled = centralStatus?.dialled
            ?: (currentHost?.budgets?.used(BleLinkBudgets.Origin.DIALLED) ?: 0)
        bleStatusJson(
            listening = listener != null,
            advertising = advertising,
            psm = psm,
            protectedMode = protectedMode,
            error = error,
            links = links,
            central = centralStatus,
            dialled = dialled,
            limits = currentHost?.limits ?: limits(),
        )
    }

    /** What happened to the links lately (E-100). Only the debug control asks for it. */
    fun trace(): JSONObject = trace.json()

    /** Whether the owner started Bluetooth and has not stopped it since. It may be waiting for Bluetooth to be on. */
    fun wanted(): Boolean = synchronized(lock) { wish.wanted != null }

    /**
     * Listen until [stop], also after Bluetooth was switched off and on. With [again], after a restart of the network,
     * this may also wait for Bluetooth; otherwise a problem is thrown for the owner to see.
     */
    fun listen(request: BleStart, again: Boolean = false): JSONObject = synchronized(lock) {
        when (val mode = request.mode) {
            is BleLinkMode.Legacy -> require(mode.nodePort in 1..65535)
            is BleLinkMode.Protected -> {
                require(mode.adapterSocketPath.isNotBlank()) { "adapter_socket path must not be blank" }
                mode.expectedPeer?.let { BleRawPipeBridge.validateExpectedPeer(it) }
            }
        }
        if (listener != null) {
            check(protectedMode == (request.mode is BleLinkMode.Protected)) {
                "Stop Bluetooth before changing link protection mode"
            }
            return@synchronized status()
        }
        registerAdapterReceiver()
        try {
            if (again) wish.renew(request)?.let { error = it } else wish.begin(request)
        } finally {
            if (wish.wanted == null) unregisterAdapterReceiver()
        }
        status()
    }

    private fun startRadio(request: BleStart) {
        if (Build.VERSION.SDK_INT < 29) error("Bluetooth links need Android 10 or later")
        val mode = request.mode
        val centralRequested = request.central && mode is BleLinkMode.Protected && Build.VERSION.SDK_INT >= 31
        for (permission in BlePermissions.transport(Build.VERSION.SDK_INT, centralRequested)) {
            check(context.checkSelfPermission(permission) == PackageManager.PERMISSION_GRANTED) {
                "Allow Nearby devices for Bluetooth first"
            }
        }
        val manager = context.getSystemService(BluetoothManager::class.java)
        val adapter = checkNotNull(manager.adapter) { "No Bluetooth adapter" }
        if (!adapter.isEnabled) throw BluetoothOff()
        val le = checkNotNull(adapter.bluetoothLeAdvertiser) { "Bluetooth advertising is unavailable" }
        val wanted = limits()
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
        val server = adapter.listenUsingInsecureL2capChannel()
        val generation = ++epoch
        listener = server
        protectedMode = mode is BleLinkMode.Protected
        psm = server.psm
        error = null
        val channelBytes = byteArrayOf((psm and 255).toByte(), (psm shr 8).toByte())
        try {
            val callback = object : AdvertiseCallback() {
                override fun onStartSuccess(settings: AdvertiseSettings) = synchronized(lock) {
                    if (generation == epoch) advertising = true
                }
                override fun onStartFailure(errorCode: Int) {
                    TestingTelemetry.recordBleError("adv_$errorCode") // testing telemetry (D-118)
                    fail(generation, "Bluetooth advertising failed ($errorCode)")
                }
            }
            advertiser = le
            advertisement = callback
            val gattCallback = object : BluetoothGattServerCallback() {
                override fun onServiceAdded(status: Int, service: BluetoothGattService) {
                    synchronized(lock) {
                        if (generation != epoch) return
                        if (status != BluetoothGatt.GATT_SUCCESS) { fail(generation, "Bluetooth service registration failed ($status)"); return }
                        // Keep each legacy packet below 31 bytes. The service UUID
                        // is in the main packet; its channel data is in the scan response.
                        val data = AdvertiseData.Builder().addServiceUuid(ParcelUuid(serviceUuid)).build()
                        val response = AdvertiseData.Builder().addServiceData(ParcelUuid(serviceUuid), channelBytes).build()
                        try {
                            le.startAdvertising(AdvertiseSettings.Builder().setConnectable(true)
                                .setAdvertiseMode(AdvertiseSettings.ADVERTISE_MODE_LOW_LATENCY).build(), data, response, callback)
                        } catch (failure: Exception) { fail(generation, failure.message ?: "Bluetooth advertising failed") }
                    }
                }
                override fun onCharacteristicReadRequest(device: BluetoothDevice, requestId: Int, offset: Int, characteristic: BluetoothGattCharacteristic) {
                    synchronized(lock) {
                        if (generation != epoch) return
                        val valid = characteristic.uuid == PSM_CHARACTERISTIC && offset in 0..channelBytes.size
                        gatt?.sendResponse(device, requestId,
                            if (valid) BluetoothGatt.GATT_SUCCESS else BluetoothGatt.GATT_INVALID_OFFSET,
                            offset, if (valid) channelBytes.copyOfRange(offset, channelBytes.size) else null)
                    }
                }
            }
            val service = BluetoothGattService(serviceUuid, BluetoothGattService.SERVICE_TYPE_PRIMARY)
            service.addCharacteristic(BluetoothGattCharacteristic(PSM_CHARACTERISTIC,
                BluetoothGattCharacteristic.PROPERTY_READ, BluetoothGattCharacteristic.PERMISSION_READ))
            gatt = checkNotNull(manager.openGattServer(context, gattCallback)) { "Could not open Bluetooth service" }
            check(gatt!!.addService(service)) { "Could not register Bluetooth service" }
            if (centralRequested) {
                val protected = mode as BleLinkMode.Protected
                val scheduler = BleThreadScheduler()
                centralScheduler = scheduler
                val centralInstance = BleCentral(
                    ownPsm = psm,
                    linkTable = activeHost.table,
                    budgets = activeHost.budgets,
                    adapterSocketPath = protected.adapterSocketPath,
                    scanner = AndroidBleScanner(adapter, serviceUuid),
                    dialer = BleL2capDialer(AndroidBleL2capConnector(adapter), scheduler),
                    scheduler = scheduler,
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
            thread(name = "pathweft-ble-listen", isDaemon = true) {
                try {
                    while (true) {
                        val socket = server.accept()
                        val radio = AndroidBleRadioSocket(socket)
                        attachAccepted(radio, generation, mode, activeHost)
                    }
                } catch (failure: Exception) { fail(generation, failure.message ?: "Bluetooth listener stopped") }
            }
        } catch (failure: Exception) { stopRadio(); throw failure }
    }

    /**
     * Attaches a socket the accept loop received. The host reports an accepted link to the policy
     * only after the table claims a seat, and refuses it without touching the policy otherwise.
     */
    private fun attachAccepted(
        socket: BleRadioSocket, generation: Long, mode: BleLinkMode, host: BleLinkHost,
    ): Boolean = synchronized(lock) {
        if (generation != epoch) {
            runCatching { socket.close() }
            return@synchronized false
        }
        when (val result = host.attachAccepted(socket, mode)) {
            is BleLinkTable.AttachResult.Opened -> {
                TestingTelemetry.recordBleAccepted(host.budgets.total()) // testing telemetry (D-118)
                true
            }
            is BleLinkTable.AttachResult.Refused -> {
                if (result.error != null) error = result.error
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

    private fun fail(generation: Long, message: String) = synchronized(lock) {
        if (generation == epoch) { stopRadio(); error = message }
    }

    fun stop() = synchronized(lock) {
        unregisterAdapterReceiver()
        wish.end()
        error = null
    }

    private fun stopRadio() {
        ++epoch // Late callbacks from an older session cannot affect a new one.
        host?.shutdown()
        centralScheduler?.close()
        centralScheduler = null
        advertising = false
        protectedMode = false
        advertisement?.let { callback -> runCatching { advertiser?.stopAdvertising(callback) } }
        advertisement = null
        advertiser = null
        runCatching { gatt?.close() }; gatt = null
        runCatching { listener?.close() }; listener = null
        psm = 0
    }
}
