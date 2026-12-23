package org.estudely.pathweft

import android.app.ActivityManager
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.PowerManager

/**
 * What Android says about Pathweft in the background, and the way to its battery page.
 *
 * No permission is asked for and nothing is requested from Android: the owner chooses in Android's own pages.
 * The choice of state and the fallback between the two settings pages are plain functions, checked on the JVM.
 */
internal object KeepRunning {
    /** The details page of our own package (`Settings.ACTION_APPLICATION_DETAILS_SETTINGS`). */
    const val ACTION_DETAILS = "android.settings.APPLICATION_DETAILS_SETTINGS"
    /** The battery optimisation list (`Settings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS`). */
    const val ACTION_BATTERY_LIST = "android.settings.IGNORE_BATTERY_OPTIMIZATION_SETTINGS"
    /** The pages `openSettings` tries, in order: our own details page, then the battery optimisation list. */
    val SETTINGS_ACTIONS = listOf(ACTION_DETAILS, ACTION_BATTERY_LIST)

    /** Android stops it in the background first; only then does the battery optimisation list matter. */
    fun choose(backgroundRestricted: Boolean, ignoringBatteryOptimizations: Boolean): KeepRunningState = when {
        backgroundRestricted -> KeepRunningState.BACKGROUND_RESTRICTED
        !ignoringBatteryOptimizations -> KeepRunningState.MAY_PAUSE
        else -> KeepRunningState.ALLOWED
    }

    /**
     * UNKNOWN whenever Android cannot be read: never claim all is well when it is not known. A known
     * "restricted" answer wins at once: the battery list is not even read, so its failing cannot change it.
     */
    fun readState(backgroundRestricted: () -> Boolean, ignoringBatteryOptimizations: () -> Boolean): KeepRunningState =
        try {
            if (backgroundRestricted()) KeepRunningState.BACKGROUND_RESTRICTED
            else choose(false, ignoringBatteryOptimizations())
        } catch (_: Exception) {
            KeepRunningState.UNKNOWN
        }

    /** "Unrestricted" exists since Android 12 (API 31); older Android says "Don't optimize" instead. */
    fun dialogMessage(sdkInt: Int, allowed: Boolean): SettingsMsg = when {
        allowed -> SettingsMsg.KEEP_RUNNING_DIALOG_ALLOWED
        sdkInt >= 31 -> SettingsMsg.KEEP_RUNNING_DIALOG
        else -> SettingsMsg.KEEP_RUNNING_DIALOG_LEGACY
    }

    fun read(context: Context): KeepRunningState = readState(
        {
            // isBackgroundRestricted exists since Android 9 (API 28); before that Android has no such stop.
            if (Build.VERSION.SDK_INT >= 28) {
                context.getSystemService(ActivityManager::class.java)?.isBackgroundRestricted
                    ?: throw IllegalStateException("no activity manager")
            } else {
                false
            }
        },
        {
            context.getSystemService(PowerManager::class.java)?.isIgnoringBatteryOptimizations(context.packageName)
                ?: throw IllegalStateException("no power manager")
        },
    )

    /** Tries each page in turn until one opens; false when none does. */
    fun openFirst(actions: List<String>, start: (String) -> Unit): Boolean {
        for (action in actions) {
            try {
                start(action)
                return true
            } catch (_: Exception) {
                // No activity handles this page (or Android refused it): try the next one.
            }
        }
        return false
    }

    /** Our own details page first, then the battery optimisation list. False when neither opens. */
    fun openSettings(context: Context): Boolean = openFirst(SETTINGS_ACTIONS) { action ->
        val intent = if (action == ACTION_DETAILS) {
            Intent(action, Uri.fromParts("package", context.packageName, null))
        } else {
            Intent(action)
        }
        context.startActivity(intent)
    }
}
