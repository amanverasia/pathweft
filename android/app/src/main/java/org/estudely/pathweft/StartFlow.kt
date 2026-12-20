package org.estudely.pathweft

import android.Manifest
import android.app.Activity
import android.app.AlertDialog
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.provider.Settings
import android.widget.Toast
import org.json.JSONObject

/**
 * What the screens that can start Pathweft share: the questions Android needs answered, the older identity, and
 * the start of the network and of Bluetooth. The questions come in this order: local network, notifications,
 * nearby devices. [changed] runs when the screen should look again.
 */
internal class StartFlow(private val activity: Activity, private val changed: () -> Unit) {
    /** Shown instead of the service's last message until the owner acts again. */
    var notice: String? = null
        private set
    /** The owner said no to local network access; the screen offers to ask again. */
    var localNetworkRefused = false
        private set
    private var oldIdentityDialog: AlertDialog? = null
    /** The dialog opens by itself once per detection; afterwards only a button opens it again. */
    private var oldIdentityPrompted = false
    /** Whether a question that is open now belongs to a start with Bluetooth. */
    private var withBluetooth = false
    private var waitForBluetooth = false
    // The questions were asked in this file before the Network screen existed; the answers stay valid.
    private fun preferences() = activity.getSharedPreferences("MainActivity", 0)

    fun setNotice(value: String?) { notice = value }

    /** Android has the permission now, for instance after a visit to its settings: the refusal is out of date. */
    fun clearRefusal() { localNetworkRefused = false }

    /** When this screen last started the service; 0 before. */
    var startedAt = 0L
        private set

    /** The owner started it and the node is not up yet. A few seconds count from the start of the service. */
    fun starting(): Boolean = !NodeController.running && (PathweftService.active || android.os.SystemClock.elapsedRealtime() - startedAt < 3_000)

    /** Call from the screen's onRequestPermissionsResult. True when the answer was one of ours. */
    fun onPermissionResult(code: Int, permissions: Array<out String>, results: IntArray): Boolean {
        when {
            code == NOTIFICATIONS -> startNetwork(withBluetooth)
            code == LOCAL_NETWORK_ASKED && results.firstOrNull() == PackageManager.PERMISSION_GRANTED -> startNetwork(withBluetooth)
            // An empty result means the prompt was interrupted, not refused.
            code == LOCAL_NETWORK_ASKED -> if (results.isNotEmpty()) refused()
            code == NEARBY_WITH_START -> {
                if (missingDirectWifiPermissions().isEmpty()) NodeController.refreshDirectWifi()
                startService(withBluetooth && missingBluetoothPermissions(central = false).isEmpty())
            }
            code == NEARBY && results.isNotEmpty() -> startBluetoothAfterPermission(permissions, results)
            code == NEARBY -> { notice = NEARBY_REFUSED; changed() }
            code == NEARBY_WIFI -> {
                if (missingDirectWifiPermissions().isEmpty()) NodeController.refreshDirectWifi()
                changed()
            }
            else -> return false
        }
        return true
    }

    // The older identity.

    /** The dialog the owner sees for an older single-key identity. "Not now" changes nothing. */
    fun showOldIdentityDialog() {
        if (oldIdentityDialog?.isShowing == true) return
        oldIdentityDialog = AlertDialog.Builder(activity).setTitle(R.string.old_identity_title)
            .setMessage(R.string.old_identity_message)
            .setNegativeButton(R.string.old_identity_not_now, null)
            .setPositiveButton(R.string.old_identity_start_fresh) { _, _ -> startFresh() }.show()
    }

    /** Opens the dialog once when an older identity is found, and again only after it was set aside and came back. */
    fun offerOldIdentity(older: Boolean) {
        if (older && !oldIdentityPrompted) { oldIdentityPrompted = true; showOldIdentityDialog() }
        if (!older) oldIdentityPrompted = false
    }

    private fun startFresh() {
        NodeController.submit("archive_old_identity") { response ->
            activity.runOnUiThread {
                if (response.optBoolean("ok")) {
                    val folder = response.getJSONObject("result").getString("folder")
                    // The result line shows the same text, including any note about app approvals.
                    notice = NodeController.lastMessage
                    Toast.makeText(activity, "Old files set aside in $folder", Toast.LENGTH_LONG).show()
                } else {
                    notice = response.optString("error", "Could not set the older identity aside")
                    Toast.makeText(activity, notice, Toast.LENGTH_LONG).show()
                }
                changed()
            }
        }
    }

    // The network.

