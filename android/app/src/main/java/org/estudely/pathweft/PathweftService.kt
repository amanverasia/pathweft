package org.estudely.pathweft

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.util.Log
import org.json.JSONObject

class PathweftService : Service() {
    companion object {
        @Volatile var active = false; private set
        /** Sent by the boot receiver: start the network again if the owner wants it (E-54). */
        const val RESTORE = "org.estudely.pathweft.RESTORE"
        /** Set by the Network screen's switch: listen over Bluetooth as soon as the network runs; [WITH_CENTRAL] says whether to look for others too. */
        const val WITH_BLUETOOTH = "bluetooth"
        const val WITH_CENTRAL = "central"
        private const val OFF = 2

        /** The owner stops Pathweft for good: nothing starts by itself afterwards. */
        fun stopForGood(context: Context) {
            NodeController.initialize(context)
            NodeController.stopWanted()
            context.stopService(Intent(context, PathweftService::class.java))
            context.getSystemService(NotificationManager::class.java).cancel(OFF)
        }

        /** Pathweft is wanted but could not start. One quiet notice, no loop: a tap opens the app, which tries again. */
        fun notifyOff(context: Context, termsChanged: Boolean = false) {
            val manager = context.getSystemService(NotificationManager::class.java)
            manager.createNotificationChannel(NotificationChannel("off", "Pathweft is off", NotificationManager.IMPORTANCE_LOW))
            val open = PendingIntent.getActivity(context, 0, Intent(context, MainActivity::class.java), PendingIntent.FLAG_IMMUTABLE)
            val text = if (termsChanged) {
                "The terms have changed. Tap to read them and agree, then messages arrive again."
            } else {
                "Messages do not arrive. Tap to open Pathweft and start it again."
            }
            val builder = Notification.Builder(context, "off").setSmallIcon(R.drawable.ic_pathweft)
                .setContentTitle("Pathweft is off").setContentText(text)
                .setContentIntent(open).setAutoCancel(true)
            if (termsChanged) builder.setStyle(Notification.BigTextStyle().bigText(text))
            manager.notify(OFF, builder.build())
        }
    }
    /** Android refused to run this service in the foreground (it was started from the background). */
    private var refused = false
    private val handler = Handler(Looper.getMainLooper())
    private val poll = object : Runnable {
        override fun run() {
            NodeController.poll()
            NearbyStart.sendNow() // daylight saving changes the offset with no broadcast
            TestingTelemetry.flushIfDue(this@PathweftService) // testing telemetry (D-118)
            handler.postDelayed(this, 500)
        }
    }
    private var watchingClock = false
    private val clockChanged = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            if (intent.action == android.os.PowerManager.ACTION_DEVICE_IDLE_MODE_CHANGED) {
                if (getSystemService(android.os.PowerManager::class.java)?.isDeviceIdleMode == true) TestingTelemetry.recordDozeEntry() // testing telemetry (D-118)
                return
            }
            NodeController.checkAsk("check_device", DeliveryCheck.deviceValues()) {}
            NearbyStart.sendNow() // the new time zone reaches Nearby's day keys at once too
        }
    }
    override fun onCreate() {
        super.onCreate()
        TestingTelemetry.installCrashHandler(this) // testing telemetry (D-118)
        NodeController.initialize(this)
        val manager = getSystemService(NotificationManager::class.java)
        manager.createNotificationChannel(NotificationChannel("network", "Pathweft network", NotificationManager.IMPORTANCE_LOW))
        val open = PendingIntent.getActivity(this, 0, Intent(this, MainActivity::class.java), PendingIntent.FLAG_IMMUTABLE)
        val stop = PendingIntent.getService(this, 1, Intent(this, PathweftService::class.java).setAction("STOP"), PendingIntent.FLAG_IMMUTABLE)
        val notification = Notification.Builder(this, "network").setSmallIcon(R.drawable.ic_pathweft)
            .setContentTitle("Pathweft is on").setContentText("Messages can arrive.")
            .setContentIntent(open).setOngoing(true).addAction(Notification.Action.Builder(null, "Stop", stop).build()).build()
        try {
            if (Build.VERSION.SDK_INT >= 29) startForeground(1, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE)
            else startForeground(1, notification)
        } catch (failure: Exception) { // Since Android 12 it may refuse after a start from the background.
            refused = true
            if (Terms.agreed(this)) TestingTelemetry.recordFgsRefused(this, failure.javaClass.simpleName) // testing telemetry (D-118)
            Log.w("Pathweft", "Android did not allow the foreground service: $failure")
            return
        }
        manager.cancel(OFF)
        // delivery check (E-101): a new time zone or clock reaches the running node at once.
        registerReceiver(clockChanged, IntentFilter(Intent.ACTION_TIMEZONE_CHANGED).apply {
            addAction(Intent.ACTION_TIME_CHANGED)
            addAction(android.os.PowerManager.ACTION_DEVICE_IDLE_MODE_CHANGED) // testing telemetry (D-118)
        })
        watchingClock = true
        active = true
        handler.post(poll)
    }
    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        // No intent: Android brought the service back after it ended the process.
        val restoring = intent == null || intent.action == RESTORE
        Log.i("Pathweft", "service started: ${if (intent == null) "brought back by Android" else intent.action ?: "started by the app"}")
        when {
            intent?.action == "STOP" -> { NodeController.stopWanted(); stopSelf() }
            // Every start comes here, also after a reboot, an update or when Android brings the service back. Without
            // agreement to the current terms nothing runs; the wish stays, and agreeing starts it again (Terms.kt).
            !Terms.agreed(this) -> {
                // A start by itself after an update, with only an earlier agreement to fall
                // back on: one notice says why nothing arrives. Starts by the app stay silent.
                if (restoring && Terms.agreedToOlder(this)) notifyOff(this, termsChanged = true)
                stopSelf()
            }
            refused || (restoring && !NodeController.networkWanted(this)) -> {
                // Not for a start by itself that is no longer wanted (the owner stopped it meanwhile): the notice's tap
                // would open an app that starts nothing.
                if (refused && (!restoring || NodeController.networkWanted(this))) {
                    notifyOff(this)
                } else if (restoring && !NodeController.networkWanted(this)) {
                    // Agreed to the current terms (past the gate above) but the network is not
                    // wanted: a leftover terms-changed notice has nothing left to say.
                    getSystemService(NotificationManager::class.java).cancel(OFF)
                }
                stopSelf()
            }
            else -> {
                val bluetooth = intent?.getBooleanExtra(WITH_BLUETOOTH, false) == true
                val central = intent?.getBooleanExtra(WITH_CENTRAL, false) == true
                NodeController.submit("start") { response ->
                    if (!response.optBoolean("ok")) {
                        TestingTelemetry.recordNodeStartFailed(this, TestingTelemetry.classifyStartError(response.optString("error", ""))) // testing telemetry (D-118)
                        // Not when the owner stopped it while this start was still waiting.
                        if (restoring && NodeController.networkWanted(this)) notifyOff(this)
                        stopSelf()
                    } else {
                        // delivery check (D-94)
                        DeliveryCheck.serviceStarted(this) // testing telemetry (D-118)
                        // iroh trial (D-97)
                        DirectCheck.serviceStarted()
                        // D-122: internet chat turns on by itself once. Only asked here, after the terms were agreed to,
                        // unless the owner already turned it off before the first start (E-125).
                        // It saves to disk and does not wait for a network; the next start asks again if it failed.
                        CheckPrefs.init(this)
                        if (!CheckPrefs.isInternetOffByChoice()) {
                            NodeController.internetAsk("internet_default_on") {}
                        }
                        if (bluetooth) {
                            // A refusal shows on the screen, as the state of Bluetooth.
                            try { NodeController.submit("ble_start", JSONObject().put("central", central).put("wait", true)) }
                            catch (_: java.util.concurrent.RejectedExecutionException) { }
                        }
                    }
                }
            }
        }
        return START_STICKY
    }
    override fun onDestroy() {
        handler.removeCallbacks(poll)
        if (watchingClock) unregisterReceiver(clockChanged)
        watchingClock = false
        // delivery check (D-94)
        DeliveryCheck.serviceStopped()
        // The wish stays: onDestroy also runs when the node could not start, and the owner's stops clear it before.
        NodeController.submit("stop")
        active = false
        stopForeground(STOP_FOREGROUND_REMOVE)
        super.onDestroy()
    }
    override fun onBind(intent: Intent?): IBinder? = null
}
