package org.estudely.pathweft

/** Android Bluetooth permission rules for the central (design E-40 sections 3 and 7 step 5). */
internal object BlePermissions {
    const val CONNECT = "android.permission.BLUETOOTH_CONNECT"
    const val ADVERTISE = "android.permission.BLUETOOTH_ADVERTISE"
    const val SCAN = "android.permission.BLUETOOTH_SCAN"
    /** The central runs only on Android 12 (API 31) and later (D-49). */
    const val CENTRAL_MIN_API = 31

    /** Runtime permissions MainActivity asks for on [api]; none below Android 12. */
    fun required(api: Int): List<String> = transport(api, central = true)

    /** Permissions BleTransport checks before starting; scan only when a protected central will run. */
    fun transport(api: Int, central: Boolean): List<String> = when {
        api < CENTRAL_MIN_API -> emptyList()
        central -> listOf(CONNECT, ADVERTISE, SCAN)
        else -> listOf(CONNECT, ADVERTISE)
    }

    fun centralSupported(api: Int): Boolean = api >= CENTRAL_MIN_API
}
