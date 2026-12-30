package org.estudely.pathweft

import android.app.Activity
import android.content.Context
import android.os.Build
import android.util.Log
import com.google.android.play.core.appupdate.AppUpdateInfo
import com.google.android.play.core.appupdate.AppUpdateManager
import com.google.android.play.core.appupdate.AppUpdateManagerFactory
import com.google.android.play.core.appupdate.AppUpdateOptions
import com.google.android.play.core.install.InstallStateUpdatedListener
import com.google.android.play.core.install.model.AppUpdateType
import com.google.android.play.core.install.model.InstallStatus
import com.google.android.play.core.install.model.UpdateAvailability as PlayUpdateAvailability

/** E-133: the one Play update check of the app, only ever asked from the main screen. */
internal object AppUpdate {
    private var prompt: UpdatePrompt? = null
    private var source: PlayUpdateSource? = null

    @Synchronized fun prompt(context: Context): UpdatePrompt {
        prompt?.let { return it }
        val app = context.applicationContext
        val play = PlayUpdateSource(app)
        val installed = installedVersionCode(app)
        return UpdatePrompt(play, SharedUpdatePrefs(app), installedVersion = { installed },
            log = { message -> Log.i("Pathweft", message) })
            .also { prompt = it; source = play }
    }

    fun setActivity(activity: Activity?) {
        source?.activity = activity
    }
}

private fun installedVersionCode(context: Context): Int = try {
    val info = context.packageManager.getPackageInfo(context.packageName, 0)
    if (Build.VERSION.SDK_INT >= 28) info.longVersionCode.toInt() else @Suppress("DEPRECATION") info.versionCode
} catch (_: Exception) {
    0
}

private class SharedUpdatePrefs(context: Context) : UpdatePrefs {
    private val prefs = context.getSharedPreferences("app_update", Context.MODE_PRIVATE)

    override var lastCheckMs: Long
        get() = prefs.getLong("last_check_ms", 0L)
        set(value) { prefs.edit().putLong("last_check_ms", value).apply() }

    override var flexibleOfferedVersion: Int
        get() = prefs.getInt("flexible_offered_version", 0)
        set(value) { prefs.edit().putInt("flexible_offered_version", value).apply() }

    override var flexibleVersion: Int
        get() = prefs.getInt("flexible_version", 0)
        set(value) { prefs.edit().putInt("flexible_version", value).apply() }

    override var readyVersion: Int
        get() = prefs.getInt("ready_version", 0)
        set(value) { prefs.edit().putInt("ready_version", value).apply() }

    override var immediateInProgress: Boolean
        get() = prefs.getBoolean("immediate_in_progress", false)
        set(value) { prefs.edit().putBoolean("immediate_in_progress", value).apply() }
}

private class PlayUpdateSource(private val context: Context) : UpdateSource {
    var activity: Activity? = null
    private val manager: AppUpdateManager? = try {
        AppUpdateManagerFactory.create(context)
    } catch (_: Throwable) {
        null
    }
    private var last: AppUpdateInfo? = null
    private var listener: InstallStateUpdatedListener? = null
    private var onState: ((UpdateInstall) -> Unit)? = null

    override fun read(onResult: (UpdateInfo?) -> Unit) {
        val manager = manager ?: return onResult(null)
        try {
            manager.appUpdateInfo.addOnCompleteListener { task ->
                val info: AppUpdateInfo? = if (task.isSuccessful) task.result else null
                if (info == null) return@addOnCompleteListener onResult(null)
                last = info
                onResult(map(info))
            }
        } catch (_: Exception) {
            onResult(null)
        }
    }

    override fun startImmediate(info: UpdateInfo, onResult: (Boolean) -> Unit) =
        start(info, AppUpdateType.IMMEDIATE, onResult)

    override fun startFlexible(info: UpdateInfo, onResult: (Boolean) -> Unit) =
        start(info, AppUpdateType.FLEXIBLE, onResult)

    private fun start(info: UpdateInfo, type: Int, onResult: (Boolean) -> Unit) {
        val manager = manager ?: return onResult(false)
        val play = last?.takeIf { it.availableVersionCode() == info.versionCode } ?: return onResult(false)
        val current = activity?.takeIf { !it.isFinishing && !it.isDestroyed } ?: return onResult(false)
        try {
            val options = AppUpdateOptions.newBuilder(type).build()
            manager.startUpdateFlow(play, current, options).addOnCompleteListener { task ->
                onResult(task.isSuccessful && task.result == Activity.RESULT_OK)
            }
        } catch (_: Exception) {
            onResult(false)
        }
    }

    override fun completeUpdate(onResult: (Boolean) -> Unit) {
        val manager = manager ?: return onResult(false)
        try {
            manager.completeUpdate().addOnCompleteListener { task -> onResult(task.isSuccessful) }
        } catch (_: Exception) {
            onResult(false)
        }
    }

    override fun listen(onState: (UpdateInstall) -> Unit) {
        val manager = manager ?: return
        this.onState = onState
        if (listener != null) return
        val fresh = InstallStateUpdatedListener { state -> this.onState?.invoke(mapInstall(state.installStatus())) }
        try {
            manager.registerListener(fresh)
            listener = fresh
        } catch (_: Exception) {
            this.onState = null
        }
    }

    override fun stopListening() {
        val manager = manager ?: return
        listener?.let { registered -> try { manager.unregisterListener(registered) } catch (_: Exception) { } }
        listener = null
        onState = null
    }

    private fun map(info: AppUpdateInfo): UpdateInfo = UpdateInfo(
        versionCode = info.availableVersionCode(),
        availability = when (info.updateAvailability()) {
            PlayUpdateAvailability.UPDATE_AVAILABLE -> UpdateAvailability.AVAILABLE
            PlayUpdateAvailability.DEVELOPER_TRIGGERED_UPDATE_IN_PROGRESS -> UpdateAvailability.IN_PROGRESS
            else -> UpdateAvailability.NONE
        },
        installStatus = mapInstall(info.installStatus()),
        priority = info.updatePriority(),
        immediateAllowed = info.isUpdateTypeAllowed(AppUpdateType.IMMEDIATE),
        flexibleAllowed = info.isUpdateTypeAllowed(AppUpdateType.FLEXIBLE),
    )

    private fun mapInstall(status: Int): UpdateInstall = when (status) {
        InstallStatus.DOWNLOADED -> UpdateInstall.DOWNLOADED
        InstallStatus.DOWNLOADING, InstallStatus.PENDING -> UpdateInstall.DOWNLOADING
        InstallStatus.INSTALLING -> UpdateInstall.INSTALLING
        InstallStatus.INSTALLED -> UpdateInstall.INSTALLED
        InstallStatus.FAILED -> UpdateInstall.FAILED
        InstallStatus.CANCELED -> UpdateInstall.CANCELED
        else -> UpdateInstall.NONE
    }
}
