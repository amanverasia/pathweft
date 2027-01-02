package org.estudely.pathweft

import android.app.Activity
import android.content.Intent
import android.graphics.Bitmap
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.net.Uri
import android.os.Bundle
import android.text.Editable
import android.text.InputType
import android.text.TextWatcher
import android.view.Gravity
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.widget.Button
import android.widget.EditText
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import org.json.JSONObject
import java.nio.charset.CodingErrorAction
import java.util.Base64
import java.util.concurrent.Executors

/**
 * "Make a page": write a page (title, colour, text) or use HTML (paste or pick one .html file),
 * with a size line, Preview into the locked viewer and Cancel. Send calls page_publish for this chat.
 */
class PageEditorActivity : Activity() {
    companion object {
        const val EXTRA_CONTACT = "contact"
        const val EXTRA_GROUP = "group"
        const val EXTRA_CHAT_NAME = "chat_name"
        const val EXTRA_START_HTML = "start_html"
        const val EXTRA_PREFILL_NAME = "prefill_name"
        const val EXTRA_PREFILL_TITLE = "prefill_title"
        const val EXTRA_PREFILL_TEXT = "prefill_text"
        const val EXTRA_PREFILL_HTML = "prefill_html"
        const val EXTRA_PREFILL_PICTURE = "prefill_picture"
        const val EXTRA_NEW_VERSION = "new_version"
        const val EXTRA_EXISTING_PAGE_KEY = "existing_page_key"
        const val EXTRA_EXISTING_LABEL = "existing_label"
        const val EXTRA_EXISTING_TITLE = "existing_title"
        const val EXTRA_EXISTING_NAME = "existing_name"
        const val EXTRA_EXISTING_HTML = "existing_html"
        const val EXTRA_EXISTING_SHARED = "existing_shared"
        private const val REQUEST_PREVIEW = 0x506E
        private const val EDITS = "page_edits"
    }

