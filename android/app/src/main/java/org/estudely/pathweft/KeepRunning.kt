package org.estudely.pathweft

import android.annotation.SuppressLint
import android.app.Activity
import android.app.ActivityManager
import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.content.SharedPreferences
import android.net.Uri
import android.os.Build
import android.os.PowerManager
import android.provider.Settings

/**
 * What Android says about Pathweft in the background, and the way to its battery page.
 *
 * E-147 (D-149): after the first contact, while Android may still pause Pathweft, [KeepRunningAsk] shows
 * Android's own one-tap question once per install. The Settings row stays the way to change it later.
 * The choice of state, the decision to ask and the fallback between the two settings pages are plain
 * functions, checked on the JVM.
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

/**
 * E-147 (D-149): Android's own one-tap question to let Pathweft keep running, asked once per install after the
 * first contact. The flag is an ordinary preference and survives an app update (and SavedState's clean break);
 * only the attempt and the preference touch Android, so the decision itself is checked on the JVM.
 */
internal object KeepRunningAsk {
    const val PREF = "keep_running"
    const val ASKED = "asked"
    const val ACTION_REQUEST = "android.settings.REQUEST_IGNORE_BATTERY_OPTIMIZATIONS"

    /** The pages Pathweft can show; only the main screen and a personal chat may carry the question. */
    enum class Screen { MAIN, CHAT, ADD_PERSON, INVITE, SCAN, PHOTO, BEFORE_YOU_START, OTHER }

    data class Conditions(
        val contacts: Int,
        val state: KeepRunningState,
        val askedBefore: Boolean,
        val networkOn: Boolean,
        val appInFront: Boolean,
        val screen: Screen,
        val dialogInFront: Boolean,
        val addingPerson: Boolean,
    )

    /** True only while Android may pause Pathweft and every "never ask" rule allows it. */
    fun shouldAsk(c: Conditions): Boolean =
        c.contacts > 0 &&
            c.state == KeepRunningState.MAY_PAUSE &&
            !c.askedBefore &&
            c.networkOn &&
            c.appInFront &&
            !c.dialogInFront &&
            !c.addingPerson &&
            (c.screen == Screen.MAIN || c.screen == Screen.CHAT)

    fun asked(prefs: SharedPreferences): Boolean = prefs.getBoolean(ASKED, false)

    @SuppressLint("ApplySharedPref") // Asked once per install: must be on disk before the process can end.
    fun markAsked(prefs: SharedPreferences) {
        prefs.edit().putBoolean(ASKED, true).commit()
    }

    fun asked(context: Context): Boolean = asked(context.getSharedPreferences(PREF, Context.MODE_PRIVATE))

    fun markAsked(context: Context) = markAsked(context.getSharedPreferences(PREF, Context.MODE_PRIVATE))

    /**
     * Runs [start] and then [mark] after every real attempt: a started question and "no page handles it"
     * both count as asked, so it is never retried. False when [start] did not open anything; never throws.
     */
    fun attempt(start: () -> Unit, mark: () -> Unit): Boolean {
        val started = try {
            start()
            true
        } catch (_: ActivityNotFoundException) {
            false
        } catch (_: SecurityException) {
            false
        } catch (_: Exception) {
            false
        }
        mark()
        return started
    }

    /** Applies [shouldAsk] and [attempt] together; false when the rules did not ask, so nothing was marked. */
    fun askOnce(conditions: Conditions, start: () -> Unit, mark: () -> Unit): Boolean {
        if (!shouldAsk(conditions)) return false
        return attempt(start, mark)
    }

    /** Pages whose open state D-142 already tracks, plus the Add a person flow: never ask over them. */
    fun otherPageInFront(): Boolean = AppUpdateWork.addingPerson ||
        InviteOpenActivity.visibleContact != null ||
        InternetRequestsActivity.visibleContact != null ||
        FinishConnectingActivity.visibleContacts.isNotEmpty()

    /**
     * Messages arrive over Bluetooth and Wi-Fi from nearby phones and without Google's push service,
     * so Doze breaks the core function.
     */
    @SuppressLint("BatteryLife")
    fun maybeAsk(activity: Activity, conditions: Conditions) {
        askOnce(
            conditions,
            start = {
                activity.startActivity(Intent(Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS,
                    Uri.fromParts("package", activity.packageName, null)))
            },
            mark = { markAsked(activity) },
        )
    }
}
