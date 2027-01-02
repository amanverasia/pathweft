package org.estudely.pathweft.mini

import android.annotation.SuppressLint
import android.app.Activity
import android.content.Intent
import android.graphics.Typeface
import android.net.http.SslError
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.view.Gravity
import android.view.View
import android.view.WindowInsets
import android.view.WindowManager
import android.webkit.DownloadListener
import android.webkit.JavascriptInterface
import android.webkit.PermissionRequest
import android.webkit.RenderProcessGoneDetail
import android.webkit.SslErrorHandler
import android.webkit.WebChromeClient
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebSettings
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.Button
import android.widget.LinearLayout
import android.widget.TextView
import android.widget.Toast
import org.json.JSONObject
import java.io.ByteArrayInputStream
import java.util.concurrent.atomic.AtomicBoolean

/**
 * The one page viewer for contact and group scopes. It shows a page's stored HTML in a locked
 * WebView and exposes only window.pathweft to it. Network loads, navigation, new windows,
 * downloads, file/content access and permissions are all blocked; the Java bridge exists only
 * while this activity is resumed.
 */
class PageViewActivity : Activity() {
    private var host: PageHost? = null
    private var webView: WebView? = null
    private var titleView: TextView? = null
    private var noticeView: TextView? = null
    private lateinit var look: MiniLook
    private lateinit var arrivalCard: LinearLayout
    private val engine by lazy { (application as MiniApp).engine }
    private val main = Handler(Looper.getMainLooper())
    private val engineObserver = EngineObserver {
        main.post {
            if (!isFinishing && !isDestroyed) renderArrival()
        }
    }
    private val bridgeActive = AtomicBoolean(false)
    private val postLimiter = SlidingRateLimiter(POST_PER_SECOND, 1000L)
    private val storageLimiter = SlidingRateLimiter(STORAGE_PER_SECOND, 1000L)
    @Volatile private var loadedOnce = false
    private var noticeIsAccessLost = false

    private val listener = object : PageHostListener {
        override fun onPost() {
            main.post { if (bridgeActive.get()) webView?.evaluateJavascript("window.__pwPost&&window.__pwPost()", null) }
        }

        override fun onState(state: JSONObject) {
            main.post { if (bridgeActive.get()) webView?.evaluateJavascript("window.__pwState&&window.__pwState()", null) }
        }

        override fun onClosed(reason: String) {
            main.post {
                bridgeActive.set(false)
                showAccessLost(reason)
            }
        }
    }

