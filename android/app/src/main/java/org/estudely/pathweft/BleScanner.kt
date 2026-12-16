package org.estudely.pathweft

import android.annotation.SuppressLint
import android.bluetooth.BluetoothAdapter
import android.bluetooth.le.BluetoothLeScanner
import android.bluetooth.le.ScanCallback
import android.bluetooth.le.ScanFilter
import android.bluetooth.le.ScanResult
import android.bluetooth.le.ScanSettings
import android.os.ParcelUuid
import java.util.UUID

/**
 * One filtered, active LE scan for the Pathweft service (design E-40 section 3). The interface
 * lets the JVM tests use a fake scanner; [AndroidBleScanner] holds the Android calls.
 */
internal interface BleScanner : BleScanControl {
    /** Delivered once per usable, connectable Pathweft advertisement. */
    var onSighting: ((BleSighting) -> Unit)?
    /** An asynchronous scan failure (`ScanCallback.onScanFailed`). */
    var onFailure: ((Int) -> Unit)?
}

@SuppressLint("MissingPermission") // BleTransport checks BLUETOOTH_SCAN before the central starts.
internal class AndroidBleScanner(
    private val adapter: BluetoothAdapter,
    private val serviceUuid: UUID = BleTransport.SERVICE,
) : BleScanner {
    @Volatile override var onSighting: ((BleSighting) -> Unit)? = null
    @Volatile override var onFailure: ((Int) -> Unit)? = null
    private val lock = Any()
    private var generation = 0L
    private var scanner: BluetoothLeScanner? = null
    private var callback: ScanCallback? = null

    override fun start(mode: BleScanMode) {
        val le = checkNotNull(adapter.bluetoothLeScanner) { "Bluetooth scanning is unavailable" }
        // Active scanning (which receives scan responses) is the API's default; setScanType was
        // only added in API 36.1 and would throw NoSuchMethodError on Android 12-15.
        val settings = ScanSettings.Builder()
            .setScanMode(when (mode) {
                BleScanMode.BALANCED -> ScanSettings.SCAN_MODE_BALANCED
                BleScanMode.LOW_POWER -> ScanSettings.SCAN_MODE_LOW_POWER
            })
            .build()
        val filter = ScanFilter.Builder().setServiceUuid(ParcelUuid(serviceUuid)).build()
        synchronized(lock) {
            check(callback == null) { "Bluetooth scan already running" }
            val scanGeneration = ++generation
            val cb = object : ScanCallback() {
                override fun onScanResult(callbackType: Int, result: ScanResult) {
                    val listener = synchronized(lock) {
                        if (generation == scanGeneration) onSighting else null
                    } ?: return
                    try {
                        if (!result.isConnectable) return
                        val record = result.scanRecord
                        val parsed = BleAdvertisement.parse(
                            record?.getServiceData(ParcelUuid(serviceUuid)),
                            record?.deviceName,
                        ) ?: return
                        val address = result.device.address
                        listener(BleSighting(address, parsed.psm, parsed.computer))
                    } catch (_: Exception) {
                        // One bad scan result must not stop the scan or end the transport.
                    }
                }

                override fun onScanFailed(errorCode: Int) {
                    val failureListener: ((Int) -> Unit)? = synchronized(lock) {
                        if (generation != scanGeneration) {
                            null
                        } else {
                            generation++
                            scanner = null
                            callback = null
                            onFailure
                        }
                    }
                    failureListener?.invoke(errorCode)
                }
            }
            scanner = le
            callback = cb
            try {
                le.startScan(listOf(filter), settings, cb)
            } catch (failure: Exception) {
                if (generation == scanGeneration) {
                    generation++
                    scanner = null
                    callback = null
                }
                throw failure
            }
        }
    }

    override fun stop() {
        val active = synchronized(lock) {
            generation++
            val le = scanner
            val cb = callback
            scanner = null
            callback = null
            if (le != null && cb != null) le to cb else null
        }
        active?.let { (le, cb) -> runCatching { le.stopScan(cb) } }
    }
}
