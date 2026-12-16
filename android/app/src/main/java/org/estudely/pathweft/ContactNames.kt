package org.estudely.pathweft

import android.content.Context
import org.json.JSONObject

/** The names the owner gave contacts, by public key, and the one on their own card. None of it is node state. */
internal object ContactNames {
    private fun preferences(context: Context) = context.getSharedPreferences("contacts", Context.MODE_PRIVATE)

    private fun names(context: Context): JSONObject = try {
        JSONObject(preferences(context).getString("names", "{}") ?: "{}")
    } catch (_: Exception) {
        JSONObject()
    }

    fun read(context: Context): Map<String, String> =
        names(context).let { saved -> saved.keys().asSequence().associateWith { saved.optString(it, "") } }

    /** Without a [label] the contact is shown by its short ID. */
    fun save(context: Context, key: String, label: String?) {
        val names = names(context).apply { if (label == null) remove(key) else put(key, label) }
        preferences(context).edit().putString("names", names.toString()).apply()
    }

    /** Null until the owner was asked; empty when they left it out. */
    fun own(context: Context): String? = preferences(context).getString("own_name", null)

    fun saveOwn(context: Context, name: String) = preferences(context).edit().putString("own_name", name).apply()
}
