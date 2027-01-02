package org.estudely.pathweft

import android.annotation.SuppressLint
import android.app.Activity
import android.app.AlertDialog
import android.content.ActivityNotFoundException
import android.content.Intent
import android.content.pm.PackageManager
import android.content.res.ColorStateList
import android.net.Uri
import android.net.http.SslError
import android.os.Bundle
import android.view.Gravity
import android.view.View
import android.view.WindowManager
import android.webkit.DownloadListener
import android.webkit.GeolocationPermissions
import android.webkit.JsPromptResult
import android.webkit.JsResult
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
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.TextView
import android.widget.Toast
import androidx.webkit.ProxyConfig
import androidx.webkit.ProxyController
import androidx.webkit.WebViewFeature
import java.io.ByteArrayInputStream
import java.util.concurrent.ExecutorService
import java.util.concurrent.Executors

/** A vertical-only scroll area that wraps short content and scrolls once it is very tall. */
private class MaxHeightScrollView(context: android.content.Context, private val maxHeightPx: Int) : android.widget.ScrollView(context) {
    override fun onMeasure(widthMeasureSpec: Int, heightMeasureSpec: Int) {
        super.onMeasure(widthMeasureSpec, MeasureSpec.makeMeasureSpec(maxHeightPx, MeasureSpec.AT_MOST))
    }
}

/**
 * The locked page viewer in its own process `:viewer`. It binds no service or node and receives only
 * plain bar strings and HTML bytes; it never receives a page key, identity, contact list or page data.
 * Scripts, storage, network loads, automatic navigation, downloads, permissions and windows are all
 * blocked. The slim native bar above the page never has the page over it. Links work only by a tap:
 * http/https asks before opening the browser, pathweft links go back to the caller, and every other
 * scheme does nothing. Bar actions are returned to the calling screen as plain result actions.
 */
