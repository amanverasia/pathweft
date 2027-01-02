package org.estudely.pathweft.mini

import android.app.Activity
import android.content.Intent
import android.graphics.Color
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.net.Uri
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.provider.OpenableColumns
import android.text.Editable
import android.text.InputType
import android.text.TextWatcher
import android.util.TypedValue
import android.view.Gravity
import android.view.View
import android.view.WindowInsets
import android.widget.Button
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView

class EditorActivity : Activity() {
    private lateinit var engine: MiniEngine
    private lateinit var look: MiniLook
    private val main = Handler(Looper.getMainLooper())
    private var pageId: String? = null
    private lateinit var titleInput: EditText
    private lateinit var textInput: EditText
    private lateinit var htmlInput: EditText
    private lateinit var sizeView: TextView
    private lateinit var errorView: TextView
    private lateinit var colourRow: LinearLayout
    private lateinit var arrivalCard: LinearLayout
    private var selectedColor = DEFAULT_COLOR
    private var pickedTooLarge = false
    private var pickedError: String? = null
    private val observer = EngineObserver {
        main.post {
            if (!isFinishing && !isDestroyed) renderArrival()
        }
    }

    private data class Swatch(val hex: String, val name: String)

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        engine = (application as MiniApp).engine
        look = MiniLook(this)
        pageId = intent.getStringExtra(EXTRA_PAGE_ID)
        val existing = pageId?.let { engine.pageRecord(it) }
        if (existing != null) {
            selectedColor = palette.firstOrNull { it.hex.equals(existing.color, ignoreCase = true) }?.hex ?: existing.color
        }
        val pad = mac(16)
        val outer = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(look.ground)
            setOnApplyWindowInsetsListener { view, insets ->
                val bars = insets.getInsets(WindowInsets.Type.systemBars() or WindowInsets.Type.ime())
                view.setPadding(bars.left + pad, bars.top + pad, bars.right + pad, bars.bottom + pad)
                insets
            }
        }
        arrivalCard = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            visibility = View.GONE
            isClickable = true
            isFocusable = true
            setOnClickListener { openReceiving() }
        }
        outer.addView(arrivalCard, LinearLayout.LayoutParams(
            LinearLayout.LayoutParams.MATCH_PARENT,
            LinearLayout.LayoutParams.WRAP_CONTENT,
        ).apply { bottomMargin = mac(10) })

        val root = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        root.addView(look.label(24f, look.ink, look.bold).apply {
            text = getString(R.string.mini_editor_title)
            look.heading(this)
        })

        root.addView(label(getString(R.string.mini_field_title)))
        titleInput = EditText(this).apply {
            id = R.id.mini_editor_title
            hint = getString(R.string.mini_field_title)
            isSingleLine = true
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_CAP_SENTENCES
            look.field(this, 17f)
            minHeight = look.px(48f)
        }
        root.addView(titleInput, LinearLayout.LayoutParams(
            LinearLayout.LayoutParams.MATCH_PARENT,
            LinearLayout.LayoutParams.WRAP_CONTENT,
        ))

        root.addView(label(getString(R.string.mini_editor_colour_heading)))
        colourRow = LinearLayout(this).apply {
            id = R.id.mini_editor_colour
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
        }
        root.addView(colourRow, LinearLayout.LayoutParams(
            LinearLayout.LayoutParams.MATCH_PARENT,
            LinearLayout.LayoutParams.WRAP_CONTENT,
        ))
        buildSwatches()

        root.addView(label(getString(R.string.mini_field_text)))
        textInput = EditText(this).apply {
            id = R.id.mini_editor_text
            hint = getString(R.string.mini_field_text)
            minLines = 3
            maxLines = 6
            gravity = Gravity.TOP
            isVerticalScrollBarEnabled = true
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_MULTI_LINE
            look.field(this, 17f)
        }
        root.addView(textInput, LinearLayout.LayoutParams(
            LinearLayout.LayoutParams.MATCH_PARENT,
            LinearLayout.LayoutParams.WRAP_CONTENT,
        ))

        root.addView(look.label(16f, look.ink, look.semibold).apply {
            text = getString(R.string.mini_editor_html_heading)
            setPadding(0, mac(18), 0, mac(6))
            look.heading(this)
        })
        htmlInput = EditText(this).apply {
            id = R.id.mini_editor_html
            hint = getString(R.string.mini_editor_html_hint)
            minLines = 4
            maxLines = 8
            gravity = Gravity.TOP
            isVerticalScrollBarEnabled = true
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_MULTI_LINE or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
            look.field(this, 14f)
        }
        root.addView(htmlInput, LinearLayout.LayoutParams(
            LinearLayout.LayoutParams.MATCH_PARENT,
            LinearLayout.LayoutParams.WRAP_CONTENT,
        ))

        val pick = look.button(MiniButtonStyle.QUIET).apply {
            id = R.id.mini_editor_pick
            text = getString(R.string.mini_editor_pick)
            setOnClickListener { pickHtmlFile() }
        }
        root.addView(pick, LinearLayout.LayoutParams(
            LinearLayout.LayoutParams.MATCH_PARENT,
            LinearLayout.LayoutParams.WRAP_CONTENT,
        ).apply { topMargin = mac(8) })

        sizeView = look.label(15f, look.soft).apply {
            id = R.id.mini_editor_size
            setPadding(0, mac(10), 0, mac(6))
        }
        root.addView(sizeView)

        val buttons = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(0, mac(6), 0, 0)
        }
        val cancel = look.button(MiniButtonStyle.QUIET).apply {
            id = R.id.mini_editor_cancel
            text = getString(R.string.mini_cancel)
            setOnClickListener { finish() }
        }
        val save = look.button(MiniButtonStyle.GO).apply {
            id = R.id.mini_editor_save
            text = getString(R.string.mini_save_page)
            setOnClickListener { savePage() }
        }
        buttons.addView(cancel, LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f))
        buttons.addView(save, LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1.2f).apply {
            marginStart = mac(8)
        })
        root.addView(buttons)

        errorView = look.label(15f, look.wait, look.semibold).apply {
            id = R.id.mini_editor_error
            visibility = View.GONE
            setPadding(mac(12), mac(10), mac(12), mac(10))
            background = look.fill(look.waitTint, 12f)
        }
        root.addView(errorView, LinearLayout.LayoutParams(
            LinearLayout.LayoutParams.MATCH_PARENT,
            LinearLayout.LayoutParams.WRAP_CONTENT,
        ).apply { topMargin = mac(10) })

        // Load an existing non-built-in page when editing.
        if (existing != null) {
            titleInput.setText(existing.title)
            if (existing.source == "made") {
                textInput.setText(existing.text)
            } else {
                val bytes = engine.pageHtml(existing.id)
                if (bytes != null) htmlInput.setText(String(bytes, Charsets.UTF_8))
            }
        }

        htmlInput.addTextChangedListener(object : TextWatcher {
            override fun beforeTextChanged(s: CharSequence?, start: Int, count: Int, after: Int) {}
            override fun onTextChanged(s: CharSequence?, start: Int, before: Int, count: Int) {}
            override fun afterTextChanged(s: Editable?) {
                pickedTooLarge = false
                pickedError = null
                updateSize()
            }
        })
        updateSize()
        val scroll = ScrollView(this).apply {
            isVerticalScrollBarEnabled = false
            addView(root)
        }
        outer.addView(scroll, LinearLayout.LayoutParams(
            LinearLayout.LayoutParams.MATCH_PARENT, 0, 1f,
        ))
        setContentView(outer)
    }

    override fun onResume() {
        super.onResume()
        engine.observe(observer)
        renderArrival()
    }

    override fun onPause() {
        engine.observe(null)
        super.onPause()
    }

    private fun label(text: String): TextView = look.label(15.5f, look.soft, look.semibold).apply {
        this.text = text
        setPadding(0, mac(14), 0, mac(6))
    }

    private fun buildSwatches() {
        colourRow.removeAllViews()
        val list = palette.toMutableList()
        if (list.none { it.hex.equals(selectedColor, ignoreCase = true) }) {
            list.add(0, Swatch(selectedColor, "Current"))
        }
        for (sw in list) {
            val chosen = sw.hex.equals(selectedColor, ignoreCase = true)
            val swatch = TextView(this).apply {
                text = if (chosen) "\u2713" else ""
                setTextSize(TypedValue.COMPLEX_UNIT_SP, 18f)
                setTextColor(Color.WHITE)
                typeface = look.bold
                gravity = Gravity.CENTER
                includeFontPadding = false
                background = GradientDrawable().apply {
                    shape = GradientDrawable.OVAL
                    setColor(try { Color.parseColor(sw.hex) } catch (_: Exception) { look.none })
                    if (chosen) setStroke(look.px(3f), look.ink)
                }
                contentDescription = if (chosen) {
                    getString(R.string.mini_colour_tapped) + " " + sw.name
                } else {
                    sw.name
                }
                setOnClickListener {
                    selectedColor = sw.hex
                    buildSwatches()
                }
            }
            colourRow.addView(swatch, LinearLayout.LayoutParams(look.px(46f), look.px(46f)).apply {
                marginEnd = mac(6)
                topMargin = mac(2)
                bottomMargin = mac(2)
            })
        }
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

    private fun openReceiving() {
        startActivity(Intent(this, MainActivity::class.java).apply {
            putExtra(MainActivity.EXTRA_TAB, MainActivity.TAB_INCOMING)
            addFlags(Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP)
        })
    }

    private fun currentHtml(): String? {
        val s = htmlInput.text.toString()
        return s.takeIf { it.isNotBlank() }
    }

    private fun updateSize() {
        val html = currentHtml()
        if (html == null) {
            val err = if (pickedTooLarge) pickedError else null
            if (err != null) {
                sizeView.text = err
                sizeView.setTextColor(look.wait)
                sizeView.typeface = look.medium
            } else {
                sizeView.text = getString(R.string.mini_editor_size_none)
                sizeView.setTextColor(look.soft)
                sizeView.typeface = look.text
            }
            return
        }
        val bytes = html.toByteArray(Charsets.UTF_8)
        if (bytes.size > MiniProtocol.MAX_UNCOMPRESSED_BYTES) {
            sizeView.text = getString(R.string.mini_page_raw_too_big)
            sizeView.setTextColor(look.wait)
            sizeView.typeface = look.medium
            return
        }
        val gz = MiniProtocol.gzip(bytes).size
        if (gz > MiniProtocol.MAX_GZIP_BYTES) {
            sizeView.text = getString(R.string.mini_page_too_big, ceilKb(gz))
            sizeView.setTextColor(look.wait)
            sizeView.typeface = look.medium
        } else {
            sizeView.text = getString(R.string.mini_editor_size_ok, ceilKb(gz))
            sizeView.setTextColor(look.ink)
            sizeView.typeface = look.medium
        }
    }

    private fun ceilKb(bytes: Int): Int = (bytes + 1023) / 1024

    private fun pickHtmlFile() {
        val intent = Intent(Intent.ACTION_OPEN_DOCUMENT).apply {
            addCategory(Intent.CATEGORY_OPENABLE)
            type = "*/*"
            putExtra(Intent.EXTRA_MIME_TYPES, arrayOf("text/html", "application/xhtml+xml", "text/plain"))
        }
        @Suppress("DEPRECATION")
        startActivityForResult(intent, REQUEST_PICK)
    }

    @Deprecated("Deprecated in Java")
    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        super.onActivityResult(requestCode, resultCode, data)
        if (requestCode != REQUEST_PICK || resultCode != RESULT_OK) return
        val uri: Uri = data?.data ?: return
        val bytes = try {
            contentResolver.openInputStream(uri)?.use { inp ->
                val out = java.io.ByteArrayOutputStream()
                val buf = ByteArray(8192)
                var total = 0
                while (true) {
                    val n = inp.read(buf)
                    if (n < 0) break
                    total += n
                    if (total > PICK_MAX_BYTES) break
                    out.write(buf, 0, n)
                }
                out.toByteArray()
            }
        } catch (_: Exception) {
            null
        }
        if (bytes == null) {
            showError("Could not read that file.")
            return
        }
        if (titleInput.text.isBlank()) {
            val name = displayName(uri)
            val base = name?.substringBeforeLast('.')?.takeIf { it.isNotBlank() }
            if (base != null) titleInput.setText(base)
        }
        val tooLarge = engine.htmlTooLargeMessage(bytes)
        if (tooLarge != null) {
            // Do not dump a too-large page into the editor: show the clear message instead and keep
            // Save/Cancel reachable.
            htmlInput.setText("")
            pickedTooLarge = true
            pickedError = tooLarge
            sizeView.text = tooLarge
            showError(tooLarge)
            return
        }
        pickedTooLarge = false
        pickedError = null
        htmlInput.setText(String(bytes, Charsets.UTF_8))
        errorView.visibility = View.GONE
        updateSize()
    }

    private fun displayName(uri: Uri): String? {
        try {
            contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { c ->
                if (c.moveToFirst()) {
                    val idx = c.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                    if (idx >= 0) return c.getString(idx)
                }
            }
        } catch (_: Exception) {
        }
        return uri.lastPathSegment
    }

    private fun savePage() {
        if (pickedTooLarge) {
            showError(pickedError ?: getString(R.string.mini_page_raw_too_big))
            return
        }
        val html = currentHtml()
        val htmlBytes = html?.toByteArray(Charsets.UTF_8)
        val result = engine.savePage(
            existingId = pageId,
            titleRaw = titleInput.text.toString(),
            textRaw = textInput.text.toString(),
            colorRaw = selectedColor,
            htmlBytes = htmlBytes,
        )
        if (result.error != null) {
            showError(result.error)
            return
        }
        setResult(RESULT_OK)
        finish()
    }

    private fun showError(text: String) {
        errorView.text = text
        errorView.visibility = View.VISIBLE
    }

    private fun mac(dp: Int): Int = (dp * resources.displayMetrics.density).toInt()

    companion object {
        const val EXTRA_PAGE_ID = "pathweft.mini.edit_page"
        private const val REQUEST_PICK = 41
        private const val PICK_MAX_BYTES = 1024 * 1024
        private const val DEFAULT_COLOR = "#0B6863"
        private val palette = listOf(
            Swatch("#0B6863", "Teal"),
            Swatch("#2F5CA8", "Blue"),
            Swatch("#96430E", "Rust"),
            Swatch("#0B3038", "Navy"),
            Swatch("#1F5F4A", "Green"),
            Swatch("#5B3E8E", "Plum"),
        )
    }
}
