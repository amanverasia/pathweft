package org.estudely.pathweft

import android.content.Context
import org.json.JSONObject

/** The names the owner gave contacts, by public key, and the one on their own card. None of it is node state. */
internal object ContactNames {
    /** Guards the read-modify-write in [save], so two saves at once cannot lose one another. */
    private val lock = Any()

    private fun preferences(context: Context) = context.getSharedPreferences("contacts", Context.MODE_PRIVATE)

    private fun names(context: Context): JSONObject = try {
        JSONObject(preferences(context).getString("names", "{}") ?: "{}")
    } catch (_: Exception) {
        JSONObject()
    }

    fun read(context: Context): Map<String, String> =
        names(context).let { saved -> saved.keys().asSequence().associateWith { saved.optString(it, "") } }

    /**
     * Without a [label] the contact is shown by its short ID. [now]: written before this returns, on a worker, as the end
     * of a delete needs it (E-66 review); otherwise in the background. False when it could not be written.
     */
    fun save(context: Context, key: String, label: String?, now: Boolean = false): Boolean = synchronized(lock) {
        val names = names(context).apply { if (label == null) remove(key) else put(key, label) }
        val edit = preferences(context).edit().putString("names", names.toString())
        if (now) edit.commit() else { edit.apply(); true }
    }

    /** Null until the owner was asked; empty when they left it out. */
    fun own(context: Context): String? = preferences(context).getString("own_name", null)

    fun saveOwn(context: Context, name: String) = preferences(context).edit().putString("own_name", name).apply()
}
