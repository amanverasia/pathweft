package org.estudely.approvalprobe

import android.app.Activity
import android.content.ComponentName
import android.content.Intent
import android.net.Uri
import android.os.Bundle
import android.view.WindowManager
import android.widget.TextView
import org.json.JSONObject

/** Disposable fixture. These calls run under the probe's own Android package and UID. */
class ProbeActivity : Activity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        val output = TextView(this).apply {
            setPadding(32, 120, 32, 32)
            text = "Calling Pathweft"
        }
        setContentView(output)
        Thread {
            val result = try {
                val method = requireNotNull(intent.getStringExtra("operation"))
                if (method == "owner_screen") verifyOwnerScreenIsPrivate()
                else {
                    val extras = Bundle()
                    listOf("to", "message", "message_id", "channel", "name", "group", "text").forEach { field ->
                        intent.getStringExtra(field)?.let { extras.putString(field, it) }
                    }
                    requireNotNull(contentResolver.call(Uri.parse("content://${BuildConfig.OWNER_PACKAGE}.apps"),
                        method, null, extras)?.getString("result"))
                }
            } catch (error: Exception) {
                JSONObject().put("ok", false)
                    .put("error", "${error.javaClass.simpleName}: ${error.message}").toString()
            }
            val marker = intent.getStringExtra("marker").orEmpty()
            runOnUiThread { output.text = "$marker\n$result" }
        }.start()
    }

    private fun verifyOwnerScreenIsPrivate(): String {
        val intent = Intent().setComponent(ComponentName(BuildConfig.OWNER_PACKAGE,
            "org.estudely.pathweft.AppApprovalsActivity"))
        startActivity(intent)
        return JSONObject().put("ok", true).toString()
    }
}
