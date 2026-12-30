package org.estudely.pathweft

/** E-133: Google Play's own update screen, decided here; Play's Android library lives in UpdatePlay.kt. */

internal const val APP_UPDATE_CHECK_MS = 6L * 60 * 60 * 1000
internal const val APP_UPDATE_IMMEDIATE_PRIORITY = 4

internal enum class UpdateAvailability { NONE, AVAILABLE, IN_PROGRESS }
internal enum class UpdateInstall { NONE, DOWNLOADING, DOWNLOADED, INSTALLING, INSTALLED, FAILED, CANCELED }

internal data class UpdateInfo(
    val versionCode: Int,
    val availability: UpdateAvailability,
    val installStatus: UpdateInstall,
    val priority: Int,
    val immediateAllowed: Boolean,
    val flexibleAllowed: Boolean,
)

internal interface UpdateSource {
    /** Reads Play's update info; null when Play is missing or not installed from Play, or the read failed. */
    fun read(onResult: (UpdateInfo?) -> Unit)
    fun startImmediate(info: UpdateInfo, onResult: (Boolean) -> Unit)
    fun startFlexible(info: UpdateInfo, onResult: (Boolean) -> Unit)
    fun completeUpdate(onResult: (Boolean) -> Unit)
    fun listen(onState: (UpdateInstall) -> Unit)
    fun stopListening()
}

internal interface UpdatePrefs {
    var lastCheckMs: Long
    var flexibleOfferedVersion: Int
    var flexibleVersion: Int
    var readyVersion: Int
    var immediateInProgress: Boolean
}

/** Set while a chat is being written in or the Add a person screen is open: never restart then. */
internal object AppUpdateWork {
    @Volatile var writingMessage = false
    @Volatile var addingPerson = false
    val busy: Boolean get() = writingMessage || addingPerson
}

internal class UpdatePrompt(
    private val source: UpdateSource,
    private val prefs: UpdatePrefs,
    private val now: () -> Long = System::currentTimeMillis,
    private val busy: () -> Boolean = { AppUpdateWork.busy },
    /** The version code of the installed app, to drop a ready row after that update was installed. */
    private val installedVersion: () -> Int = { 0 },
    private val log: (String) -> Unit = {},
    var onRestartReady: (Boolean) -> Unit = {},
) {
    private var active = false
    private var reading = false

    fun onMainResumed() {
        active = true
        // After the offered update was installed, the old ready row must go so a later update can be offered.
        if (prefs.readyVersion > 0 && installedVersion() >= prefs.readyVersion) {
            prefs.readyVersion = 0
            prefs.flexibleVersion = 0
            onRestartReady(false)
        }
        if (prefs.readyVersion > 0) {
            onRestartReady(true)
            return
        }
        if (busy()) return
        // An immediate update may be stalled; check it even inside the six hours so it can be resumed.
        if (prefs.immediateInProgress) {
            readAndAct()
            return
        }
        val last = prefs.lastCheckMs
        if (last > 0 && now() - last < APP_UPDATE_CHECK_MS) return
        readAndAct()
    }

    fun onMainPaused() {
        active = false
    }

    fun restartTapped() {
        if (busy() || prefs.readyVersion <= 0) return
        source.completeUpdate { ok -> if (!ok) log("App update restart not started") }
    }

    fun close() {
        source.stopListening()
    }

    private fun readAndAct() {
        if (reading) return
        reading = true
        prefs.lastCheckMs = now()
        source.read { info ->
            reading = false
            if (info == null) {
                log("App update check unavailable")
                return@read
            }
            if (prefs.readyVersion > 0) {
                if (info.installStatus == UpdateInstall.DOWNLOADED) {
                    onRestartReady(true)
                    return@read
                }
                // Play no longer has the download ready (the update was installed or dropped): forget the row.
                prefs.readyVersion = 0
                prefs.flexibleVersion = 0
                onRestartReady(false)
            }
            if (!active || busy()) return@read
            if (info.installStatus == UpdateInstall.DOWNLOADED) {
                markReady(info.versionCode)
                return@read
            }
            when (info.availability) {
                UpdateAvailability.IN_PROGRESS -> if (info.immediateAllowed) {
                    prefs.immediateInProgress = true
                    source.startImmediate(info) { ok ->
                        prefs.immediateInProgress = false
                        if (!ok) log("App update was not continued")
                    }
                }
                UpdateAvailability.AVAILABLE -> {
                    if (info.priority >= APP_UPDATE_IMMEDIATE_PRIORITY && info.immediateAllowed) {
                        prefs.immediateInProgress = true
                        source.startImmediate(info) { ok ->
                            prefs.immediateInProgress = false
                            if (!ok) log("App update was not started")
                        }
                    } else if (info.flexibleAllowed && prefs.flexibleOfferedVersion != info.versionCode) {
                        prefs.flexibleOfferedVersion = info.versionCode
                        prefs.flexibleVersion = info.versionCode
                        source.listen(::onInstallState)
                        source.startFlexible(info) { ok -> if (!ok) log("App update download not offered") }
                    }
                }
                UpdateAvailability.NONE -> prefs.immediateInProgress = false
            }
        }
    }

    private fun onInstallState(state: UpdateInstall) {
        when (state) {
            UpdateInstall.DOWNLOADED -> {
                val version = prefs.flexibleVersion
                if (version > 0) markReady(version)
            }
            UpdateInstall.FAILED, UpdateInstall.CANCELED -> {
                if (prefs.flexibleVersion > 0) prefs.flexibleVersion = 0
                if (prefs.readyVersion > 0) {
                    prefs.readyVersion = 0
                    onRestartReady(false)
                }
            }
            else -> {}
        }
    }

    private fun markReady(version: Int) {
        if (version <= 0) return
        prefs.readyVersion = version
        if (active && !busy()) onRestartReady(true)
    }
}
