package org.estudely.pathweft

/** The two top tabs of Add a person. */
internal enum class AddPersonTab { MY_CODE, SCAN }

/** Camera permission as the Scan tab sees it. */
internal enum class CameraPermission { UNKNOWN, GRANTED, DENIED, BLOCKED }

/** What the Scan tab shows where the camera picture goes. */
internal enum class AddPersonCameraState { OFF, LIVE, NEED_PERMISSION, BLOCKED, MISSING, STOPPED_AFTER_SCAN }

/**
 * The tab and camera state of Add a person, pure Kotlin so the JVM tests can check every change.
 * The own code stays valid across tabs: this only decides what is visible and whether the camera runs.
 */
internal data class AddPersonTabsState(
    val tab: AddPersonTab = AddPersonTab.MY_CODE,
    val resumed: Boolean = false,
    val permission: CameraPermission = CameraPermission.UNKNOWN,
    val cameraPresent: Boolean = true,
    val stoppedAfterRead: Boolean = false,
    val asked: Boolean = false,
) {
    /** True only while the Scan tab shows the live camera picture. */
    val cameraLive: Boolean
        get() = resumed && tab == AddPersonTab.SCAN && permission == CameraPermission.GRANTED &&
            cameraPresent && !stoppedAfterRead

    /** True when the first visit to the Scan tab should ask the camera permission now. */
    val shouldAskNow: Boolean
        get() = resumed && tab == AddPersonTab.SCAN && permission == CameraPermission.UNKNOWN && !asked

    val cameraState: AddPersonCameraState
        get() = when {
            tab != AddPersonTab.SCAN -> AddPersonCameraState.OFF
            !cameraPresent -> AddPersonCameraState.MISSING
            permission == CameraPermission.BLOCKED -> AddPersonCameraState.BLOCKED
            permission == CameraPermission.GRANTED ->
                if (stoppedAfterRead) AddPersonCameraState.STOPPED_AFTER_SCAN
                else if (resumed) AddPersonCameraState.LIVE else AddPersonCameraState.OFF
            else -> AddPersonCameraState.NEED_PERMISSION
        }

    override fun toString(): String =
        "AddPersonTabsState(tab=$tab, resumed=$resumed, permission=$permission, camera=$cameraState, redacted)"
}

internal object AddPersonTabs {
    fun resume(state: AddPersonTabsState): AddPersonTabsState = state.copy(resumed = true)

    fun pause(state: AddPersonTabsState): AddPersonTabsState = state.copy(resumed = false)

    /** One tap changes sides. Selecting Scan again also restarts a camera closed after a code. */
    fun select(state: AddPersonTabsState, tab: AddPersonTab): AddPersonTabsState =
        if (tab == AddPersonTab.SCAN) state.copy(tab = AddPersonTab.SCAN, stoppedAfterRead = false)
        else state.copy(tab = AddPersonTab.MY_CODE)

    fun markAsked(state: AddPersonTabsState): AddPersonTabsState = state.copy(asked = true)

    fun permissionResult(state: AddPersonTabsState, granted: Boolean, canAskAgain: Boolean): AddPersonTabsState =
        state.copy(asked = true, permission = when {
            granted -> CameraPermission.GRANTED
            canAskAgain -> CameraPermission.DENIED
            else -> CameraPermission.BLOCKED
        })

    /** An empty permission result means the prompt was interrupted, not refused. */
    fun permissionInterrupted(state: AddPersonTabsState): AddPersonTabsState =
        state.copy(permission = CameraPermission.UNKNOWN, asked = false)

    /** After returning to the screen, keep an android answer: a grant, or a refusal that still can ask. */
    fun syncPermission(state: AddPersonTabsState, granted: Boolean, canAskAgain: Boolean): AddPersonTabsState = when {
        granted -> state.copy(permission = CameraPermission.GRANTED)
        state.permission == CameraPermission.UNKNOWN -> state
        canAskAgain -> state.copy(permission = CameraPermission.DENIED)
        else -> state.copy(permission = CameraPermission.BLOCKED)
    }

    /** A code was read and handed to the existing flow: close the camera until Scan is chosen again. */
    fun codeRead(state: AddPersonTabsState): AddPersonTabsState = state.copy(stoppedAfterRead = true)

    /** The expired card's "Scan again", or the camera's own restart button, changes to Scan and opens the camera. */
    fun scanAgain(state: AddPersonTabsState): AddPersonTabsState =
        state.copy(tab = AddPersonTab.SCAN, stoppedAfterRead = false)

    /** A scan failed while the camera was live: start looking again at once. */
    fun cameraDone(state: AddPersonTabsState): AddPersonTabsState = state.copy(stoppedAfterRead = false)

    fun cameraMissing(state: AddPersonTabsState): AddPersonTabsState = state.copy(cameraPresent = false)
}

/** Keeps one decoded code from being handled many times a second while the camera keeps seeing it. */
internal class ScanRepeatGate(private val holdMs: Long = 3000L) {
    private var lastText: String? = null
    private var lastAt = 0L

    fun shouldHandle(text: String, nowMs: Long): Boolean {
        if (text == lastText && nowMs - lastAt in 0 until holdMs) return false
        lastText = text
        lastAt = nowMs
        return true
    }

    fun reset() {
        lastText = null
        lastAt = 0L
    }
}
