package org.estudely.pathweft

import org.json.JSONObject

/**
 * Choices of the node that this app does not leave open (E-119, D-129): Protected Links are the only mode
 * (E-132), and forward secrecy (`forward_secrecy`) and finding paths (`discovery`) are always on. Older
 * versions saved switches for these, so saved settings can hold a `false` or `protected_links`. It has no
 * effect: [effective] drops the keys wherever settings are read, applied or saved, and the Rust node
 * (`Settings` in `crates/pathweft-android/src/lib.rs`) ignores a saved `protected_links`. The desktop
 * program keeps its own options.
 *
 * Only a debug build can use other values of the two remaining switches, for tests and phone scripts:
 * [setChoicesForTest].
 */
object NodeSwitches {
    const val PROTECTED_LINKS = "protected_links"
    const val FORWARD_SECRECY = "forward_secrecy"
    const val DISCOVERY = "discovery"

    /** The keys that are always on. */
    val ALWAYS_ON = setOf(FORWARD_SECRECY, DISCOVERY)

    @Volatile private var choicesForTest = false

    /** Debug builds only, and only until the process ends: the three keys count as they are written. */
    fun setChoicesForTest(on: Boolean) {
        check(BuildConfig.DEBUG) { "Only a debug build can turn these off" }
        choicesForTest = on
    }

    private fun isOn(settings: JSONObject, key: String): Boolean =
        !(BuildConfig.DEBUG && choicesForTest) || settings.optBoolean(key, true)

    fun forwardSecrecy(settings: JSONObject): Boolean = isOn(settings, FORWARD_SECRECY)
    fun discovery(settings: JSONObject): Boolean = isOn(settings, DISCOVERY)

    /**
     * The settings as they count: without `protected_links` and, outside the debug test hook, without the keys
     * that are always on. The rest stays as it is; the input is not changed.
     */
    fun effective(settings: JSONObject): JSONObject {
        val drop = if (BuildConfig.DEBUG && choicesForTest) setOf(PROTECTED_LINKS) else ALWAYS_ON + PROTECTED_LINKS
        if (drop.none(settings::has)) return settings
        return JSONObject(settings.toString()).apply { drop.forEach(::remove) }
    }

    /** The same for the saved text. Text that cannot be read is given back as it is. */
    fun effective(saved: String): String {
        if (PROTECTED_LINKS !in saved && ALWAYS_ON.none { it in saved }) return saved
        val settings = try { JSONObject(saved) } catch (_: org.json.JSONException) { return saved }
        return effective(settings).toString()
    }

    /**
     * Whether the node is told the phone's Wi-Fi, so that it finds the Pathweft devices there by itself (E-18).
     */
    fun lanEnabled(running: Boolean, settings: JSONObject): Boolean =
        running && discovery(settings)

    /**
     * Whether Android Wi-Fi Aware discovery runs (E-79, D-70): with the node.
     */
    fun wifiAwareEnabled(running: Boolean, settings: JSONObject): Boolean =
        running && discovery(settings)

    /** Whether Android Wi-Fi Direct fallback runs (E-80, D-71): the same rule as [wifiAwareEnabled]. */
    fun wifiDirectEnabled(running: Boolean, settings: JSONObject): Boolean =
        running && discovery(settings)

    /** The Nearby channel switch (D-122, on by default in the app's own choices). */
    const val NEARBY = "nearby"

    /** The settings keys a switch may change. */
    val KEYS: Set<String> get() = if (BuildConfig.DEBUG && choicesForTest) ALWAYS_ON + NEARBY else setOf(NEARBY)

    /**
     * A copy of the **latest** saved settings with one switch changed. Every switch change is merged
     * on the controller worker thread, onto whatever is saved at that moment, so two quick toggles
     * cannot write back a stale copy and undo each other.
     */
    fun withSwitch(latest: JSONObject, key: String, value: Boolean): JSONObject {
        require(key in KEYS) { "not a switch: $key" }
        return JSONObject(latest.toString()).put(key, value)
    }
}
