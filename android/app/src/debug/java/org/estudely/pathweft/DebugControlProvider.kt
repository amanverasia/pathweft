package org.estudely.pathweft

import android.content.ContentProvider
import android.content.ContentValues
import android.content.Intent
import android.database.Cursor
import android.net.Uri
import android.os.Binder
import android.os.Bundle
import android.os.Process
import android.util.Base64
import org.json.JSONObject
import java.io.File
import java.util.concurrent.TimeUnit

/** Debug APK only. No network control listener; only the ADB shell/app UID may call. */
class DebugControlProvider : ContentProvider() {
    override fun onCreate(): Boolean { NodeController.initialize(requireNotNull(context)); return true }
    override fun call(method: String, arg: String?, extras: Bundle?): Bundle {
        check(BuildConfig.DEBUG)
        val caller = Binder.getCallingUid()
        if (caller != 2000 && caller != Process.myUid()) throw SecurityException("Debug control requires the ADB shell")
        require((arg?.length ?: 0) <= 180000) { "request exceeds size limit" }
        val payload = if (arg.isNullOrEmpty()) JSONObject() else
            JSONObject(String(Base64.decode(arg, Base64.DEFAULT), Charsets.UTF_8))
        val response = try {
            // Only the debug build has this control, and whoever drives it (the phone scripts) runs the test: it agrees
            // to the terms for them, since the service refuses to run without (Terms.kt).
            if (method == "start") Terms.agree(requireNotNull(context))
            if (method == "start") requireNotNull(context).startForegroundService(
                Intent(context, PathweftService::class.java))
            if (method == "stop") {
                PathweftService.stopForGood(requireNotNull(context))
                val deadline = android.os.SystemClock.elapsedRealtime() + 3000
                while (PathweftService.active && android.os.SystemClock.elapsedRealtime() < deadline) Thread.sleep(20)
                check(!PathweftService.active) { "Foreground service did not stop" }
            }
            // iroh trial (D-97) step 3: direct_* and check_set go straight to the
            // native bridge (the debug build only); NodeController gets no new
            // operation (section 4.4).
            if (method == "pair") {
                // Phone scripts only: feed a decoded camera QR text through the same pair_ask the screen uses.
                val reply = java.util.concurrent.CompletableFuture<JSONObject>()
                val args = JSONObject(payload.toString()).apply { remove("command") }
                NodeController.pairAsk(payload.getString("command"), args) { reply.complete(it) }
                reply.get(30, TimeUnit.SECONDS)
            } else if (method == "internet") {
                // Phone scripts only: the app's own internet commands, off the main thread as the screens call them.
                val reply = java.util.concurrent.CompletableFuture<JSONObject>()
                val args = JSONObject(payload.toString()).apply { remove("command") }
                NodeController.internetAsk(payload.getString("command"), args) { reply.complete(it) }
                reply.get(90, TimeUnit.SECONDS)
            } else if (method == "request") {
                // Phone scripts only: one owner command through the same request path the photo bridge uses.
                val reply = java.util.concurrent.CompletableFuture<JSONObject>()
                val args = JSONObject(payload.toString()).apply { remove("command") }
                NodeController.ask(payload.getString("command"), args) { reply.complete(it) }
                reply.get(90, TimeUnit.SECONDS)
            } else if (method.startsWith("direct_") || method == "check_set") {
                JSONObject(NativeBridge.call(
                    File(requireNotNull(context).filesDir, "pathweft").absolutePath, method, payload.toString()))
            } else if (method == "node_choices") {
                // Phone scripts with plain links or fixed routes: the always-on settings count as written, in this process.
                NodeSwitches.setChoicesForTest(payload.getBoolean("on"))
                JSONObject().put("ok", true).put("result", JSONObject())
            } else if (method == "contact_name") {
                // Phone scripts only: save the name a contact card carried, as the app's dialog would.
                val key = payload.getString("public_key")
                val name = payload.optString("name").takeIf { it.isNotEmpty() }
                check(ContactNames.save(requireNotNull(context), key, name, now = true)) { "Could not save contact name" }
                JSONObject().put("ok", true).put("result", JSONObject())
            } else if (method == "clipboard") {
                // Phone scripts only: put a caption (including emoji) on the clipboard for the paste key.
                val latch = java.util.concurrent.CountDownLatch(1)
                android.os.Handler(android.os.Looper.getMainLooper()).post {
                    val cm = requireNotNull(context).getSystemService(android.content.ClipboardManager::class.java)
                    cm.setPrimaryClip(android.content.ClipData.newPlainText("caption", payload.getString("text")))
                    latch.countDown()
                }
                latch.await(5, TimeUnit.SECONDS)
                JSONObject().put("ok", true).put("result", JSONObject())
            } else if (method == "clipboard_get") {
                val latch = java.util.concurrent.CountDownLatch(1)
                var copied: String? = null
                android.os.Handler(android.os.Looper.getMainLooper()).post {
                    val cm = requireNotNull(context).getSystemService(android.content.ClipboardManager::class.java)
                    copied = cm.primaryClip?.takeIf { it.itemCount > 0 }?.getItemAt(0)?.text?.toString()
                    latch.countDown()
                }
                latch.await(5, TimeUnit.SECONDS)
                JSONObject().put("ok", true).put("result", JSONObject().put("text", copied ?: ""))
            } else if (method == "nearby_switch") {
                val on = payload.getBoolean("on")
                NearbyPrefs.setNearbyOn(requireNotNull(context), on)
                NodeController.setSwitch(NodeSwitches.NEARBY, on).get(30, TimeUnit.SECONDS)
            } else if (method in setOf("nearby_status", "nearby_read", "nearby_mark_read", "nearby_set_name",
                    "nearby_set_utc_offset", "nearby_seen_new_day", "nearby_send", "nearby_block",
                    "nearby_unblock", "nearby_blocked", "nearby_report_text")) {
                val reply = java.util.concurrent.CompletableFuture<JSONObject>()
                NodeController.ask(method, payload) { reply.complete(it) }
                reply.get(30, TimeUnit.SECONDS)
            } else if (method == "chat" && payload.optString("command") in setOf("group_send", "group_retract")) {
            // "chat": what the built-in group chat asks the node for (group_create, group_add, group_send and so on).
                // Use the composer's pending path, including its bounded number check.
                val post = java.util.concurrent.CompletableFuture<JSONObject>()
                val draft = if (payload.optString("command") == "group_send") payload.optString("text") else null
                NodeController.submitGroupPost(payload, draft, {}) { post.complete(it) }
                post.get(90, TimeUnit.SECONDS)
            } else {
                (if (method == "chat") NodeController.submitChat(payload) {} else NodeController.submit(method, payload))
                    .get(15, TimeUnit.SECONDS)
            }
        } catch (error: Exception) {
            JSONObject().put("ok", false).put("error", error.cause?.message ?: error.message ?: "Control failed")
        }
        return Bundle().apply { putString("result", Base64.encodeToString(response.toString().toByteArray(Charsets.UTF_8), Base64.NO_WRAP)) }
    }
    override fun query(uri: Uri, projection: Array<out String>?, selection: String?, selectionArgs: Array<out String>?, sortOrder: String?): Cursor? = throw SecurityException("unsupported")
    override fun getType(uri: Uri): String? = null
    override fun insert(uri: Uri, values: ContentValues?): Uri? = throw SecurityException("unsupported")
    override fun delete(uri: Uri, selection: String?, selectionArgs: Array<out String>?): Int = throw SecurityException("unsupported")
    override fun update(uri: Uri, values: ContentValues?, selection: String?, selectionArgs: Array<out String>?): Int = throw SecurityException("unsupported")
}