    private lateinit var look: Look
    private val texts by lazy { ResourcePageTexts(resources) }
    private val worker = Executors.newSingleThreadExecutor { task ->
        Thread(task, "page-editor").apply { isDaemon = true }
    }
    private var htmlMode = false
    private var colour = PageModel.COLOURS.first()
    private var pickedBytes: ByteArray? = null
    private var pictureJpeg: ByteArray? = null
    private var pictureDataUrl: String? = null
    private var previewBitmap: Bitmap? = null
    private var pictureLoading = false
    private var settingPicked = false
    private lateinit var nameInput: EditText
    private lateinit var titleInput: EditText
    private lateinit var textInput: EditText
    private lateinit var htmlInput: EditText
    private lateinit var addPicture: Button
    private lateinit var removePicture: Button
    private lateinit var pictureView: ImageView
    private lateinit var sizeView: TextView
    private lateinit var errorView: TextView
    private lateinit var writeTab: TextView
    private lateinit var htmlTab: TextView
    private lateinit var writeFields: LinearLayout
    private lateinit var htmlFields: LinearLayout
    private val swatches = mutableListOf<TextView>()
    private var busy = false
    private var newVersion = false
    private var hasChat = false
    private var shareOn = false
    private lateinit var shareRow: LinearLayout
    private lateinit var shareSwitch: PillSwitch
    private lateinit var shareNote: TextView
    private lateinit var noChatNote: TextView
    private lateinit var editorUi: PageEditorUi
    private var existingLabel = ""
    private var newPageLabel: String? = null

    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        look = Look(this)
        newVersion = intent.getBooleanExtra(EXTRA_NEW_VERSION, false)
        val contactExtra = intent.getStringExtra(EXTRA_CONTACT)
        val groupExtra = intent.getBooleanExtra(EXTRA_GROUP, false)
        hasChat = !newVersion && (!contactExtra.isNullOrEmpty() || groupExtra)
        editorUi = PageModel.editorUi(
            fromChat = hasChat, newVersion = newVersion,
            shared = intent.getBooleanExtra(EXTRA_EXISTING_SHARED, false), texts = texts,
        )
        shareOn = editorUi.shareDefault
        val root = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(look.ground)
        }
        val header = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(look.px(16f), look.px(10f), look.px(16f), look.px(6f))
        }
        val heading = look.label(22f, look.ink, look.bold).apply {
            text = getString(R.string.pages_make_title)
            letterSpacing = -0.02f
        }
        look.heading(heading)
        header.addView(heading, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f))
        root.addView(header)

        val scroll = ScrollView(this).apply { isFillViewport = true }
        val column = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(look.px(16f), look.px(4f), look.px(16f), look.px(16f))
        }
        // The two modes.
        val tabs = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            background = look.pageRounded(look.bar, 12f)
            setPadding(look.px(4f), look.px(4f), look.px(4f), look.px(4f))
        }
        writeTab = tab(getString(R.string.pages_write_tab), R.id.pages_editor_write_tab) { setMode(false) }
        htmlTab = tab(getString(R.string.pages_html_tab), R.id.pages_editor_html_tab) { setMode(true) }
        tabs.addView(writeTab, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f))
        tabs.addView(htmlTab, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f))
        column.addView(tabs, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { bottomMargin = look.px(14f) })

        // The name field and decision 9's sentence, in both modes.
        column.addView(label(getString(R.string.pages_name_label)), LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        nameInput = field("", false, InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_CAP_WORDS)
        nameInput.id = R.id.pages_editor_name
        column.addView(nameInput, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = look.px(4f) })
        val nameNote = look.label(12.5f, look.soft).apply {
            id = R.id.pages_editor_name_note
            text = getString(R.string.pages_name_note)
            setLineSpacing(0f, 1.1f)
            setPadding(look.px(2f), look.px(5f), look.px(2f), look.px(10f))
        }
        column.addView(nameNote, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))

        // E-148 V: publish for all contacts (from a chat) or Publish without a chat.
        shareRow = LinearLayout(this).apply {
            id = R.id.pages_editor_share_row
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            minimumHeight = look.px(48f)
            setPadding(look.px(2f), 0, look.px(2f), 0)
            background = look.press(null)
            isClickable = true
            isFocusable = true
            speaksAsButton()
        }
        val shareLabel = look.label(15f, look.ink, look.medium).apply {
            text = editorUi.shareLabel.orEmpty()
            setLineSpacing(0f, 1.05f)
        }
        shareSwitch = PillSwitch(this, look).apply {
            id = R.id.pages_editor_share_switch
            checked = shareOn
            importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
        }
        shareRow.addView(shareLabel, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f).apply { marginEnd = look.px(12f) })
        shareRow.addView(shareSwitch)
        shareRow.contentDescription = editorUi.shareLabel.orEmpty()
        fun setShare(on: Boolean) {
            shareOn = on
            shareSwitch.checked = on
            if (android.os.Build.VERSION.SDK_INT >= 30) shareRow.stateDescription =
                getString(if (on) android.R.string.yes else android.R.string.no)
        }
        shareRow.setOnClickListener { setShare(!shareOn) }
        shareSwitch.onToggle = { setShare(it) }
        shareRow.visibility = if (editorUi.showShareSwitch) View.VISIBLE else View.GONE
        column.addView(shareRow, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        shareNote = look.label(12.5f, look.soft).apply {
            id = R.id.pages_editor_share_note
            text = editorUi.note
            setLineSpacing(0f, 1.1f)
            setPadding(look.px(2f), look.px(2f), look.px(2f), look.px(4f))
            visibility = if (editorUi.note.isEmpty()) View.GONE else View.VISIBLE
        }
        column.addView(shareNote, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        noChatNote = look.label(12.5f, look.soft).apply {
            id = R.id.pages_editor_no_chat_note
            text = editorUi.extraNote.orEmpty()
            setLineSpacing(0f, 1.1f)
            setPadding(look.px(2f), 0, look.px(2f), look.px(10f))
            visibility = if (editorUi.extraNote.isNullOrEmpty()) View.GONE else View.VISIBLE
        }
        column.addView(noChatNote, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))

        // Write a page.
        writeFields = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        writeFields.addView(label(getString(R.string.pages_title_label)), LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        titleInput = field("", false, InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_CAP_SENTENCES)
        titleInput.id = R.id.pages_editor_title
        writeFields.addView(titleInput, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = look.px(4f) })
        writeFields.addView(label(getString(R.string.pages_colour_label)), LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = look.px(12f) })
        val palette = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(0, look.px(6f), 0, look.px(8f))
        }
        PageModel.COLOURS.forEachIndexed { index, hex ->
            val swatch = TextView(this).apply {
                id = when (index) {
                    0 -> R.id.pages_color_1; 1 -> R.id.pages_color_2; 2 -> R.id.pages_color_3
                    3 -> R.id.pages_color_4; 4 -> R.id.pages_color_5; else -> R.id.pages_color_6
                }
                text = ""
                contentDescription = hex
                gravity = Gravity.CENTER
                background = swatchBackground(hex, hex == colour)
                isClickable = true
                isFocusable = true
                speaksAsButton()
                setOnClickListener {
                    colour = hex
                    updateSwatches()
                }
            }
            swatches += swatch
            palette.addView(swatch, LinearLayout.LayoutParams(look.px(40f), look.px(40f)).apply {
                marginEnd = look.px(10f)
            })
        }
        writeFields.addView(palette, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        // One picture, shown above the text (also above the text field here), with Remove.
        pictureView = ImageView(this).apply {
            id = R.id.pages_editor_picture
            visibility = View.GONE
            adjustViewBounds = true
            scaleType = ImageView.ScaleType.FIT_CENTER
            contentDescription = getString(R.string.pages_picture_word)
            background = look.pageRounded(look.bar, 10f)
            setPadding(look.px(4f), look.px(4f), look.px(4f), look.px(4f))
            setMaxHeight(look.px(200f))
        }
        writeFields.addView(pictureView, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = look.px(4f) })
        val pictureButtons = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
        }
        addPicture = Button(this).apply {
            id = R.id.pages_editor_add_picture
            text = getString(R.string.pages_add_picture)
            isAllCaps = false
            minimumHeight = look.px(48f)
            setTextColor(look.live)
            typeface = look.medium
            background = look.press(null)
            setOnClickListener { pickPicture() }
        }
        removePicture = Button(this).apply {
            id = R.id.pages_editor_remove_picture
            text = getString(R.string.pages_remove_picture)
            isAllCaps = false
            minimumHeight = look.px(48f)
            setTextColor(look.wait)
            typeface = look.medium
            background = look.press(null)
            visibility = View.GONE
            setOnClickListener { removePicture() }
        }
        pictureButtons.addView(addPicture, LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT))
        pictureButtons.addView(removePicture, LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { marginStart = look.px(8f) })
        writeFields.addView(pictureButtons, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = look.px(4f) })
        writeFields.addView(label(getString(R.string.pages_text_label)), LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = look.px(8f) })
        textInput = field("", true, InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_MULTI_LINE or InputType.TYPE_TEXT_FLAG_CAP_SENTENCES)
        textInput.id = R.id.pages_editor_text
        textInput.minLines = 5
        writeFields.addView(textInput, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = look.px(4f) })
        column.addView(writeFields, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))

        // Use HTML.
        htmlFields = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        htmlInput = field(getString(R.string.pages_html_hint), true, InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_MULTI_LINE)
        htmlInput.id = R.id.pages_editor_html
        htmlInput.minLines = 8
        htmlInput.protectInput(multiLine = true)
        htmlFields.addView(htmlInput, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        val pick = Button(this).apply {
            id = R.id.pages_editor_pick
            text = getString(R.string.pages_pick_html)
            isAllCaps = false
            minimumHeight = look.px(48f)
            setTextColor(look.live)
            typeface = look.medium
            background = look.press(null)
            setOnClickListener { pickHtml() }
        }
        htmlFields.addView(pick, LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { topMargin = look.px(8f) })
        column.addView(htmlFields, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))

        sizeView = look.label(13.5f, look.soft).apply {
            id = R.id.pages_editor_size
            setPadding(look.px(2f), look.px(10f), look.px(2f), 0)
        }
        column.addView(sizeView, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        errorView = look.label(14f, look.wait, look.semibold).apply {
            id = R.id.pages_editor_error
            visibility = View.GONE
            setPadding(look.px(18f), look.px(8f), look.px(18f), 0)
            setLineSpacing(0f, 1.05f)
            accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
        }
        scroll.addView(column)
        root.addView(scroll, LinearLayout.LayoutParams(MATCH_PARENT, 0, 1f))
        val newVersionNote = look.label(13.5f, look.soft).apply {
            id = R.id.pages_editor_new_version_note
            text = editorUi.newVersionNote ?: texts.text(PageMsg.NEW_VERSION_NOTE)
            visibility = View.GONE
            setPadding(look.px(18f), look.px(8f), look.px(18f), 0)
        }
        root.addView(newVersionNote, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        root.addView(View(this).apply { setBackgroundColor(look.line) }, LinearLayout.LayoutParams(MATCH_PARENT, look.px(1f).coerceAtLeast(1)))
        // Above the buttons, outside the scrolling part: an error must never be off the screen.
        root.addView(errorView, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        val buttons = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            setPadding(look.px(12f), look.px(8f), look.px(12f), look.px(8f))
        }
        val cancel = Button(this).apply {
            id = R.id.pages_editor_cancel
            text = getString(R.string.pages_cancel)
            isAllCaps = false
            minimumHeight = look.px(48f)
            setTextColor(look.soft)
            typeface = look.medium
            background = look.press(look.pageRounded(look.bar, 12f))
            setOnClickListener { finish() }
        }
        val preview = Button(this).apply {
            id = R.id.pages_editor_preview
            text = getString(R.string.pages_preview)
            isAllCaps = false
            minimumHeight = look.px(48f)
            setTextColor(look.onLive)
            typeface = look.semibold
            background = look.press(look.pageRounded(look.live, 12f))
            setOnClickListener { preview() }
        }
        buttons.addView(cancel, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f).apply { marginEnd = look.px(8f) })
        buttons.addView(preview, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f))
        root.addView(buttons, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        setScreen(root, keyboard = true)

        val watcher = object : TextWatcher {
            override fun beforeTextChanged(s: CharSequence?, start: Int, count: Int, after: Int) {}
            override fun onTextChanged(s: CharSequence?, start: Int, count: Int, after: Int) {}
            override fun afterTextChanged(s: Editable?) {
                if (!settingPicked && s != null && htmlInput.text === s) pickedBytes = null
                refreshSize()
            }
        }
        nameInput.addTextChangedListener(watcher)
        titleInput.addTextChangedListener(watcher)
        textInput.addTextChangedListener(watcher)
        htmlInput.addTextChangedListener(watcher)
        setMode(false)
        intent.getStringExtra(EXTRA_PREFILL_NAME)?.let { nameInput.setText(it) }
        intent.getStringExtra(EXTRA_PREFILL_TITLE)?.let { titleInput.setText(it) }
        intent.getStringExtra(EXTRA_PREFILL_TEXT)?.let { textInput.setText(it) }
        intent.getStringExtra(EXTRA_PREFILL_HTML)?.let {
            settingPicked = true
            htmlInput.setText(it)
            settingPicked = false
        }
        intent.getByteArrayExtra(EXTRA_PREFILL_PICTURE)?.let { loadSavedPicture(it) }
        if (intent.getBooleanExtra(EXTRA_START_HTML, false)) setMode(true)
        if (newVersion) {
            existingLabel = intent.getStringExtra(EXTRA_EXISTING_LABEL) ?: ""
            val key = (intent.getStringExtra(EXTRA_EXISTING_PAGE_KEY) ?: "") + "\u0000" + existingLabel
            val meta = runCatching { JSONObject(getSharedPreferences(EDITS, MODE_PRIVATE).getString(key, null) ?: "") }.getOrNull()
            if (meta != null) {
                nameInput.setText(meta.optString("name"))
                titleInput.setText(meta.optString("title"))
                textInput.setText(meta.optString("text"))
                val chosen = meta.optString("colour")
                if (chosen in PageModel.COLOURS) { colour = chosen; updateSwatches() }
                setMode(false)
                val savedPicture = meta.optString("picture", "")
                if (savedPicture.isNotEmpty()) {
                    runCatching { Base64.getDecoder().decode(savedPicture) }.getOrNull()?.let { loadSavedPicture(it) }
                }
            } else {
                nameInput.setText(intent.getStringExtra(EXTRA_PREFILL_NAME) ?: intent.getStringExtra(EXTRA_EXISTING_NAME) ?: "")
                titleInput.setText(intent.getStringExtra(EXTRA_PREFILL_TITLE) ?: intent.getStringExtra(EXTRA_EXISTING_TITLE) ?: "")
                htmlInput.setText(intent.getStringExtra(EXTRA_EXISTING_HTML) ?: "")
                setMode(true)
            }
            val save = findViewById<Button>(R.id.pages_editor_preview)
            save.text = editorUi.previewButton
            save.setOnClickListener { saveNewVersion() }
            val versionNote = editorUi.newVersionNote.orEmpty()
            findViewById<TextView>(R.id.pages_editor_new_version_note)?.let {
                it.text = versionNote
                it.visibility = if (versionNote.isEmpty()) View.GONE else View.VISIBLE
            }
        }
        refreshSize()
    }

    private fun label(value: String): TextView = look.label(14f, look.ink, look.semibold).apply {
        text = value
        setPadding(look.px(2f), 0, look.px(2f), 0)
    }

    private fun field(hint: String, multiline: Boolean, inputType: Int): EditText = EditText(this).apply {
        if (hint.isNotEmpty()) this.hint = hint
        background = look.pageRounded(look.bar, 10f)
        setPadding(look.px(12f), look.px(10f), look.px(12f), look.px(10f))
        setTextSize(android.util.TypedValue.COMPLEX_UNIT_SP, 16.5f)
        typeface = look.text
        setTextColor(look.ink)
        setHintTextColor(look.soft)
        this.inputType = inputType or
            (if (multiline) 0 else InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS)
        if (multiline) {
            gravity = Gravity.TOP or Gravity.START
            minHeight = look.px(120f)
        } else {
            isSingleLine = true
            minHeight = look.px(48f)
            imeOptions = android.view.inputmethod.EditorInfo.IME_ACTION_NEXT
        }
        importantForAutofill = View.IMPORTANT_FOR_AUTOFILL_NO
        isSaveEnabled = false
    }

    private fun tab(value: String, id: Int, click: () -> Unit): TextView = look.label(15f, look.ink, look.medium).apply {
        this.id = id
        text = value
        gravity = Gravity.CENTER
        minHeight = look.px(48f)
        minimumHeight = look.px(48f)
        isClickable = true
        isFocusable = true
        speaksAsButton()
        setOnClickListener { click() }
    }

    private fun setMode(html: Boolean) {
        htmlMode = html
        writeFields.visibility = if (html) View.GONE else View.VISIBLE
        htmlFields.visibility = if (html) View.VISIBLE else View.GONE
        writeTab.setTextColor(if (html) look.soft else look.ink)
        htmlTab.setTextColor(if (html) look.ink else look.soft)
        writeTab.background = if (html) null else look.pageRounded(look.ground, 9f)
        htmlTab.background = if (html) look.pageRounded(look.ground, 9f) else null
        clearError()
        refreshSize()
    }

    private fun swatchBackground(hex: String, selected: Boolean): GradientDrawable =
        GradientDrawable().apply {
            shape = GradientDrawable.OVAL
            setColor(android.graphics.Color.parseColor(hex))
            if (selected) setStroke(look.px(3f).coerceAtLeast(2), look.live)
            else setStroke(look.px(1f).coerceAtLeast(1), look.line)
        }

    private fun updateSwatches() {
        PageModel.COLOURS.forEachIndexed { index, hex ->
            swatches.getOrNull(index)?.background = swatchBackground(hex, hex == colour)
        }
        refreshSize()
    }

    private fun currentHtml(): ByteArray {
        if (htmlMode) return pickedBytes ?: htmlInput.text?.toString().orEmpty().toByteArray(Charsets.UTF_8)
        val title = titleInput.text?.toString().orEmpty()
        val text = textInput.text?.toString().orEmpty()
        val url = pictureDataUrl
        return if (url != null) PageModel.madeHtmlWithPictureUrl(title, text, colour, url)
        else PageModel.madeHtml(title, text, colour)
    }

    private fun refreshSize() {
        if (!::sizeView.isInitialized) return
        val bytes = currentHtml().size
        val tooLarge = bytes > PageModel.HTML_LIMIT
        if (!htmlMode && pictureJpeg != null && tooLarge) {
            // Plain words before Preview when typed text no longer fits with the picture.
            sizeView.text = texts.text(PageMsg.TEXT_TOO_LONG_PICTURE)
        } else {
            sizeView.text = if (tooLarge) texts.text(PageMsg.TOO_LARGE) else PageModel.sizeLine(bytes, texts)
        }
        sizeView.setTextColor(if (tooLarge) look.wait else look.soft)
        if (!tooLarge && !htmlMode) clearError()
    }

    private fun showError(message: String) {
        errorView.text = message
        errorView.visibility = View.VISIBLE
    }

    private fun clearError() {
        if (!::errorView.isInitialized) return
        errorView.text = ""
        errorView.visibility = View.GONE
    }

    private fun fail(message: String) {
        showError(message)
    }

    private fun prepare(): ByteArray? {
        clearError()
        if (htmlMode) {
            val bytes = currentHtml()
            if (bytes.isEmpty()) { fail(getString(R.string.pages_empty_html)); return null }
            val tooLarge = PageModel.tooLarge(bytes.size, texts)
            if (tooLarge != null) { fail(tooLarge); return null }
            return bytes
        }
        val title = titleInput.text?.toString().orEmpty()
        val name = nameInput.text?.toString().orEmpty().trim()
        if (!PageModel.titleAllowed(title.trim())) { fail(getString(R.string.pages_title_problem)); return null }
        if (!PageModel.nameAllowed(name)) { fail(getString(R.string.pages_name_problem)); return null }
        val bytes = currentHtml()
        if (pictureJpeg != null && bytes.size > PageModel.HTML_LIMIT) {
            fail(texts.text(PageMsg.TEXT_TOO_LONG_PICTURE)); return null
        }
        val tooLarge = PageModel.tooLarge(bytes.size, texts)
        if (tooLarge != null) { fail(tooLarge); return null }
        return bytes
    }

    private fun titleForSend(bytes: ByteArray): String {
        if (!htmlMode) return titleInput.text?.toString().orEmpty().trim()
        return PageHtml.title(bytes)?.takeIf { PageModel.titleAllowed(it) } ?: "Page"
    }

    private fun preview() {
        if (busy) return
        val bytes = prepare() ?: return
        val title = titleForSend(bytes)
        val intent = Intent(this, PageViewerActivity::class.java)
            .putExtra(PageViewerActivity.EXTRA_TITLE, title)
            .putExtra(PageViewerActivity.EXTRA_AUTHOR, getString(R.string.pages_by_you))
            .putExtra(PageViewerActivity.EXTRA_HTML, bytes)
            .putExtra(PageViewerActivity.EXTRA_PREVIEW, true)
            .putExtra(PageViewerActivity.EXTRA_PREVIEW_PUBLISH, editorUi.kind == PageEditorKind.NEW_WITHOUT_CHAT)
        startActivityForResult(intent, REQUEST_PREVIEW)
    }

    private fun saveNewVersion() {
        if (busy) return
        val bytes = prepare() ?: return
        publish(bytes)
    }

    private fun saveEdit(pageKey: String, label: String) {
        if (htmlMode) return
        val key = pageKey + "\u0000" + label
        val json = JSONObject().put("title", titleInput.text?.toString().orEmpty().trim())
            .put("name", nameInput.text?.toString().orEmpty().trim())
            .put("colour", colour).put("text", textInput.text?.toString().orEmpty())
        pictureJpeg?.let { json.put("picture", Base64.getEncoder().encodeToString(it)) }
        getSharedPreferences(EDITS, MODE_PRIVATE).edit().putString(key, json.toString()).apply()
    }

    private fun publish(bytes: ByteArray) {
        if (busy) return
        busy = true
        val title = titleForSend(bytes)
        val name = nameInput.text?.toString().orEmpty().trim()
        val peer = if (newVersion) null else intent.getStringExtra(EXTRA_CONTACT)
        val group = if (newVersion) false else intent.getBooleanExtra(EXTRA_GROUP, false)
        val label = if (newVersion) existingLabel else (newPageLabel ?: PageModel.newLabel().also { newPageLabel = it })
        val wasHtml = htmlMode
        val shareArg: Boolean? = when {
            newVersion -> null
            !hasChat -> true
            else -> shareOn
        }
        worker.execute {
            val result = try {
                PageNodeHolder.node().publish(label = label, title = title, name = name, endMs = 0, html = bytes,
                    peerId = peer?.takeIf { it.isNotEmpty() }, group = group, share = shareArg)
            } catch (_: Exception) { null }
            val error = PageNodeHolder.node().lastError()
            runOnUiThread {
                if (isFinishing || isDestroyed) return@runOnUiThread
                busy = false
                if (result != null) {
                    if (!wasHtml) saveEdit(result.pageKey, result.label)
                    if (result.failed.isEmpty()) {
                        setResult(RESULT_OK)
                        finish()
                    } else {
                        val names = HashMap<String, String>()
                        intent.getStringExtra(EXTRA_CONTACT)?.let { c ->
                            intent.getStringExtra(EXTRA_CHAT_NAME)?.takeIf { it.isNotBlank() }?.let { names[c] = it }
                        }
                        PageDialogs.notSentDialog(this, result.failed, names,
                            onTryAgain = { retryPublish(result.pageKey, result.label, result.failed) },
                            onCancel = { setResult(RESULT_OK); finish() })
                    }
                } else {
                    fail(PageModel.errorText(error, texts))
                }
            }
        }
    }

    /** Try again sends the stored page to the chats that did not get it, without making a new version. */
    private fun retryPublish(pageKey: String, label: String, failed: List<PageFailed>) {
        if (busy) return
        busy = true
        worker.execute {
            val still = mutableListOf<PageFailed>()
            for (entry in failed) {
                val ok = try { PageNodeHolder.node().send(pageKey, label, entry.key, entry.group) } catch (_: Exception) { false }
                if (!ok) still += entry.copy(error = PageNodeHolder.node().lastError() ?: "item_not_sent")
            }
            runOnUiThread {
                if (isFinishing || isDestroyed) return@runOnUiThread
                busy = false
                if (still.isEmpty()) {
                    setResult(RESULT_OK)
                    finish()
                } else {
                    val names = HashMap<String, String>()
                    intent.getStringExtra(EXTRA_CONTACT)?.let { c ->
                        intent.getStringExtra(EXTRA_CHAT_NAME)?.takeIf { it.isNotBlank() }?.let { names[c] = it }
                    }
                    PageDialogs.notSentDialog(this, still, names,
                        onTryAgain = { retryPublish(pageKey, label, still) },
                        onCancel = { setResult(RESULT_OK); finish() })
                }
            }
        }
    }

    private fun pickPicture() {
        if (pictureLoading) return
        try {
            startActivityForResult(PhotoFlow.pickIntent(), PageFlow.REQUEST_PICK_PICTURE)
        } catch (_: Exception) {
            fail(getString(R.string.pages_could_not_read))
        }
    }

    private fun removePicture() {
        pictureJpeg = null
        pictureDataUrl = null
        previewBitmap?.let { if (!it.isRecycled) it.recycle() }
        previewBitmap = null
        pictureView.setImageDrawable(null)
        pictureView.visibility = View.GONE
        removePicture.visibility = View.GONE
        addPicture.visibility = View.VISIBLE
        clearError()
        refreshSize()
    }

    private fun loadSavedPicture(jpeg: ByteArray) {
        pictureJpeg = jpeg
        pictureDataUrl = PageModel.pictureDataUrl(jpeg)
        addPicture.visibility = View.GONE
        removePicture.visibility = View.VISIBLE
        pictureView.visibility = View.VISIBLE
        worker.execute {
            val bitmap = PhotoPrep.decodeReceived(jpeg, 512, thumbnail = true)
            runOnUiThread {
                if (isFinishing || isDestroyed || pictureJpeg !== jpeg) {
                    if (bitmap != null && !bitmap.isRecycled) bitmap.recycle()
                    return@runOnUiThread
                }
                showPreviewBitmap(bitmap)
            }
        }
        refreshSize()
    }

    private fun showPreviewBitmap(bitmap: Bitmap?) {
        previewBitmap?.let { if (!it.isRecycled) it.recycle() }
        previewBitmap = bitmap
        if (bitmap == null) {
            pictureView.setImageDrawable(null)
        } else {
            pictureView.setImageBitmap(bitmap)
        }
    }

    private fun pictureFailureText(failure: PagePictureFailure): String = when (failure) {
        PagePictureFailure.NOT_A_PHOTO -> texts.text(PageMsg.PICTURE_NOT_PHOTO)
        PagePictureFailure.TOO_LARGE -> texts.text(PageMsg.PICTURE_TOO_LARGE)
        PagePictureFailure.NO_ROOM -> texts.text(PageMsg.PICTURE_NO_ROOM)
    }

    private fun preparePickedPicture(activity: Activity, uri: Uri, budget: Int): PagePictureResult = try {
        when (val read = PhotoFlow.readPicked(activity, uri)) {
            is PhotoFlow.PickRead.Ok -> PhotoPrep.prepareForPage(read.bytes, read.orientation, budget)
            PhotoFlow.PickRead.TooLarge -> PagePictureResult.Refused(PagePictureFailure.TOO_LARGE)
            PhotoFlow.PickRead.Failed -> PagePictureResult.Refused(PagePictureFailure.NOT_A_PHOTO)
        }
    } catch (_: OutOfMemoryError) {
        PagePictureResult.Refused(PagePictureFailure.TOO_LARGE)
    } catch (_: Exception) {
        PagePictureResult.Refused(PagePictureFailure.NOT_A_PHOTO)
    }

    private fun pickHtml() {
        val intent = Intent(Intent.ACTION_OPEN_DOCUMENT).apply {
            addCategory(Intent.CATEGORY_OPENABLE)
            type = "text/html"
            putExtra(Intent.EXTRA_MIME_TYPES, arrayOf("text/html", "application/xhtml+xml"))
        }
        try {
            startActivityForResult(intent, PageFlow.REQUEST_PICK_HTML)
        } catch (_: Exception) {
            try {
                startActivityForResult(Intent(Intent.ACTION_GET_CONTENT).apply {
                    addCategory(Intent.CATEGORY_OPENABLE)
                    type = "text/html"
                }, PageFlow.REQUEST_PICK_HTML)
            } catch (_: Exception) {
                fail(getString(R.string.pages_could_not_read))
            }
        }
    }

    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        @Suppress("DEPRECATION") super.onActivityResult(requestCode, resultCode, data)
        if (requestCode == REQUEST_PREVIEW) {
            if (resultCode == RESULT_OK && data?.getStringExtra(PageViewerActivity.EXTRA_RESULT_ACTION) == PageViewerActivity.ACTION_SEND) {
                prepare()?.let(::publish)
            }
            return
        }
        if (requestCode == PageFlow.REQUEST_PICK_PICTURE) {
            if (resultCode != RESULT_OK) return
            val uri = data?.data ?: return
            if (pictureLoading) return
            val title = titleInput.text?.toString().orEmpty()
            val text = textInput.text?.toString().orEmpty()
            val chosenColour = colour
            val maxBudget = PageModel.pictureBudget(title, text, chosenColour, PageModel.HTML_LIMIT)
            if (maxBudget < 1) { fail(texts.text(PageMsg.PICTURE_NO_ROOM)); return }
            val aimBudget = PageModel.pictureBudget(title, text, chosenColour, PageModel.PICTURE_AIM_BYTES)
            val budget = if (aimBudget >= PageModel.PICTURE_MIN_BUDGET) aimBudget else maxBudget
            pictureLoading = true
            addPicture.isEnabled = false
            worker.execute {
                val outcome = preparePickedPicture(this, uri, budget)
                val preview = (outcome as? PagePictureResult.Ready)?.let {
                    PhotoPrep.decodeReceived(it.jpeg, 512, thumbnail = true)
                }
                runOnUiThread {
                    if (isFinishing || isDestroyed) {
                        if (preview != null && !preview.isRecycled) preview.recycle()
                        return@runOnUiThread
                    }
                    pictureLoading = false
                    addPicture.isEnabled = true
                    when (outcome) {
                        is PagePictureResult.Ready -> {
                            clearError()
                            pictureJpeg = outcome.jpeg
                            pictureDataUrl = PageModel.pictureDataUrl(outcome.jpeg)
                            showPreviewBitmap(preview)
                            pictureView.visibility = View.VISIBLE
                            addPicture.visibility = View.GONE
                            removePicture.visibility = View.VISIBLE
                            refreshSize()
                        }
                        is PagePictureResult.Refused -> {
                            if (preview != null && !preview.isRecycled) preview.recycle()
                            fail(pictureFailureText(outcome.failure))
                        }
                    }
                }
            }
            return
        }
        if (requestCode == PageFlow.REQUEST_PICK_HTML) {
            if (resultCode != RESULT_OK) return
            val uri = data?.data ?: return
            worker.execute {
                val outcome = readHtmlFile(uri)
                runOnUiThread {
                    if (isFinishing || isDestroyed) return@runOnUiThread
                    when (outcome) {
                        is Picked.Ok -> {
                            settingPicked = true
                            pickedBytes = outcome.bytes
                            htmlInput.setText(outcome.text)
                            settingPicked = false
                            clearError()
                            refreshSize()
                        }
                        Picked.TooLarge -> fail(getString(R.string.pages_too_large))
                        Picked.NotHtml -> fail(getString(R.string.pages_file_not_html))
                        Picked.Failed -> fail(getString(R.string.pages_could_not_read))
                    }
                }
            }
        }
    }

    private sealed interface Picked {
        data class Ok(val bytes: ByteArray, val text: String) : Picked
        object TooLarge : Picked
        object NotHtml : Picked
        object Failed : Picked
    }

    private fun readHtmlFile(uri: Uri): Picked = try {
        val out = java.io.ByteArrayOutputStream()
        val input = contentResolver.openInputStream(uri) ?: return Picked.Failed
        input.use {
            val buffer = ByteArray(8 * 1024)
            while (true) {
                val read = it.read(buffer)
                if (read < 0) break
                if (out.size() + read > PageModel.HTML_LIMIT) return Picked.TooLarge
                out.write(buffer, 0, read)
            }
        }
        val bytes = out.toByteArray()
        val decoder = Charsets.UTF_8.newDecoder()
            .onMalformedInput(CodingErrorAction.REPORT)
            .onUnmappableCharacter(CodingErrorAction.REPORT)
        val text = try { decoder.decode(java.nio.ByteBuffer.wrap(bytes)).toString() }
        catch (_: Exception) { return Picked.NotHtml }
        Picked.Ok(bytes, text)
    } catch (_: Exception) {
        Picked.Failed
    }

    override fun onDestroy() {
        previewBitmap?.let { if (!it.isRecycled) it.recycle() }
        previewBitmap = null
        worker.shutdownNow()
        super.onDestroy()
    }
}
