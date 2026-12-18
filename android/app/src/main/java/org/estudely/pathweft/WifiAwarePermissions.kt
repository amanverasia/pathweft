package org.estudely.pathweft

/** Android Wi-Fi Aware permission rules (E-79, D-70): Android 13+ only, using Nearby devices without Location. */
internal object WifiAwarePermissions {
    const val NEARBY_WIFI_DEVICES = "android.permission.NEARBY_WIFI_DEVICES"
    const val MIN_API = 33

    /** Whether Wi-Fi Aware is usable on this device without requesting Location permission. */
    fun supported(api: Int, hasFeature: Boolean): Boolean = api >= MIN_API && hasFeature

    /** The phone has Wi-Fi Aware hardware, but Android is older than 13: Direct Wi-Fi would need Location there. */
    fun tooOld(api: Int, hasFeature: Boolean): Boolean = api < MIN_API && hasFeature

    /** Runtime permissions required when Wi-Fi Aware is supported; empty otherwise. */
    fun required(api: Int, hasFeature: Boolean): List<String> =
        if (supported(api, hasFeature)) listOf(NEARBY_WIFI_DEVICES) else emptyList()
}
