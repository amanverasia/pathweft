package org.estudely.pathweft

import android.content.Context
import org.json.JSONObject
import java.io.File

/**
 * E-116: plain app preferences for the test-messages and direct-connection switches while
 * Pathweft is off or starting. Reads and writes only SharedPreferences — never starts the
 * network, opens sockets, or touches identity keys — and applies any switch changed while off
 * as soon as the node runs.
 */
internal interface CheckPrefsStore {
    fun getBoolean(key: String): Boolean?
    fun putBoolean(key: String, value: Boolean)
    fun getString(key: String): String?
    fun putString(key: String, value: String)
    fun remove(key: String)
}

internal class MemoryCheckPrefsStore : CheckPrefsStore {
    private val map = HashMap<String, Any>()

    @Synchronized override fun getBoolean(key: String): Boolean? = map[key] as? Boolean
    @Synchronized override fun putBoolean(key: String, value: Boolean) { map[key] = value }
    @Synchronized override fun getString(key: String): String? = map[key] as? String
    @Synchronized override fun putString(key: String, value: String) { map[key] = value }
    @Synchronized override fun remove(key: String) { map.remove(key) }
}

private class SharedCheckPrefsStore(private val context: Context) : CheckPrefsStore {
    private val prefs get() = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)

    override fun getBoolean(key: String): Boolean? =
        if (prefs.contains(key)) prefs.getBoolean(key, false) else null

    override fun putBoolean(key: String, value: Boolean) {
        prefs.edit().putBoolean(key, value).commit()
    }

    override fun getString(key: String): String? = prefs.getString(key, null)

    override fun putString(key: String, value: String) {
        prefs.edit().putString(key, value).commit()
    }

    override fun remove(key: String) {
        prefs.edit().remove(key).commit()
    }

    companion object {
        const val PREFS_NAME = "check_prefs"
    }
}

internal object CheckPrefs {
    private const val KEY_DELIVERY_ON = "delivery_on"
    private const val KEY_DELIVERY_PENDING = "delivery_pending"
    private const val KEY_DELIVERY_DELETE = "delivery_delete"
    private const val KEY_DELIVERY_TESTER = "delivery_tester"
    private const val KEY_DIRECT_ON = "direct_on"
    private const val KEY_DIRECT_PENDING = "direct_pending"
    // E-125: tracks an explicit user choice for Internet chat before first start so turning it off
    // pre-start stays off when PathweftService runs `internet_default_on` (D-122).
    private const val KEY_INTERNET_CHOICE = "internet_choice"

    @Volatile private var appContext: Context? = null

    /** Test-only store override for JVM tests without Android Context. */
    @Volatile var storeForTest: CheckPrefsStore? = null

    /** Test-only override for whether the owner has agreed to Terms (D-122 default-on). */
    @Volatile var agreedForTest: Boolean? = null

    fun init(context: Context) {
        appContext = context.applicationContext
    }

    private fun store(): CheckPrefsStore? = storeForTest ?: appContext?.let { SharedCheckPrefsStore(it) }

    private fun termsAgreed(): Boolean =
        agreedForTest ?: appContext?.let { runCatching { Terms.agreed(it) }.getOrDefault(false) } ?: false

    @Synchronized fun hasPending(): Boolean = isDeliveryPending() || isDirectPending()

    @Synchronized fun isDeliveryPending(): Boolean = store()?.getBoolean(KEY_DELIVERY_PENDING) == true

    @Synchronized fun isDirectPending(): Boolean = store()?.getBoolean(KEY_DIRECT_PENDING) == true

    /**
     * Saved delivery-check status while Pathweft is off or starting (no sockets or keys).
     *
     * E-120 pre-public-beta safeguard (D-136 / Opus 5.6): because the delivery-check toggle UI was
     * removed, when [TestingTelemetry.required] is `false`, any previously saved `delivery_on=true`
     * preference MUST NOT be honored — always return [DeliveryCheckStatus.UNAVAILABLE].
     */
    @Synchronized fun deliveryOfflineStatus(appKey: String = DeliveryCheckKey.current()): DeliveryCheckStatus {
        if (!TestingTelemetry.required || !DeliveryCheckKey.isValid(appKey)) {
            return DeliveryCheckStatus.UNAVAILABLE
        }
        val tester = store()?.getString(KEY_DELIVERY_TESTER).orEmpty()
        return DeliveryCheckStatus(available = true, on = true, testerDisplay = tester)
    }

