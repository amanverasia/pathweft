package org.estudely.pathweft

import android.annotation.SuppressLint
import android.app.Activity
import android.content.Intent
import android.os.Bundle
import android.util.Log
import android.webkit.WebView
import java.io.File

/** Debug only: launches the locked viewer (optionally raw) or an ordinary unlocked WebView for the E-142 proof. */
class PageProofActivity : Activity() {
    @SuppressLint("SetJavaScriptEnabled")
    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        val mode = intent.getStringExtra("mode") ?: "unlocked"
        val path = intent.getStringExtra("path") ?: run { finish(); return }
        val bytes = try { File(filesDir, path).readBytes() } catch (e: Exception) {
            Log.i("PageProof", "read failed $path: ${e.message}")
            finish(); return
        }
        if (mode == "viewer") {
            val launch = Intent(this, PageViewerActivity::class.java)
                .putExtra(PageViewerActivity.EXTRA_TITLE, "Proof")
                .putExtra(PageViewerActivity.EXTRA_AUTHOR, "By you, your page")
                .putExtra(PageViewerActivity.EXTRA_HTML, bytes)
            if (intent.getBooleanExtra("raw", false)) launch.putExtra(PageViewerActivity.EXTRA_RAW, true)
            startActivity(launch)
            finish()
            return
        }
        val view = WebView(this).apply {
            settings.javaScriptEnabled = true
            settings.domStorageEnabled = true
            settings.allowFileAccess = false
            settings.blockNetworkLoads = false
        }
        setContentView(view)
        view.loadDataWithBaseURL("http://10.0.2.2:18080/", String(bytes, Charsets.UTF_8), "text/html", "utf-8", null)
        Log.i("PageProof", "unlocked loaded $path")
    }
}
