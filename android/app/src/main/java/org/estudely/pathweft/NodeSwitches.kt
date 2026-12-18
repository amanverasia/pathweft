package org.estudely.pathweft

import org.json.JSONObject

/**
 * The three node switches whose default is **on** (E-41, E-42, D-49): Protected Links
 * (`protected_links`), forward secrecy (`forward_secrecy`) and "Find routes automatically"
 * (`discovery`). The Rust node (`Settings` in `crates/pathweft-android/src/lib.rs`) treats a key that
 * the saved settings never named as `true`, so every Kotlin read of a saved setting must use the same
 * default: a saved `false` (the owner's own choice, written by the switches) is kept, an absent key means on.
 */
object NodeSwitches {
    const val PROTECTED_LINKS = "protected_links"
    const val FORWARD_SECRECY = "forward_secrecy"
    const val DISCOVERY = "discovery"

    /** Whether the saved settings turn Protected Links on. */
    fun protectedLinks(settings: JSONObject): Boolean = settings.optBoolean(PROTECTED_LINKS, true)

    /** Whether the saved settings turn forward secrecy on (experimental until the outside review, S-5). */
    fun forwardSecrecy(settings: JSONObject): Boolean = settings.optBoolean(FORWARD_SECRECY, true)

    /** Whether the saved settings turn "Find routes automatically" on. */
    fun discovery(settings: JSONObject): Boolean = settings.optBoolean(DISCOVERY, true)

    /** Whether the phone's Bluetooth link slots announce themselves to the node as plain `link_up` links. */
    fun liveLinksEnabled(running: Boolean, settings: JSONObject): Boolean =
        running && discovery(settings) && !protectedLinks(settings)

    /**
     * Whether the node is told the phone's Wi-Fi, so that it finds the Pathweft devices there by itself (E-18). It
     * follows "Find routes automatically", and only over Protected Links: a stranger on the Wi-Fi never gets a plain link.
     */
    fun lanEnabled(running: Boolean, settings: JSONObject): Boolean =
        running && discovery(settings) && protectedLinks(settings)

    /**
     * Whether Android Wi-Fi Aware discovery runs (E-79, D-70): follows "Find paths by itself" and only
     * over Protected Links, so an unauthenticated peer never attaches to the node.
     */
    fun wifiAwareEnabled(running: Boolean, settings: JSONObject): Boolean =
        running && discovery(settings) && protectedLinks(settings)

    /**
     * Whether Android Wi-Fi Direct fallback runs (E-80, D-71): follows the same switches as [wifiAwareEnabled].
     */
    fun wifiDirectEnabled(running: Boolean, settings: JSONObject): Boolean =
        running && discovery(settings) && protectedLinks(settings)

    /** The settings keys a switch may change. */
    val KEYS = setOf(PROTECTED_LINKS, FORWARD_SECRECY, DISCOVERY)

    /**
     * A copy of the **latest** saved settings with one switch changed. Every switch change is merged
     * on the controller worker thread, onto whatever is saved at that moment, so two quick toggles
     * cannot write back a stale copy and undo each other's explicit `false`.
     */
    fun withSwitch(latest: JSONObject, key: String, value: Boolean): JSONObject {
        require(key in KEYS) { "not a switch: $key" }
        return JSONObject(latest.toString()).put(key, value)
    }

    const val DISCOVERY_HELP = "Finds paths to your contacts through nearby Pathweft devices. On by default."
    const val PROTECTED_LINKS_HELP =
        "Encrypts every Bluetooth and local-network hop with fresh keys and refuses unprotected peers. On by default."
    const val FORWARD_SECRECY_LABEL = "Forward secrecy (experimental)"
    const val FORWARD_SECRECY_HELP =
        "Experimental, and not yet reviewed by outside experts. For messages sent in a secure session, " +
            "keys are replaced as you chat, so a stolen key should not unlock earlier messages of that session. " +
            "It does not protect messages sent without a secure session. On by default; you can turn it off here."

    const val FORWARD_SECRECY_OFF_TITLE = "Turn off forward secrecy?"
    const val FORWARD_SECRECY_OFF_BODY =
        "Contacts you already set up secure sessions with will keep sending secure messages, and this phone will " +
            "ignore them while the switch is off (nothing falls back to unprotected messages). Their messages wait " +
            "with the sender. Turning the switch back on restores secure reception, and messages that are still " +
            "waiting then arrive."
}
