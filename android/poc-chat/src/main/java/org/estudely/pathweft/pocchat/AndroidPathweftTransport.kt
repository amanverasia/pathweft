package org.estudely.pathweft.pocchat

import android.content.Context
import android.net.Uri
import android.os.Bundle

class AndroidPathweftTransport(context: Context) : PathweftTransport {
    private val resolver = context.applicationContext.contentResolver
    private val authority: Uri = Uri.parse("content://${BuildConfig.OWNER_PACKAGE}.apps")

    override fun call(method: String, fields: Map<String, String>): String? = try {
        val extras = Bundle().apply {
            for ((key, value) in fields) putString(key, value)
        }
        resolver.call(authority, method, null, extras)?.getString("result")
    } catch (error: Exception) {
        org.json.JSONObject()
            .put("ok", false)
            .put("error", error.message ?: error.javaClass.simpleName)
            .toString()
    }
}

class SharedPrefsChatStore(context: Context) : ChatStore {
    private val prefs = context.applicationContext.getSharedPreferences("poc_chat", Context.MODE_PRIVATE)

    override fun getString(key: String): String? = prefs.getString(key, null)

    override fun putString(key: String, value: String): Boolean =
        prefs.edit().putString(key, value).commit()
}