    /** With [bluetooth], Bluetooth starts as soon as the network runs, and waits for the phone's Bluetooth if it is off. */
    fun startNetwork(bluetooth: Boolean = false) {
        if (!Terms.agreed(activity)) return // The screen asks first (TermsDialogs.askOnce), and the service checks again.
        if (NodeController.oldIdentity) { showOldIdentityDialog(); return }
        notice = null
        localNetworkRefused = false
        withBluetooth = bluetooth
        if (Build.VERSION.SDK_INT >= 37 && activity.checkSelfPermission(LOCAL_NETWORK) != PackageManager.PERMISSION_GRANTED) {
            if (preferences().getBoolean("localNetworkAsked", false) && !activity.shouldShowRequestPermissionRationale(LOCAL_NETWORK)) {
                showLocalNetworkSettings()
            } else {
                AlertDialog.Builder(activity).setTitle("Allow local connections")
                    .setMessage("Pathweft sends and relays messages by connecting directly to other devices on the same Wi-Fi.\n\n" +
                        "Android calls this \"Nearby devices\" and mentions finding their relative position. " +
                        "Pathweft only uses it to connect to devices on your local network. It does not use your location.")
                    .setNegativeButton("Not now") { _, _ -> refused() }.setOnCancelListener { refused() }
                    .setPositiveButton("Continue") { _, _ ->
                        preferences().edit().putBoolean("localNetworkAsked", true).apply()
                        activity.requestPermissions(arrayOf(LOCAL_NETWORK), LOCAL_NETWORK_ASKED)
                    }.show()
            }
            return
        }
        val preferences = preferences()
        if (Build.VERSION.SDK_INT >= 33 && !preferences.getBoolean("notificationsAsked", false)
            && activity.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED) {
            preferences.edit().putBoolean("notificationsAsked", true).apply()
            activity.requestPermissions(arrayOf(Manifest.permission.POST_NOTIFICATIONS), NOTIFICATIONS); return
        }
        val missingBt = if (bluetooth && !preferences.getBoolean("nearbyAsked", false)) {
            missingBluetoothPermissions()
        } else {
            emptyList()
        }
        val missingWifi = if (!preferences.getBoolean("nearbyWifiAsked", false)) {
            missingDirectWifiPermissions()
        } else {
            emptyList()
        }
        val combined = (missingBt + missingWifi).distinct()
        if (combined.isNotEmpty()) {
            preferences.edit().apply {
                if (missingBt.isNotEmpty()) putBoolean("nearbyAsked", true)
                if (missingWifi.isNotEmpty()) putBoolean("nearbyWifiAsked", true)
            }.apply()
            activity.requestPermissions(combined.toTypedArray(), NEARBY_WITH_START)
            return
        }
        startService(bluetooth && missingBluetoothPermissions(central = false).isEmpty())
    }

    private fun startService(bluetooth: Boolean) {
        val intent = Intent(activity, PathweftService::class.java)
        if (bluetooth && Build.VERSION.SDK_INT >= 29) {
            intent.putExtra(PathweftService.WITH_BLUETOOTH, true)
                .putExtra(PathweftService.WITH_CENTRAL, centralWanted() && isGranted(BlePermissions.SCAN))
        }
        startedAt = android.os.SystemClock.elapsedRealtime()
        activity.startForegroundService(intent)
        changed()
    }

    private fun refused() {
        notice = "Network not started: Pathweft needs local network access (\"Nearby devices\") to connect to other devices."
        localNetworkRefused = true
        changed()
    }

    /** Android stops showing its prompt after repeated refusals; only Settings can grant it then. */
    private fun showLocalNetworkSettings() {
        AlertDialog.Builder(activity).setTitle("Local connections are turned off")
            .setMessage("To start the network, open Settings → Permissions → Nearby devices and choose Allow.")
            .setNegativeButton("Not now") { _, _ -> refused() }.setOnCancelListener { refused() }
            .setPositiveButton("Open settings") { _, _ -> openAppSettings() }.show()
    }