    @SuppressLint("SetJavaScriptEnabled")
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        look = MiniLook(this)
        val pad = mac(12)
        val root = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(look.ground)
            setOnApplyWindowInsetsListener { view, insets ->
                val bars = insets.getInsets(WindowInsets.Type.systemBars())
                view.setPadding(bars.left, bars.top, bars.right, bars.bottom)
                insets
            }
        }
        val bar = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(pad, mac(6), pad, mac(6))
        }
        val back = look.button(MiniButtonStyle.QUIET).apply {
            id = R.id.mini_page_back
            text = getString(R.string.mini_back)
            setOnClickListener { finish() }
        }
        titleView = look.label(18f, look.ink, look.semibold).apply {
            id = R.id.mini_page_whose
            setPadding(mac(12), 0, 0, 0)
            maxLines = 2
        }
        bar.addView(back)
        bar.addView(titleView, LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f))
        root.addView(bar)
        root.addView(View(this).apply { setBackgroundColor(look.line) }, LinearLayout.LayoutParams(
            LinearLayout.LayoutParams.MATCH_PARENT,
            1.coerceAtLeast(look.px(1f)),
        ))

        arrivalCard = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            visibility = View.GONE
            isClickable = true
            isFocusable = true
            setOnClickListener { openMainIncoming() }
        }
        root.addView(arrivalCard, LinearLayout.LayoutParams(
            LinearLayout.LayoutParams.MATCH_PARENT,
            LinearLayout.LayoutParams.WRAP_CONTENT,
        ).apply {
            marginStart = pad
            marginEnd = pad
            topMargin = mac(8)
        })

        noticeView = TextView(this).apply {
            id = R.id.mini_page_notice
            visibility = View.GONE
            setTextSize(android.util.TypedValue.COMPLEX_UNIT_SP, 15f)
            typeface = look.semibold
            includeFontPadding = false
            setTextColor(look.wait)
            background = look.fill(look.waitTint, 12f)
            setPadding(mac(12), mac(10), mac(12), mac(10))
        }
        root.addView(noticeView, LinearLayout.LayoutParams(
            LinearLayout.LayoutParams.MATCH_PARENT,
            LinearLayout.LayoutParams.WRAP_CONTENT,
        ).apply {
            marginStart = pad
            marginEnd = pad
            topMargin = mac(8)
        })

        val view = WebView(this).apply {
            id = R.id.mini_page_webview
            setBackgroundColor(look.ground)
            isLongClickable = false
            settings.apply {
                javaScriptEnabled = true
                domStorageEnabled = false
                databaseEnabled = false
                allowFileAccess = false
                allowContentAccess = false
                blockNetworkLoads = true
                blockNetworkImage = true
                cacheMode = WebSettings.LOAD_NO_CACHE
                javaScriptCanOpenWindowsAutomatically = false
                setSupportMultipleWindows(false)
                setGeolocationEnabled(false)
                mediaPlaybackRequiresUserGesture = true
                mixedContentMode = WebSettings.MIXED_CONTENT_NEVER_ALLOW
                setSupportZoom(false)
                builtInZoomControls = false
                displayZoomControls = false
                textZoom = 100
                loadWithOverviewMode = false
                useWideViewPort = true
            }
            webViewClient = object : WebViewClient() {
                override fun shouldInterceptRequest(view: WebView?, request: WebResourceRequest?): WebResourceResponse? {
                    // loadDataWithBaseURL hands the main document and data: images to us as data: URLs;
                    // everything else (http, https, file, content, …) is refused before it leaves the app.
                    if (request?.url?.scheme?.lowercase() == "data") return null
                    return blockedResponse()
                }

                override fun shouldOverrideUrlLoading(view: WebView?, request: WebResourceRequest?): Boolean = true

                @Deprecated("Deprecated in Java")
                override fun shouldOverrideUrlLoading(view: WebView?, url: String?): Boolean = true

                override fun onPageFinished(view: WebView?, url: String?) {
                    if (bridgeActive.get()) {
                        view?.evaluateJavascript("window.__pwState&&window.__pwState()", null)
                    }
                }

                override fun onReceivedSslError(view: WebView?, handler: SslErrorHandler?, error: SslError?) {
                    handler?.cancel()
                }

                override fun onRenderProcessGone(view: WebView?, detail: RenderProcessGoneDetail?): Boolean {
                    finish()
                    return true
                }
            }
            webChromeClient = object : WebChromeClient() {
                override fun onPermissionRequest(request: PermissionRequest?) {
                    request?.deny()
                }

                override fun onGeolocationPermissionsShowPrompt(origin: String?, callback: android.webkit.GeolocationPermissions.Callback?) {
                    callback?.invoke(origin, false, false)
                }

                override fun onJsAlert(view: WebView?, url: String?, message: String?, result: android.webkit.JsResult?): Boolean {
                    result?.confirm()
                    return true
                }

                override fun onJsConfirm(view: WebView?, url: String?, message: String?, result: android.webkit.JsResult?): Boolean {
                    result?.cancel()
                    return true
                }

                override fun onJsPrompt(
                    view: WebView?, url: String?, message: String?, defaultValue: String?, result: android.webkit.JsPromptResult?,
                ): Boolean {
                    result?.cancel()
                    return true
                }
            }
            setDownloadListener(DownloadListener { _, _, _, _, _ ->
                Toast.makeText(this@PageViewActivity, R.string.mini_downloads_blocked, Toast.LENGTH_SHORT).show()
            })
        }
        root.addView(view, LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, 0, 1f))
        webView = view
        // Added once before the first load: an added or removed interface only appears in the
        // page after the next load, so pause/resume opens and closes it with bridgeActive alone.
        view.addJavascriptInterface(JsBridge(), BRIDGE_NAME)
        setContentView(root)
    }

    override fun onResume() {
        super.onResume()
        engine.observe(engineObserver)
        renderArrival()
        if (host == null) {
            host = PageHosts.create(intent)
            val h = host
            if (h == null || h.html() == null) {
                showNotice(getString(R.string.mini_page_could_not_open))
                return
            }
            titleView?.text = h.title()
            h.setListener(listener)
            h.closedReason()?.let { showAccessLost(it) }
            bridgeActive.set(true)
            loadPage(h)
        } else {
            val h = host!!
            h.setListener(listener)
            val lost = h.closedReason()
            if (lost != null) {
                showAccessLost(lost)
            } else if (noticeIsAccessLost) {
                noticeIsAccessLost = false
                noticeView?.visibility = View.GONE
                noticeView?.text = ""
            }
            bridgeActive.set(true)
            if (loadedOnce) {
                webView?.evaluateJavascript("window.__pwPost&&window.__pwPost();window.__pwState&&window.__pwState()", null)
            }
        }
    }

    private fun loadPage(h: PageHost) {
        val html = h.html() ?: return
        val prepared = String(PageHtml.prepare(html), Charsets.UTF_8)
        val origin = "https://${MiniProtocol.randomHex(8)}.page.mini.invalid/"
        loadedOnce = true
        webView?.loadDataWithBaseURL(origin, prepared, "text/html", "utf-8", null)
    }

    override fun onPause() {
        engine.observe(null)
        bridgeActive.set(false)
        host?.setListener(null)
        super.onPause()
    }

    private fun renderArrival() {
        val activeIn = engine.transfersList().filter { it.status == "active" && it.direction == "in" }
        if (activeIn.isEmpty()) {
            arrivalCard.visibility = View.GONE
            return
        }
        val t = activeIn.first()
        arrivalCard.visibility = View.VISIBLE
        showArrival(
            arrivalCard, look, t.pageId, t.title,
            engine.displayName(t.contact), t.received.size, t.count,
        )
    }

    private fun openMainIncoming() {
        startActivity(Intent(this, MainActivity::class.java).apply {
            putExtra(MainActivity.EXTRA_TAB, MainActivity.TAB_INCOMING)
            addFlags(Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP)
        })
    }

    override fun onDestroy() {
        bridgeActive.set(false)
        host?.setListener(null)
        webView?.let {
            it.stopLoading()
            it.loadUrl("about:blank")
            it.destroy()
        }
        webView = null
        super.onDestroy()
    }

    private fun showNotice(text: String) {
        noticeIsAccessLost = false
        noticeView?.text = text
        noticeView?.visibility = View.VISIBLE
    }

    private fun showAccessLost(text: String) {
        noticeIsAccessLost = true
        noticeView?.text = text
        noticeView?.visibility = View.VISIBLE
    }

    private fun mac(dp: Int): Int = (dp * resources.displayMetrics.density).toInt()

    private fun color(id: Int): Int = if (Build.VERSION.SDK_INT >= 23) getColor(id) else resources.getColor(id)

    private fun blockedResponse(): WebResourceResponse =
        WebResourceResponse("text/plain", "utf-8", 403, "Blocked", emptyMap(), ByteArrayInputStream(ByteArray(0)))

    private inner class JsBridge {
        private fun usable(): PageHost? = host?.takeIf { bridgeActive.get() }

        @JavascriptInterface
        fun context(): String = usable()?.let { safe { it.context().toString() } } ?: "{}"

        @JavascriptInterface
        fun list(): String = usable()?.let { h ->
            safe {
                val arr = h.list()
                org.json.JSONArray(arr.toString()).toString()
            }
        } ?: "[]"

        @JavascriptInterface
        fun post(raw: String?): Boolean {
            val h = usable() ?: return false
            if (raw == null || raw.length > 2048) return false
            val obj = try {
                JSONObject(raw)
            } catch (_: Exception) {
                return false
            }
            val compact = obj.toString()
            if (MiniProtocol.utf8Length(compact) > MiniProtocol.MAX_POST_BYTES) return false
            if (!postLimiter.allow(System.currentTimeMillis())) return false
            return safe { h.post(JSONObject(compact)) } ?: false
        }

        @JavascriptInterface
        fun state(): String = usable()?.let { safe { it.state().toString() } } ?: "{}"

        @JavascriptInterface
        fun storageGet(key: String?): String? {
            val h = usable() ?: return null
            if (key == null || key.isEmpty() || MiniProtocol.utf8Length(key) > MiniProtocol.MAX_KEY_BYTES) return null
            return safe { h.storageGet(key) }
        }

        @JavascriptInterface
        fun storageSet(key: String?, value: String?): String? {
            val h = usable() ?: return "closed"
            if (key == null || value == null) return "bad value"
            if (MiniProtocol.utf8Length(key) > MiniProtocol.MAX_KEY_BYTES) return "bad key"
            if (MiniProtocol.utf8Length(value) > MiniProtocol.MAX_STORAGE_BYTES) return "too large"
            if (!storageLimiter.allow(System.currentTimeMillis())) return "too fast"
            return safe { h.storageSet(key, value) }
        }

        private inline fun <T> safe(block: () -> T): T? = try {
            block()
        } catch (_: Exception) {
            null
        }
    }

    companion object {
        const val BRIDGE_NAME = "__pw"
        const val POST_PER_SECOND = 12
        const val STORAGE_PER_SECOND = 20
    }
}
