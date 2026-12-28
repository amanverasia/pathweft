package org.estudely.pathweft

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.util.Log

/**
 * After the phone restarted (once its owner unlocked it) or Pathweft was updated, the network runs again if its owner
 * wanted it (E-54, D-55). Android allows a service to start from these two broadcasts; if it does not, or the node does
 * not start, the owner is told once and the wish stays.
 */
class BootReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        if (intent.action != Intent.ACTION_BOOT_COMPLETED && intent.action != Intent.ACTION_MY_PACKAGE_REPLACED) return
        val wanted = NodeController.networkWanted(context)
        Log.i("Pathweft", "${intent.action}: the network is wanted: $wanted")
        if (!wanted) return
        // After an update to changed terms: nothing starts, but the owner is told once
        // instead of wondering why no messages arrive until the app is opened.
        if (Terms.agreedToOlder(context)) {
            PathweftService.notifyOff(context, termsChanged = true)
            return
        }
        if (!Terms.agreed(context)) return
        try {
            context.startForegroundService(Intent(context, PathweftService::class.java).setAction(PathweftService.RESTORE))
            TestingTelemetry.recordBootRestore() // testing telemetry (D-118)
        } catch (_: Exception) {
            TestingTelemetry.recordBootRefusal() // testing telemetry (D-118)
            PathweftService.notifyOff(context)
        }
    }
}