    private fun openAppSettings() =
        activity.startActivity(Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, Uri.fromParts("package", activity.packageName, null)))

    /** The owner stops the network; nothing starts by itself afterwards. */
    fun stopNetwork() = PathweftService.stopForGood(activity)

    // Bluetooth.

    private fun isGranted(permission: String) = activity.checkSelfPermission(permission) == PackageManager.PERMISSION_GRANTED

    /** True when the central would run if its scan permission were granted (E-40, D-49). */
    fun centralWanted(): Boolean =
        BlePermissions.centralSupported(Build.VERSION.SDK_INT) &&
            NodeSwitches.protectedLinks(JSONObject(NodeController.settings())) &&
            NodeController.centralEnabled()

    /** The Bluetooth permissions a start needs and the phone has not granted ([central]: also the one for looking for others). */
    fun missingBluetoothPermissions(central: Boolean = true): List<String> =
        BlePermissions.transport(Build.VERSION.SDK_INT, central && centralWanted()).filter { !isGranted(it) }

    /** Missing Nearby Wi-Fi permission for Direct Wi-Fi on Android 13+ when supported (empty otherwise). */
    fun missingDirectWifiPermissions(): List<String> {
        val pm = activity.packageManager
        return WifiDirectPermissions.nearbyWifi(
            Build.VERSION.SDK_INT,
            pm.hasSystemFeature(PackageManager.FEATURE_WIFI_AWARE),
            pm.hasSystemFeature(PackageManager.FEATURE_WIFI_DIRECT),
        ).filter { !isGranted(it) }
    }

    /** Asks for `NEARBY_WIFI_DEVICES`, or opens App Settings when Android suppresses the prompt. */
    fun allowNearbyWifi() {
        val missing = missingDirectWifiPermissions()
        if (missing.isEmpty()) {
            NodeController.refreshDirectWifi()
            changed()
            return
        }
        val asked = preferences().getBoolean("nearbyWifiAsked", false)
        if (asked && missing.none { activity.shouldShowRequestPermissionRationale(it) }) {
            openAppSettings()
            return
        }
        preferences().edit().putBoolean("nearbyWifiAsked", true).apply()
        activity.requestPermissions(missing.toTypedArray(), NEARBY_WIFI)
    }

    private fun bluetoothPreconditionsMet(): Boolean {
        if (!NodeController.running || !PathweftService.active) {
            Toast.makeText(activity, "Start the network first", Toast.LENGTH_SHORT).show(); return false
        }
        if (Build.VERSION.SDK_INT < 29) {
            Toast.makeText(activity, "Bluetooth links need Android 10 or later", Toast.LENGTH_LONG).show(); return false
        }
        return true
    }

    /** "Listen over Bluetooth". With [wait], a Bluetooth that is switched off is waited for instead of refused. */
    fun startBluetooth(wait: Boolean = false) {
        if (!bluetoothPreconditionsMet()) return
        waitForBluetooth = wait
        val missing = missingBluetoothPermissions()
        if (missing.isNotEmpty()) { activity.requestPermissions(missing.toTypedArray(), NEARBY); return }
        submitBluetooth(centralWanted() && isGranted(BlePermissions.SCAN))
    }

    /** The button "Allow": asks for the missing Bluetooth permissions, or opens Android's page when Android asks no more. */
    fun allowBluetooth() {
        val missing = missingBluetoothPermissions()
        if (missing.isEmpty()) return startBluetooth(wait = true)
        val asked = preferences().getBoolean("nearbyAsked", false)
        if (asked && missing.none { activity.shouldShowRequestPermissionRationale(it) }) return openAppSettings()
        preferences().edit().putBoolean("nearbyAsked", true).apply()
        if (!bluetoothPreconditionsMet()) return
        waitForBluetooth = true
        activity.requestPermissions(missing.toTypedArray(), NEARBY)
    }

    /**
     * Same mode-aware permission set as the request: connect and advertise are required, while
     * a denied scan permission only turns the central off for this start (peripheral still runs).
     */
    private fun startBluetoothAfterPermission(permissions: Array<out String>, results: IntArray) {
        fun granted(permission: String): Boolean {
            val index = permissions.indexOf(permission)
            return if (index >= 0) index < results.size && results[index] == PackageManager.PERMISSION_GRANTED
            else isGranted(permission)
        }
        val wanted = centralWanted()
        val required = BlePermissions.transport(Build.VERSION.SDK_INT, wanted)
        if (required.filter { it != BlePermissions.SCAN }.any { !granted(it) }) {
            notice = NEARBY_REFUSED
            changed()
            return
        }
        if (!bluetoothPreconditionsMet()) return
        submitBluetooth(wanted && BlePermissions.SCAN in required && granted(BlePermissions.SCAN))
    }

    private fun submitBluetooth(central: Boolean) {
        try {
            NodeController.submit("ble_start", JSONObject().put("central", central).put("wait", waitForBluetooth))
        } catch (_: java.util.concurrent.RejectedExecutionException) {
            Toast.makeText(activity, "Pathweft is busy. Try again.", Toast.LENGTH_SHORT).show()
        }
    }

    companion object {
        const val LOCAL_NETWORK = "android.permission.ACCESS_LOCAL_NETWORK"
        // The numbers 40, 41 and 42 are the ones the main screen used before.
        private const val LOCAL_NETWORK_ASKED = 40
        private const val NOTIFICATIONS = 41
        private const val NEARBY = 42
        private const val NEARBY_WITH_START = 44
        private const val NEARBY_WIFI = 45
        private const val NEARBY_REFUSED = "Bluetooth not started: allow Nearby devices in app permissions."
    }
}
