package org.estudely.pathweft

import org.json.JSONObject

/**
 * Pure helpers for the small Kotlin-side payloads touched by E-40, so the JVM tests can check
 * the central override and the Bluetooth status shape without Android classes.
 */
internal object BleStartRequest {
    /**
     * Whether `ble_start` may start the central. The saved Kotlin preference is the upper bound;
     * a `{"central": false}` payload from MainActivity (scan permission denied) can only turn it
     * off for this start, never on.
     */
    fun centralAllowed(preferenceOn: Boolean, payload: JSONObject): Boolean =
        preferenceOn && payload.optBoolean("central", true)
}