class PageViewerActivity : Activity() {
    private var webView: WebView? = null
    private lateinit var look: Look
    private var openDialog: AlertDialog? = null
    private var pendingUpdate: Intent? = null
    private var newerButton: TextView? = null
    private var proxyState = PROXY_STARTING
    private var proxyExecutor: ExecutorService? = null

    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        look = Look(this)
        // The proxy override applies to this whole process, before the first WebView is made.
        setupDeadProxy()
    }

    /**
     * Every request of every WebView in :viewer goes to a dead proxy on this phone, with no direct
     * fallback and no implicit bypass. The page is loaded only in the listener callback.
     */
    private fun setupDeadProxy() {
        if (!WebViewFeature.isFeatureSupported(WebViewFeature.PROXY_OVERRIDE)) {
            proxyState = PROXY_UNSUPPORTED
            showIntent()
            return
        }
        val executor = Executors.newSingleThreadExecutor { task ->
            Thread(task, "viewer-proxy").apply { isDaemon = true }
        }
        proxyExecutor = executor
        val config = ProxyConfig.Builder()
            .addProxyRule(DEAD_PROXY)
            .removeImplicitRules()
            .build()
        try {
            ProxyController.getInstance().setProxyOverride(config, executor) {
                runOnUiThread {
                    if (proxyState == PROXY_STARTING) {
                        proxyState = PROXY_READY
                        if (!isFinishing && !isDestroyed) showIntent()
                    }
                }
            }
        } catch (_: Throwable) {
            proxyState = PROXY_UNSUPPORTED
            showIntent()
        }
    }

    /** A newer version or a take-down arrived on the calling screen while this viewer is open. */
    override fun onNewIntent(newIntent: Intent) {
        super.onNewIntent(newIntent)
        val html = newIntent.getByteArrayExtra(EXTRA_HTML)
        val gone = newIntent.getBooleanExtra(EXTRA_GONE, false) || html == null || html.isEmpty()
        if (gone) {
            // Taken down while open: replace the page by the notice at once.
            pendingUpdate = null
            setIntent(newIntent)
            if (proxyState != PROXY_STARTING) showIntent()
        } else {
            // Newer live version: the bar says "New version"; a tap loads it.
            pendingUpdate = newIntent
            newerButton?.visibility = View.VISIBLE
        }
    }

    private fun applyPendingUpdate() {
        val next = pendingUpdate ?: return
        pendingUpdate = null
        setIntent(next)
        if (proxyState != PROXY_STARTING) showIntent()
    }

    private fun showIntent() {
        if (proxyState == PROXY_STARTING) return
        openDialog?.dismiss()
        openDialog = null
        webView?.let {
            it.stopLoading()
            it.loadUrl("about:blank")
            it.destroy()
        }
        webView = null
        newerButton = null
        val html = intent.getByteArrayExtra(EXTRA_HTML)
        val gone = intent.getBooleanExtra(EXTRA_GONE, false) || html == null || html.isEmpty()
        val preview = intent.getBooleanExtra(EXTRA_PREVIEW, false)
        val own = intent.getBooleanExtra(EXTRA_OWN, false)
        val updates = intent.getBooleanExtra(EXTRA_UPDATES, false)
        val conflict = intent.getBooleanExtra(EXTRA_CONFLICT, false)
        val shared = intent.getBooleanExtra(EXTRA_SHARED, false)
        // Debug-only proof switch: load the page raw, without PageHtml and without CSP.
        val raw = BuildConfig.DEBUG && intent.getBooleanExtra(EXTRA_RAW, false)
        var prepared: String? = null
        var refusal: String? = null
        if (!gone) {
            val bytes = requireNotNull(html)
            val text = String(bytes, Charsets.UTF_8)
            if (proxyState == PROXY_READY) {
                if (raw) {
                    // Debug-only proof switch; no page content is logged.
                    android.util.Log.i("PageViewerProof", "raw debug load")
                    prepared = text
                } else {
                    val out = PageHtml.prepare(bytes)
                    if (out == null) refusal = getString(R.string.pages_cannot_show_safely)
                    else prepared = String(out, Charsets.UTF_8)
                }
            } else if (!raw && !PageHtml.containsForbiddenTag(text)) {
                val out = PageHtml.prepare(bytes)
                if (out == null) refusal = getString(R.string.pages_cannot_show_safely)
                else prepared = String(out, Charsets.UTF_8)
            } else {
                refusal = getString(R.string.pages_webview_update)
            }
        }

        val root = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(look.ground)
        }
        root.addView(buildBar(gone, preview, own, updates, conflict, shared), LinearLayout.LayoutParams(
            LinearLayout.LayoutParams.MATCH_PARENT,
            LinearLayout.LayoutParams.WRAP_CONTENT,
        ))
        root.addView(View(this).apply { setBackgroundColor(look.line) }, LinearLayout.LayoutParams(
            LinearLayout.LayoutParams.MATCH_PARENT,
            1.coerceAtLeast(look.px(1f)),
        ))
        if (gone) {
            val notice = look.label(16f, look.soft, look.semibold).apply {
                id = R.id.pages_notice
                text = getString(R.string.pages_taken_down)
                gravity = Gravity.CENTER
                setPadding(look.px(20f), look.px(24f), look.px(20f), look.px(24f))
            }
            root.addView(notice, LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.MATCH_PARENT,
            ))
        } else if (refusal != null) {
            val notice = look.label(16f, look.soft, look.semibold).apply {
                id = R.id.pages_notice
                text = refusal
                gravity = Gravity.CENTER
                setPadding(look.px(20f), look.px(24f), look.px(20f), look.px(24f))
            }
            root.addView(notice, LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.MATCH_PARENT,
            ))
        } else {
            val view = createLockedWebView()
            root.addView(view, LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                0,
                1f,
            ))
            webView = view
            view.loadDataWithBaseURL(PageHtml.ORIGIN, requireNotNull(prepared), "text/html", "utf-8", null)
        }
        if (pendingUpdate != null) newerButton?.visibility = View.VISIBLE
        setScreen(root)
    }

    private fun finishWith(action: String) {
        setResult(RESULT_OK, Intent().putExtra(EXTRA_RESULT_ACTION, action))
        finish()
    }

    private fun buildBar(gone: Boolean, preview: Boolean, own: Boolean, updates: Boolean, conflict: Boolean,
                         shared: Boolean): LinearLayout {
        val bar = LinearLayout(this).apply {
            id = R.id.pages_bar
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(look.ground)
            setPadding(look.px(8f), look.px(4f), look.px(8f), look.px(6f))
        }
        val top = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            minimumHeight = look.px(48f)
        }
        // Same back arrow icon as in a chat.
        val back = ImageView(this).apply {
            id = R.id.pages_back
            setImageResource(R.drawable.ic_chat_back)
            imageTintList = ColorStateList.valueOf(look.ink)
            scaleType = ImageView.ScaleType.CENTER
            background = look.press(null)
            contentDescription = getString(R.string.pages_back)
            minimumWidth = look.px(48f)
            minimumHeight = look.px(48f)
            isClickable = true
            isFocusable = true
            speaksAsButton()
            setOnClickListener { finishWith(ACTION_BACK) }
        }
        val title = look.label(18f, look.ink, look.semibold).apply {
            id = R.id.pages_title
            text = PageHtml.cleanLine(intent.getStringExtra(EXTRA_TITLE).orEmpty(), 80)
            maxLines = 2
            ellipsize = android.text.TextUtils.TruncateAt.END
            setPadding(look.px(4f), 0, look.px(4f), 0)
        }
        top.addView(back, LinearLayout.LayoutParams(look.px(48f), look.px(48f)))
        top.addView(title, LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f))
        if (preview) {
            val send = Button(this).apply {
                id = R.id.pages_send
                text = if (intent.getBooleanExtra(EXTRA_PREVIEW_PUBLISH, false)) getString(R.string.pages_publish)
                else getString(R.string.pages_send)
                isAllCaps = false
                minimumHeight = look.px(48f)
                typeface = look.semibold
                setTextColor(look.live)
                background = look.press(null)
                setOnClickListener { finishWith(ACTION_SEND) }
            }
            top.addView(send, LinearLayout.LayoutParams(LinearLayout.LayoutParams.WRAP_CONTENT, look.px(48f)))
        } else {
            val menu = ImageView(this).apply {
                id = R.id.pages_menu
                setImageResource(R.drawable.ic_chat_more)
                imageTintList = ColorStateList.valueOf(look.ink)
                scaleType = ImageView.ScaleType.CENTER
                background = look.press(null)
                contentDescription = getString(R.string.chat_screen_menu)
                minimumWidth = look.px(48f)
                minimumHeight = look.px(48f)
                isClickable = true
                isFocusable = true
                speaksAsButton()
                setOnClickListener { showMenu(this, gone, own, updates, shared) }
            }
            top.addView(menu, LinearLayout.LayoutParams(look.px(48f), look.px(48f)))
        }
        bar.addView(top, LinearLayout.LayoutParams(
            LinearLayout.LayoutParams.MATCH_PARENT,
            LinearLayout.LayoutParams.WRAP_CONTENT,
        ))
        if (conflict) {
            val warning = look.label(13.5f, look.wait, look.semibold).apply {
                id = R.id.pages_conflict
                text = getString(R.string.pages_conflict_warning)
                setPadding(look.px(4f), 0, look.px(4f), look.px(4f))
                setLineSpacing(0f, 1.05f)
            }
            bar.addView(warning, LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.WRAP_CONTENT,
            ))
        }
        val newer = look.label(14f, look.live, look.semibold).apply {
            id = R.id.pages_newer
            text = getString(R.string.pages_new_version)
            gravity = Gravity.CENTER_VERTICAL
            minHeight = look.px(48f)
            minimumHeight = look.px(48f)
            setPadding(look.px(8f), 0, look.px(8f), 0)
            background = look.press(null)
            isClickable = true
            isFocusable = true
            speaksAsButton()
            visibility = View.GONE
            setOnClickListener { applyPendingUpdate() }
        }
        newerButton = newer
        bar.addView(newer, LinearLayout.LayoutParams(
            LinearLayout.LayoutParams.MATCH_PARENT,
            LinearLayout.LayoutParams.WRAP_CONTENT,
        ))
        // Row 2: the author line, never cut off.
        val authorText = PageHtml.cleanLine(intent.getStringExtra(EXTRA_AUTHOR).orEmpty(), 80).let { raw ->
            // Keep the suffix; PageHtml.cleanLine bounds only extreme text, so re-read the full plain string.
            val clean = PageHtml.cleanLine(intent.getStringExtra(EXTRA_AUTHOR).orEmpty(), 200)
            if (clean.isEmpty()) raw else clean
        }
        if (authorText.isNotEmpty()) {
            val author = look.label(13.5f, look.soft).apply {
                id = R.id.pages_author
                text = authorText
                setPadding(look.px(4f), 0, look.px(4f), 0)
                setLineSpacing(0f, 1.05f)
            }
            bar.addView(author, LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.WRAP_CONTENT,
            ))
        }
        // Row 3: "Passed on by …" and the date on one further line.
        val passedText = PageHtml.cleanLine(intent.getStringExtra(EXTRA_PASSED).orEmpty(), 200)
        val dateText = PageHtml.cleanLine(intent.getStringExtra(EXTRA_DATE).orEmpty(), 120)
        val endText = PageHtml.cleanLine(intent.getStringExtra(EXTRA_END).orEmpty(), 120)
        val dateWhole = listOfNotNull(dateText.takeIf { it.isNotEmpty() }, endText.takeIf { it.isNotEmpty() })
            .joinToString(" · ")
        if (passedText.isNotEmpty() || dateWhole.isNotEmpty()) {
            val small = LinearLayout(this).apply {
                orientation = if (resources.configuration.fontScale >= 1.5f) LinearLayout.VERTICAL else LinearLayout.HORIZONTAL
                gravity = Gravity.CENTER_VERTICAL
                setPadding(look.px(4f), 0, look.px(4f), look.px(2f))
            }
            if (passedText.isNotEmpty()) {
                small.addView(look.label(12.5f, look.soft).apply {
                    id = R.id.pages_passed
                    text = passedText
                }, if (small.orientation == LinearLayout.HORIZONTAL)
                    LinearLayout.LayoutParams(LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT)
                else LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT))
            }
            if (dateWhole.isNotEmpty()) {
                small.addView(look.label(12.5f, look.soft).apply {
                    id = R.id.pages_date
                    text = dateWhole
                }, if (small.orientation == LinearLayout.HORIZONTAL)
                    LinearLayout.LayoutParams(LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT)
                        .apply { if (passedText.isNotEmpty()) marginStart = look.px(10f) }
                else LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT))
            }
            bar.addView(small, LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.WRAP_CONTENT,
            ))
        }
        return bar
    }

    private fun showMenu(anchor: View, gone: Boolean, own: Boolean, updates: Boolean, shared: Boolean) {
        val entries = mutableListOf<Triple<Int, Int, () -> Unit>>()
        for (entry in PageModel.pageMenu(own, gone, updates, shared)) {
            if (entry.id == R.id.pages_stop_publishing) {
                entries += Triple(entry.id, entry.label) { confirmStopPublishing() }
                continue
            }
            val action = when (entry.id) {
                R.id.pages_report -> ACTION_REPORT
                R.id.pages_block -> ACTION_BLOCK
                R.id.pages_delete -> ACTION_DELETE
                R.id.pages_pass_on -> ACTION_PASS_ON
                R.id.pages_new_version -> ACTION_NEW_VERSION
                R.id.pages_take_down -> ACTION_TAKE_DOWN
                R.id.pages_publish_contacts -> ACTION_SHARE
                else -> null
            } ?: continue
            entries += Triple(entry.id, entry.label) { finishWith(action) }
        }
        if (entries.isEmpty()) return
        showChatMenu(anchor, look, entries, Gravity.END)
    }

    /** Ask before stopping publishing for all contacts (E-148 V); confirmed returns ACTION_UNSHARE to the caller. */
    private fun confirmStopPublishing() {
        AlertDialog.Builder(this)
            .setTitle(R.string.pages_stop_publishing_title)
            .setMessage(R.string.pages_stop_publishing_body)
            .setNegativeButton(R.string.pages_cancel, null)
            .setPositiveButton(R.string.pages_stop_publishing) { _, _ -> finishWith(ACTION_UNSHARE) }
            .show()
    }

    private fun showOpenDialog(address: PageModel.BrowserAddress) {
        if (openDialog?.isShowing == true) return
        val styled = android.text.SpannableStringBuilder(address.text)
        if (address.hostStart >= 0 && address.hostEnd > address.hostStart && address.hostEnd <= styled.length) {
            styled.setSpan(android.text.style.StyleSpan(android.graphics.Typeface.BOLD),
                address.hostStart, address.hostEnd, android.text.Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
        }
        val words = look.label(15f, look.ink).apply {
            id = R.id.pages_open_address
            text = styled
            maxLines = Int.MAX_VALUE
            ellipsize = null
            setHorizontallyScrolling(false)
            setTextIsSelectable(true)
            setLineSpacing(0f, 1.15f)
            setPadding(look.px(20f), look.px(8f), look.px(20f), look.px(8f))
        }
        val scroller = MaxHeightScrollView(this, look.px(200f)).apply {
            id = R.id.pages_open_scroll
            isVerticalScrollBarEnabled = true
            isHorizontalScrollBarEnabled = false
            addView(words, android.widget.FrameLayout.LayoutParams(
                android.widget.FrameLayout.LayoutParams.MATCH_PARENT, android.widget.FrameLayout.LayoutParams.WRAP_CONTENT))
        }
        val shownAt = android.os.SystemClock.uptimeMillis()
        val dialog = AlertDialog.Builder(this)
            .setTitle(R.string.pages_open_title)
            .setView(scroller)
            .setNegativeButton(R.string.pages_cancel, null)
            .setPositiveButton(R.string.pages_open_button) { _, _ ->
                if (!PageModel.openTapAllowed(shownAt, android.os.SystemClock.uptimeMillis())) return@setPositiveButton
                openInBrowser(address.text)
            }
            .setOnDismissListener { openDialog = null }
            .create()
        dialog.setOnShowListener {
            val open = dialog.getButton(AlertDialog.BUTTON_POSITIVE)
            open.id = R.id.pages_open_button
            open.isEnabled = false
            open.postDelayed({ if (dialog.isShowing) open.isEnabled = true }, PageModel.OPEN_GUARD_MS)
        }
        openDialog = dialog
        dialog.show()
    }

    /** Opens only an external browser, with CATEGORY_BROWSABLE, no referrer and no extras; never Pathweft itself. */
    private fun openInBrowser(address: String) {
        val intent = Intent(Intent.ACTION_VIEW, Uri.parse(address)).addCategory(Intent.CATEGORY_BROWSABLE)
        val matches = packageManager.queryIntentActivities(intent, PackageManager.MATCH_DEFAULT_ONLY)
            .mapNotNull { it.activityInfo?.packageName }
        val defaultPackage = try {
            packageManager.resolveActivity(intent, PackageManager.MATCH_DEFAULT_ONLY)?.activityInfo?.packageName
        } catch (_: Exception) { null }
        val target = PageModel.browserPackage(packageName, defaultPackage, matches)
        if (target == null) {
            Toast.makeText(this, R.string.pages_no_browser, Toast.LENGTH_SHORT).show()
            return
        }
        intent.setPackage(target)
        try {
            startActivity(intent)
        } catch (_: ActivityNotFoundException) {
            Toast.makeText(this, R.string.pages_no_browser, Toast.LENGTH_SHORT).show()
        } catch (_: SecurityException) {
            // Refused by the system: nothing happens.
        }
    }

    private fun openPageLink(url: String) {
        setResult(RESULT_OK, Intent().putExtra(EXTRA_RESULT_ACTION, ACTION_OPEN_LINK).putExtra(EXTRA_LINK, url))
        finish()
    }

    @SuppressLint("SetJavaScriptEnabled")
    private fun createLockedWebView(): WebView {
        val view = WebView(this).apply {
            id = R.id.pages_webview
            setBackgroundColor(look.ground)
            isLongClickable = false
            settings.apply {
                javaScriptEnabled = false
                domStorageEnabled = false
                @Suppress("DEPRECATION")
                databaseEnabled = false
                allowFileAccess = false
                allowContentAccess = false
                blockNetworkLoads = true
                blockNetworkImage = true
                @Suppress("DEPRECATION")
                setNetworkAvailable(false)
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
                useWideViewPort = false
                @Suppress("DEPRECATION")
                setAllowFileAccessFromFileURLs(false)
                @Suppress("DEPRECATION")
                setAllowUniversalAccessFromFileURLs(false)
            }
            webViewClient = object : WebViewClient() {
                override fun shouldInterceptRequest(view: WebView?, request: WebResourceRequest?): WebResourceResponse? {
                    if (request?.url?.scheme?.lowercase() == "data") return null
                    return blockedResponse()
                }

                override fun shouldOverrideUrlLoading(view: WebView?, request: WebResourceRequest?): Boolean {
                    if (request == null) return true
                    // Only a tapped main-frame link that is not a redirect counts; automatic navigation never does.
                    if (!request.isForMainFrame || request.isRedirect || !request.hasGesture()) return true
                    val uri = request.url ?: return true
                    val raw = uri.toString()
                    val scheme = uri.scheme?.lowercase().orEmpty()
                    // Links inside the page (#part) scroll in the same page.
                    if (raw.startsWith(PageHtml.ORIGIN + "#")) return false
                    if (scheme == "http" || scheme == "https") {
                        // Our own invalid origin is not a web address to open.
                        if (uri.host.equals("pages.invalid", ignoreCase = true)) return true
                        val address = PageModel.browserAddressParts(raw)
                        if (address == null) {
                            Toast.makeText(this@PageViewerActivity, R.string.pages_address_wrong, Toast.LENGTH_SHORT).show()
                            return true
                        }
                        showOpenDialog(address)
                        return true
                    }
                    if (scheme == "pathweft") {
                        if (PageModel.parsePageLink(raw) != null) openPageLink(raw)
                        return true
                    }
                    // Every other scheme (intent, file, content, javascript, data, tel, sms, market, unknown) does nothing.
                    return true
                }

                @Deprecated("Deprecated in Java")
                override fun shouldOverrideUrlLoading(view: WebView?, url: String?): Boolean = true

                override fun onReceivedSslError(view: WebView?, handler: SslErrorHandler?, error: SslError?) {
                    handler?.cancel()
                }

                override fun onRenderProcessGone(view: WebView?, detail: RenderProcessGoneDetail?): Boolean {
                    finishWith(ACTION_BACK)
                    return true
                }
            }
            webChromeClient = object : WebChromeClient() {
                override fun onPermissionRequest(request: PermissionRequest?) { request?.deny() }
                override fun onGeolocationPermissionsShowPrompt(origin: String?, callback: GeolocationPermissions.Callback?) {
                    callback?.invoke(origin, false, false)
                }
                override fun onJsAlert(view: WebView?, url: String?, message: String?, result: JsResult?): Boolean {
                    result?.confirm(); return true
                }
                override fun onJsConfirm(view: WebView?, url: String?, message: String?, result: JsResult?): Boolean {
                    result?.cancel(); return true
                }
                override fun onJsPrompt(
                    view: WebView?, url: String?, message: String?, defaultValue: String?, result: JsPromptResult?,
                ): Boolean {
                    result?.cancel(); return true
                }
                override fun onCreateWindow(
                    view: WebView?, isDialog: Boolean, isUserGesture: Boolean, resultMsg: android.os.Message?,
                ): Boolean = false
            }
            setDownloadListener(DownloadListener { _, _, _, _, _ ->
                Toast.makeText(this@PageViewerActivity, R.string.pages_downloads_blocked, Toast.LENGTH_SHORT).show()
            })
        }
        return view
    }

    override fun onPause() {
        webView?.let { it.onPause(); it.pauseTimers() }
        super.onPause()
    }

    override fun onResume() {
        super.onResume()
        webView?.let { it.resumeTimers(); it.onResume() }
    }

    override fun onDestroy() {
        openDialog?.dismiss()
        openDialog = null
        webView?.let {
            it.stopLoading()
            it.loadUrl("about:blank")
            it.destroy()
        }
        webView = null
        proxyExecutor?.shutdownNow()
        proxyExecutor = null
        super.onDestroy()
    }

    private fun blockedResponse(): WebResourceResponse =
        WebResourceResponse("text/plain", "utf-8", 403, "Blocked", emptyMap(), ByteArrayInputStream(ByteArray(0)))

    companion object {
        const val EXTRA_HTML = "html"
        const val EXTRA_TITLE = "title"
        const val EXTRA_AUTHOR = "author"
        const val EXTRA_PASSED = "passed"
        const val EXTRA_DATE = "date"
        const val EXTRA_END = "end"
        const val EXTRA_GONE = "gone"
        const val EXTRA_OWN = "own"
        const val EXTRA_PREVIEW = "preview"
        const val EXTRA_UPDATES = "updates"
        const val EXTRA_CONFLICT = "conflict"
        const val EXTRA_SHARED = "shared"
        const val EXTRA_PREVIEW_PUBLISH = "preview_publish"
        const val EXTRA_RAW = "raw_debug"
        const val EXTRA_RESULT_ACTION = "pages_action"
        const val EXTRA_LINK = "pages_link"
        const val ACTION_BACK = "back"
        const val ACTION_SEND = "send"
        const val ACTION_REPORT = "report"
        const val ACTION_BLOCK = "block"
        const val ACTION_DELETE = "delete"
        const val ACTION_PASS_ON = "pass_on"
        const val ACTION_NEW_VERSION = "new_version"
        const val ACTION_TAKE_DOWN = "take_down"
        const val ACTION_SHARE = "share"
        const val ACTION_UNSHARE = "unshare"
        const val ACTION_OPEN_LINK = "open_link"
        private const val DEAD_PROXY = "127.0.0.1:9"
        private const val PROXY_STARTING = 0
        private const val PROXY_READY = 1
        private const val PROXY_UNSUPPORTED = 2
    }
}
