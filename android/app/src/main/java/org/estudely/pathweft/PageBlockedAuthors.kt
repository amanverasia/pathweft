package org.estudely.pathweft

import android.content.Context
import org.json.JSONObject

/**
 * The local names of blocked page authors (review L4): the title or claimed name kept at blocking time,
 * else the first 8 characters of the page key. Never sent anywhere, only shown in the Settings list.
 */
internal object PageBlockedAuthors {
    private const val PREFS = "page_blocked_authors"
    private const val KEY = "labels"

    /** The label shown for a newly blocked author. */
    fun labelFor(pageKey: String, title: String?, name: String?): String {
        val cleanTitle = PageHtml.cleanLine(title.orEmpty(), 80).trim()
        if (cleanTitle.isNotEmpty()) return cleanTitle
        val cleanName = PageHtml.cleanLine(name.orEmpty(), 64).trim()
        if (cleanName.isNotEmpty()) return cleanName
        return pageKey.take(8)
    }

    /** The label shown for a blocked author: the saved local label, else the key's first 8 characters. */
    fun labelFrom(pageKey: String, stored: Map<String, String>): String =
        stored[pageKey]?.takeIf { it.isNotBlank() } ?: pageKey.take(8)

    fun read(context: Context): Map<String, String> {
        val raw = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE).getString(KEY, "{}") ?: "{}"
        return try {
            val obj = JSONObject(raw)
            obj.keys().asSequence().associateWith { obj.optString(it, "") }
        } catch (_: Exception) {
            emptyMap()
        }
    }

    fun save(context: Context, pageKey: String, title: String?, name: String?) {
        val prefs = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
        val obj = try { JSONObject(prefs.getString(KEY, "{}") ?: "{}") } catch (_: Exception) { JSONObject() }
        obj.put(pageKey, labelFor(pageKey, title, name))
        prefs.edit().putString(KEY, obj.toString()).apply()
    }

    fun remove(context: Context, pageKey: String) {
        val prefs = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
        val obj = try { JSONObject(prefs.getString(KEY, "{}") ?: "{}") } catch (_: Exception) { JSONObject() }
        obj.remove(pageKey)
        prefs.edit().putString(KEY, obj.toString()).apply()
    }
}
