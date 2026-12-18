package org.estudely.pathweft

/**
 * Android Wi-Fi Direct rules (E-80, D-71): Android 13+ only, with Nearby devices and never Location, like Wi-Fi
 * Aware (E-79). One permission, `NEARBY_WIFI_DEVICES`, serves both Direct Wi-Fi mechanisms.
 */
internal object WifiDirectPermissions {
    const val MIN_API = WifiAwarePermissions.MIN_API

    /** Whether Wi-Fi Direct can carry Direct Wi-Fi on this phone without Location permission. */
    fun supported(api: Int, hasFeature: Boolean): Boolean = api >= MIN_API && hasFeature

    /** The phone has the hardware, but Android is older than 13: Direct Wi-Fi would need Location there. */
    fun tooOld(api: Int, hasFeature: Boolean): Boolean = api < MIN_API && hasFeature

    /** The runtime permissions Direct Wi-Fi needs when Wi-Fi Aware or Wi-Fi Direct can run here; empty otherwise. */
    fun nearbyWifi(api: Int, hasAware: Boolean, hasDirect: Boolean): List<String> =
        if (WifiAwarePermissions.supported(api, hasAware) || supported(api, hasDirect)) {
            listOf(WifiAwarePermissions.NEARBY_WIFI_DEVICES)
        } else {
            emptyList()
        }
}