    /**
     * Saved direct-connection test status while Pathweft is off or starting (no sockets or keys).
     * Note (E-116 display-only leftover): users who turned direct tests off in 0.3.24 (before
     * `check_prefs` existed) have that choice only inside the identity-key-encrypted `DirectState`
     * file, so Settings shows the D-122 default until Pathweft first runs.
     */
    @Synchronized fun directOfflineStatus(deliveryOn: Boolean): DirectStatus {
        if (!DirectTrial.shown || !deliveryOn) return DirectStatus.UNAVAILABLE
        val s = store()
        val on = s?.getBoolean(KEY_DIRECT_ON) ?: termsAgreed()
        return DirectStatus(
            available = true,
            on = on,
            state = if (on) "waiting" else "off",
            reason = if (on) "network_off" else null,
        )
    }

    /** Record an explicit user toggle (or forget) of Internet chat. */
    @Synchronized fun saveInternetChoice(on: Boolean) {
        store()?.putBoolean(KEY_INTERNET_CHOICE, on)
    }

    /** Whether the user explicitly turned Internet chat off (prevents D-122 auto-enable on first start). */
    @Synchronized fun isInternetOffByChoice(): Boolean =
        store()?.getBoolean(KEY_INTERNET_CHOICE) == false

    /**
     * E-125: whether Internet chat will be on (either already saved on, or will auto-enable on
     * first start under D-122) while Pathweft is off. Mirrors `internet_default_on` in
     * `crates/pathweft-android/src/internet.rs` using only plain files and SharedPreferences
     * (never starts the network or touches identity keys).
     */
    @Synchronized fun internetOfflineOn(internetDir: File?): Boolean {
        val explicitOff = isInternetOffByChoice()
        if (internetDir != null) {
            if (File(internetDir, "forgotten").exists() || File(internetDir, "settings.json.bad").exists()) {
                return false
            }
            val settingsFile = File(internetDir, "settings.json")
            if (settingsFile.exists()) {
                val parsed = runCatching { JSONObject(settingsFile.readText()) }.getOrNull() ?: return false
                if (parsed.optBoolean("enabled", false)) return true
                if (parsed.optBoolean("enrolled", false)) return false
                val relays = parsed.optJSONArray("relays")
                if (relays != null) {
                    for (i in 0 until relays.length()) {
                        val relay = relays.optJSONObject(i) ?: continue
                        val check = relay.optJSONObject("check")
                        val hasCheckAt = check != null && check.has("at") && !check.isNull("at")
                        val hasRetry = relay.has("retry") && !relay.isNull("retry")
                        if (hasCheckAt || hasRetry) return false
                    }
                }
            }
        }
        return termsAgreed() && !explicitOff
    }

    /** Record the live delivery-check status from the running node unless an offline change waits. */
    @Synchronized fun recordDelivery(status: DeliveryCheckStatus) {
        val s = store() ?: return
        if (!TestingTelemetry.required) {
            // E-120 pre-public-beta safeguard: when testing data is not required, never store "on" again.
            s.putBoolean(KEY_DELIVERY_ON, false)
            s.remove(KEY_DELIVERY_TESTER)
            return
        }
        if (!status.available || status.damaged || isDeliveryPending()) return
        s.putBoolean(KEY_DELIVERY_ON, status.on)
        if (status.testerDisplay.isNotEmpty()) {
            s.putString(KEY_DELIVERY_TESTER, status.testerDisplay)
        } else if (!status.on) {
            s.remove(KEY_DELIVERY_TESTER)
        }
    }

    /** Record the live direct-test status from the running node unless an offline change waits. */
    @Synchronized fun recordDirect(status: DirectStatus) {
        val s = store() ?: return
        if (!(status.available || status.on || status.stopped) || isDirectPending()) return
        s.putBoolean(KEY_DIRECT_ON, status.on)
    }

