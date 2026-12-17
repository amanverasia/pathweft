package org.estudely.pathweft

import android.annotation.SuppressLint
import android.content.Context
import android.os.SystemClock
import android.provider.Settings
import kotlin.math.abs

/**
 * The switch "Start by itself" of the Settings place. On (the default, as E-54 and D-55 built it): what the owner
 * switched on comes back by itself after the phone restarts. Off: after a restart of the phone it does not, and the
 * owner switches Pathweft on again. Either way, what the owner left running comes back after an update and when
 * Android brings the app back, because neither is the owner's choice and both happen without a word.
 *
 * It works by forgetting. In the first process after a restart of the phone, with the switch off, what the owner had
 * switched on is forgotten before anything reads it, as if the owner had stopped it ([NodeController] calls
 * [forgetAfterRestart] where it reads it). So every start by itself follows the same rule: the boot receiver, an update,
 * Android bringing the service back, the app opening and agreeing to new terms.
 */
internal object StartByItself {
    /** How far the clock may move before a boot without Android's count counts as a new one. */
    const val SLACK_MS = 5 * 60_000L

    private fun preferences(context: Context) = context.getSharedPreferences("start_by_itself", Context.MODE_PRIVATE)

    fun on(context: Context): Boolean = preferences(context).getBoolean("on", true)

    /** Saves the choice; false when it did not reach the disk. It counts from the next restart of the phone. */
    @SuppressLint("ApplySharedPref") // The choice must be on the disk before a restart can read it.
    fun set(context: Context, on: Boolean): Boolean = preferences(context).edit().putBoolean("on", on).commit()

    /** A boot of the phone: Android's count of boots (-1 where Android does not say) and when it began by the clock. */
    data class Boot(val count: Int, val startedMs: Long)

    /** Whether [now] is a later boot than [saved]. Without both counts, a start more than [SLACK_MS] away by the clock. */
    fun isNewBoot(saved: Boot, now: Boot): Boolean =
        if (saved.count >= 0 && now.count >= 0) saved.count != now.count else abs(saved.startedMs - now.startedMs) > SLACK_MS

    /** Tests only: a boot that is not this one, so that the next process (see [checkAgainForTest]) sees a restart. */
    @Volatile var bootForTest: Boot? = null

    @Volatile private var checked = false

    /** Tests only: check once more, as a new process would. */
    fun checkAgainForTest() { checked = false }

    private fun boot(context: Context): Boot = bootForTest ?: Boot(
        count = try { Settings.Global.getInt(context.contentResolver, Settings.Global.BOOT_COUNT) } catch (_: Exception) { -1 },
        startedMs = System.currentTimeMillis() - SystemClock.elapsedRealtime(),
    )

    /**
     * Once in each process, before what the owner switched on is read: with the switch off, a restart of the phone since
     * the last look forgets it ([forget]). The boot is saved in any case. Nothing is forgotten the first time, when no boot
     * was saved yet (a new installation, or the update that brought this switch).
     */
    @SuppressLint("ApplySharedPref")
    @Synchronized fun forgetAfterRestart(context: Context, forget: () -> Unit) {
        if (checked) return
        checked = true
        val prefs = preferences(context)
        val now = boot(context)
        val saved = if (prefs.contains("boot_ms")) Boot(prefs.getInt("boot_count", -1), prefs.getLong("boot_ms", 0)) else null
        if (saved != null && !isNewBoot(saved, now)) return
        if (saved != null && !on(context)) forget()
        prefs.edit().putInt("boot_count", now.count).putLong("boot_ms", now.startedMs).commit()
    }
}
