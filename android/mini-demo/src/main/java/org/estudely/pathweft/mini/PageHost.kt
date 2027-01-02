package org.estudely.pathweft.mini

import android.content.Context
import android.content.Intent
import org.json.JSONArray
import org.json.JSONObject

/**
 * The data side of one open page. The same viewer ([PageViewActivity]) serves a contact and a
 * group; each scope supplies a host that builds the context and keeps the shared log.
 *
 * JavaScript contract (window.pathweft):
 *  - context() -> { scope: "contact"|"group", me: {id, alias}, peers: [{id, alias}],
 *                   peer: {id, alias} (contact only), starter: boolean, name: string }
 *  - list() -> [{ seq: number, id: string, mine: boolean, from: {id, alias}, data: object, at: number }]
 *  - post(object) -> boolean (at most 380 UTF-8 bytes of compact JSON)
 *  - onPost(fn), onState(fn), storage.get(key), storage.set(key, value)
 */
interface PageHost {
    fun pageId(): String
    fun title(): String
    fun html(): ByteArray?
    fun context(): JSONObject
    fun list(): JSONArray
    fun post(data: JSONObject): Boolean
    fun storageGet(key: String): String?

    /** Returns null on success, or a short reason for the page. */
    fun storageSet(key: String, value: String): String?

    /** Connection state for onState: at least { waiting: number, lastHeardMs: number|null }. */
    fun state(): JSONObject

    fun setListener(listener: PageHostListener?)

    /** Non-null when Pathweft access was removed; shown again when the viewer resumes. */
    fun closedReason(): String? = null
}

interface PageHostListener {
    /** New entries arrived or own entries were confirmed; the page should call list() again. */
    fun onPost()

    /** Waiting/connection state changed. */
    fun onState(state: JSONObject)

    /** The page can no longer share (for example Pathweft access was removed). */
    fun onClosed(reason: String)
}

/**
 * Installed by the app in Application.onCreate; the viewer asks it for the host named by its
 * launch intent. Keeping this in a process-wide factory lets both contact and group pages use
 * the same activity without the viewer knowing about either scope.
 */
object PageHosts {
    @Volatile
    var factory: ((Intent) -> PageHost?)? = null

    fun create(intent: Intent): PageHost? = factory?.invoke(intent)

    fun open(context: Context, extras: Intent.() -> Unit) {
        val intent = Intent(context, PageViewActivity::class.java).apply(extras)
        context.startActivity(intent)
    }
}

/** The JSON shape shared by every scope for one entry, so pages see one contract. */
object EntryJson {
    fun view(seq: Int, id: String, mine: Boolean, fromId: String, fromAlias: String, dataJson: String, at: Long): JSONObject {
        val data = try {
            JSONObject(dataJson)
        } catch (_: Exception) {
            JSONObject()
        }
        return JSONObject()
            .put("seq", seq)
            .put("id", id)
            .put("mine", mine)
            .put("from", JSONObject().put("id", fromId).put("alias", fromAlias))
            .put("data", data)
            .put("at", at)
    }
}