    /** Save a delivery-check toggle made while Pathweft is off; applied on the next start. */
    @Synchronized fun saveDeliveryChoice(on: Boolean, deleteResults: Boolean) {
        val s = store() ?: return
        s.putBoolean(KEY_DELIVERY_ON, on)
        s.putBoolean(KEY_DELIVERY_DELETE, !on && deleteResults)
        s.putBoolean(KEY_DELIVERY_PENDING, true)
        if (!on && deleteResults) s.remove(KEY_DELIVERY_TESTER)
    }

    /** Mark a delivery-check change applied on the running node and keep its state. */
    @Synchronized fun clearDeliveryPending(status: DeliveryCheckStatus) {
        val s = store() ?: return
        s.putBoolean(KEY_DELIVERY_PENDING, false)
        s.putBoolean(KEY_DELIVERY_DELETE, false)
        if (status.available && !status.damaged) {
            s.putBoolean(KEY_DELIVERY_ON, status.on)
            if (status.testerDisplay.isNotEmpty()) {
                s.putString(KEY_DELIVERY_TESTER, status.testerDisplay)
            } else if (!status.on) {
                s.remove(KEY_DELIVERY_TESTER)
            }
        }
    }

    /** Save a direct-test toggle made while Pathweft is off; applied on the next start. */
    @Synchronized fun saveDirectChoice(on: Boolean) {
        val s = store() ?: return
        s.putBoolean(KEY_DIRECT_ON, on)
        s.putBoolean(KEY_DIRECT_PENDING, true)
    }

    /** Mark a direct-test change applied on the running node and keep its state. */
    @Synchronized fun clearDirectPending(on: Boolean) {
        val s = store() ?: return
        s.putBoolean(KEY_DIRECT_PENDING, false)
        s.putBoolean(KEY_DIRECT_ON, on)
    }

    /**
     * Apply any switch changed while Pathweft was off once the node is running. Called before
     * `DirectCheck.defaultOn()` and before reading live status so an offline switch-off is never
     * overwritten by a default-on pass or a stale read.
     */
    @Synchronized fun applyPending(
        deliveryBridge: DeliveryCheckBridge,
        directBridge: DirectBridge,
        onDeleteQueued: () -> Unit = {},
    ) {
        val s = store() ?: return
        if (s.getBoolean(KEY_DELIVERY_PENDING) == true && deliveryBridge.isRunning()) {
            val wantedOn = s.getBoolean(KEY_DELIVERY_ON) == true
            if (wantedOn && !TestingTelemetry.required) {
                // E-120 pre-public-beta safeguard: never silently turn testing data on from a stale
                // pending-on preference now that there is no delivery-check toggle UI.
                s.putBoolean(KEY_DELIVERY_PENDING, false)
                s.putBoolean(KEY_DELIVERY_ON, false)
                s.putBoolean(KEY_DELIVERY_DELETE, false)
                s.remove(KEY_DELIVERY_TESTER)
            } else {
                val deleteResults = !wantedOn && s.getBoolean(KEY_DELIVERY_DELETE) == true
                val reply = runCatching {
                    deliveryBridge.checkSet(DeliveryCheck.buildSetPayload(on = wantedOn, deleteResults = deleteResults))
                }.getOrNull()
                if (reply?.optBoolean("ok", false) == true) {
                    val parsed = DeliveryCheckStatus.parse(reply, DeliveryCheckKey.current())
                    clearDeliveryPending(parsed)
                    if (deleteResults) onDeleteQueued()
                }
            }
        }
        if (s.getBoolean(KEY_DIRECT_PENDING) == true && DirectTrial.shown && directBridge.isRunning()) {
            val wantedOn = s.getBoolean(KEY_DIRECT_ON) == true
            val reply = runCatching { directBridge.set(wantedOn) }.getOrNull()
            if (reply?.optBoolean("ok", false) == true) {
                val parsed = DirectStatus.parse(reply)
                clearDirectPending(parsed.on)
            }
        }
    }
}
