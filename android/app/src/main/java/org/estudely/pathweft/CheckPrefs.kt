package org.estudely.pathweft

import android.content.Context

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

    /** Saved delivery-check status while Pathweft is off or starting (no sockets or keys). */
    @Synchronized fun deliveryOfflineStatus(appKey: String = DeliveryCheckKey.current()): DeliveryCheckStatus {
        val s = store()
        val keyOk = DeliveryCheckKey.isValid(appKey)
        val savedOn = s?.getBoolean(KEY_DELIVERY_ON)
        val tester = s?.getString(KEY_DELIVERY_TESTER).orEmpty()
        if (!keyOk) {
            return if (savedOn == true) {
                DeliveryCheckStatus(available = true, on = true, testerDisplay = tester)
            } else {
                DeliveryCheckStatus.UNAVAILABLE
            }
        }
        val on = if (TestingTelemetry.required) true else (savedOn ?: false)
        return DeliveryCheckStatus(available = true, on = on, testerDisplay = tester)
    }

    /** Saved direct-connection test status while Pathweft is off or starting (no sockets or keys). */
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

    /** Record the live delivery-check status from the running node unless an offline change waits. */
    @Synchronized fun recordDelivery(status: DeliveryCheckStatus) {
        val s = store() ?: return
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
