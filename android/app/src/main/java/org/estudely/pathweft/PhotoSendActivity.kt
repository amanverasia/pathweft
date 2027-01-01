package org.estudely.pathweft

import android.app.Activity
import android.app.AlertDialog
import android.content.Intent
import android.content.res.ColorStateList
import android.content.res.Configuration
import android.graphics.Bitmap
import android.graphics.Color
import android.graphics.drawable.Drawable
import android.graphics.drawable.GradientDrawable
import android.graphics.drawable.RippleDrawable
import android.os.Build
import android.os.Bundle
import android.text.InputFilter
import android.text.InputType
import android.text.TextPaint
import android.text.TextUtils
import android.util.TypedValue
import android.view.Gravity
import android.view.View
import android.view.WindowInsetsController
import android.view.WindowManager
import android.view.inputmethod.EditorInfo
import android.window.OnBackInvokedDispatcher
import android.widget.Button
import android.widget.EditText
import android.widget.HorizontalScrollView
import android.widget.ImageButton
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.SeekBar
import android.widget.TextView
import android.widget.Toast
import kotlin.math.max
import kotlin.math.roundToInt

/*
 * The full-screen page before sending a photo: dark background, close and "To <name>", the whole photo fitted in
 * the free space, and Crop (Free/Square, corners, edges, frame; Reset/Cancel/Done) and Rotate 90. In portrait the
 * bottom bar has compact rows (tools as icon tiles, nearby line, details and Send); in landscape or a short screen
 * the controls sit in a right-hand column (at most 40% of the width, scrolling, Send fixed at its bottom) and the
 * photo keeps the full height on the left. Edits re-encode the good-resolution picked bitmap through PhotoPrep; the
 * session lives in process memory only (no image bytes in an Intent or saved state, nothing written to disk), so a
 * killed process closes the page quietly. Bitmaps are released when the page closes.
 */
class PhotoSendActivity : Activity() {
    companion object {
        const val EXTRA_TOKEN = "photo_send_token"
        private const val KEY_CROP = "crop_open"
        private const val KEY_ASPECT = "crop_aspect"
        private const val KEY_LEFT = "crop_left"
        private const val KEY_TOP = "crop_top"
        private const val KEY_RIGHT = "crop_right"
        private const val KEY_BOTTOM = "crop_bottom"
    }

    private enum class EditTool { NONE, DRAW, SHAPES, TEXT, HIDE }

    private lateinit var look: Look
    private lateinit var session: PhotoSendSession
    private lateinit var texts: PhotoTexts
    private lateinit var stage: PhotoStageView
    private lateinit var title: TextView
    private lateinit var closeButton: ImageButton
    private lateinit var undoButton: ImageButton
    private lateinit var resetButton: ImageButton
    private lateinit var details: TextView
    private lateinit var waits: TextView
    private lateinit var captionField: EditText
    private var captionDraft = ""
    private lateinit var toolsRow: View
    private lateinit var cropRow: LinearLayout
    private lateinit var cropTool: View
    private lateinit var rotateTool: View
    private lateinit var drawTool: View
    private lateinit var shapesTool: View
    private lateinit var textTool: View
    private lateinit var hideTool: View
    private lateinit var cropFree: Button
    private lateinit var cropSquare: Button
    private lateinit var cropReset: Button
    private lateinit var cropRotate: Button
    private lateinit var cropMirror: Button
    private lateinit var cropCancel: Button
    private lateinit var cropDone: Button
    private lateinit var straightenSlider: SeekBar
    private lateinit var angleButton: Button
    private lateinit var shapeRow: LinearLayout
    private lateinit var shapeArrowButton: Button
    private lateinit var shapeCircleButton: Button
    private lateinit var shapeBoxButton: Button
    private lateinit var sendButton: Button
    private lateinit var bottomBar: LinearLayout
    private lateinit var toolPanel: LinearLayout
    private lateinit var drawPanel: LinearLayout
    private lateinit var textPanel: LinearLayout
    private lateinit var hidePanel: LinearLayout
    private lateinit var thinButton: Button
    private lateinit var thickButton: Button
    private lateinit var drawDoneButton: Button
    private lateinit var textSlider: SeekBar
    private lateinit var textDoneButton: Button
    private lateinit var textAddButton: Button
    private lateinit var textEditButton: Button
    private lateinit var textDeleteButton: Button
    private lateinit var hidePaintButton: Button
    private lateinit var hideBoxButton: Button
    private lateinit var hideDoneButton: Button
    private var drawSwatches: List<Button> = emptyList()
    private var textSwatches: List<Button> = emptyList()
    private var detailsSendRow: View? = null
    private var sendContainer: View? = null
    private var wideLayout = false

    private var cropMode = false
    private var aspect = PhotoAspect.FREE
    private var cropDraft: PhotoRect? = null
    private var pageBitmap: Bitmap? = null
    private var pageW = 0
    private var pageH = 0
    private var pageTransform = PhotoTransform()
    private var cropBitmap: Bitmap? = null
    private var cropBitmapTransform: PhotoTransform? = null
    private var displayGen = 0
    private var cropPreviewGen = 0
    private var displayedBase: PreparedPhoto? = null
    private var sending = false

    private var activeTool = EditTool.NONE
    private var hidePaintMode = true
    private var drawInk = PhotoInk.RED
    private var drawWidth = PhotoStrokeWidth.THICK
    private var shapeKind = PhotoShape.ARROW
    private var selectedTextIndex: Int? = null
    private var textPreview: PhotoOp.Text? = null
    private var suppressSlider = false
    private var straightenPreview: Double? = null
    private var straightenDragging = false
    private var suppressAngleSlider = false

    private val listener: () -> Unit = {
        if (!isFinishing && !isDestroyed) {
            val failure = session.lastFailure
            if (failure != null) {
                session.clearFailure()
                Toast.makeText(this, PhotoModel.failureText(failure, texts), Toast.LENGTH_LONG).show()
            }
            afterStateChanged()
        }
    }

    private fun afterStateChanged() {
        validateTextSelection()
        updateInfo()
        syncBaseDisplay()
        updateControls()
        applyModeViews()
        if (cropMode) syncStraightenUi(session.state.transform.normalizedStraighten)
        refreshStage()
        if (cropMode) loadCropPreview()
    }

    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        val token = intent.getStringExtra(EXTRA_TOKEN)
        val found = token?.let { PhotoSendHolder.session(it) }
        if (found == null) {
            // The process was killed while the page was open: close quietly, never restore image data.
            finish()
            return
        }
        session = found
        look = Look(this)
        texts = ResourcePhotoTexts(resources)
        val restoredCrop = state?.getBoolean(KEY_CROP, false) == true
        if (restoredCrop) {
            aspect = if (state?.getInt(KEY_ASPECT, 0) == 1) PhotoAspect.SQUARE else PhotoAspect.FREE
        }
        buildUi()
        darkSystemBars()
        if (Build.VERSION.SDK_INT >= 33) {
            onBackInvokedDispatcher.registerOnBackInvokedCallback(OnBackInvokedDispatcher.PRIORITY_DEFAULT, ::handleBack)
        }
        session.listener = listener
        applyModeViews()
        updateInfo()
        updateControls()
        syncBaseDisplay()
        refreshStage()
        if (restoredCrop) {
            val turns = session.state.transform.normalizedTurns
            val bounds = PhotoGeometry.fullBounds(session.sourceW.toDouble(), session.sourceH.toDouble(), turns)
            val raw = PhotoRect(
                state?.getDouble(KEY_LEFT) ?: bounds.left, state?.getDouble(KEY_TOP) ?: bounds.top,
                state?.getDouble(KEY_RIGHT) ?: bounds.right, state?.getDouble(KEY_BOTTOM) ?: bounds.bottom,
            )
            cropDraft = PhotoGeometry.clampCrop(
                raw, bounds, PhotoGeometry.minCropSide(bounds.width, bounds.height),
            )
            enterCrop(keepDraft = true)
        }
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        if (::session.isInitialized && !isFinishing && !isDestroyed) rebuildLayout()
    }

    private fun rebuildLayout() {
        if (::captionField.isInitialized) captionDraft = captionField.text.toString()
        buildUi()
        validateTextSelection()
        applyModeViews()
        updateInfo()
        updateControls()
        if (cropMode) syncStraightenUi(straightenPreview ?: session.state.transform.normalizedStraighten)
        refreshStage()
        if (cropMode) loadCropPreview()
    }

    private fun makeBarIcon(id: Int, iconRes: Int, descRes: Int, action: () -> Unit): ImageButton =
        ImageButton(this).apply {
            this.id = id
            setImageResource(iconRes)
            contentDescription = getString(descRes)
            scaleType = ImageView.ScaleType.CENTER_INSIDE
            background = roundBackground(getColor(R.color.photo_tool_bg), 24f)
            minimumWidth = look.px(48f)
            minimumHeight = look.px(48f)
            setPadding(look.px(12f), look.px(12f), look.px(12f), look.px(12f))
            setOnClickListener { action() }
        }

    override fun onSaveInstanceState(outState: Bundle) {
        super.onSaveInstanceState(outState)
        outState.putBoolean(KEY_CROP, cropMode)
        outState.putInt(KEY_ASPECT, if (aspect == PhotoAspect.SQUARE) 1 else 0)
        cropDraft?.let {
            outState.putDouble(KEY_LEFT, it.left)
            outState.putDouble(KEY_TOP, it.top)
            outState.putDouble(KEY_RIGHT, it.right)
            outState.putDouble(KEY_BOTTOM, it.bottom)
        }
    }

    private fun darkSystemBars() {
        window.statusBarColor = getColor(R.color.photo_page_ground)
        window.navigationBarColor = getColor(R.color.photo_page_ground)
        if (Build.VERSION.SDK_INT >= 29) window.isNavigationBarContrastEnforced = false
        if (Build.VERSION.SDK_INT >= 30) {
            window.insetsController?.setSystemBarsAppearance(
                0,
                WindowInsetsController.APPEARANCE_LIGHT_STATUS_BARS or
                    WindowInsetsController.APPEARANCE_LIGHT_NAVIGATION_BARS,
            )
        } else {
            @Suppress("DEPRECATION")
            var flags = window.decorView.systemUiVisibility and View.SYSTEM_UI_FLAG_LIGHT_STATUS_BAR.inv()
            if (Build.VERSION.SDK_INT >= 27) flags = flags and View.SYSTEM_UI_FLAG_LIGHT_NAVIGATION_BAR.inv()
            @Suppress("DEPRECATION")
            window.decorView.systemUiVisibility = flags
        }
    }

    private fun roundBackground(color: Int, radiusDp: Float): Drawable {
        val shape = GradientDrawable().apply {
            cornerRadius = look.dp(radiusDp)
            setColor(color)
        }
        val mask = GradientDrawable().apply {
            cornerRadius = look.dp(radiusDp)
            setColor(Color.WHITE)
        }
        return RippleDrawable(ColorStateList.valueOf(0x40FFFFFF), shape, mask)
    }

    private fun toolButton(textRes: Int, descRes: Int, id: Int, filled: Boolean = false): Button =
        Button(this).apply {
            this.id = id
            text = getString(textRes)
            contentDescription = getString(descRes)
            isAllCaps = false
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 15f)
            typeface = look.medium
            setTextColor(getColor(if (filled) R.color.photo_send_ink else R.color.photo_page_ink))
            background = roundBackground(
                getColor(if (filled) R.color.photo_send_fill else R.color.photo_tool_bg), 10f,
            )
            minimumWidth = look.px(48f)
            minimumHeight = look.px(48f)
            setPadding(look.px(8f), look.px(8f), look.px(8f), look.px(8f))
            includeFontPadding = false
            stateListAnimator = null
        }

    private fun isWideLayout(): Boolean {
        val config = resources.configuration
        return config.screenWidthDp > config.screenHeightDp || config.screenHeightDp < 480
    }

    private fun buildUi() {
        wideLayout = isWideLayout()
        detailsSendRow = null
        sendContainer = null
        if (wideLayout) buildWideLayout() else buildPortraitLayout()
        styleAspectButtons()
    }

    private fun buildStage(): PhotoStageView = PhotoStageView(this).apply {
        id = R.id.photo_send_stage
        setBackgroundColor(getColor(R.color.photo_page_ground))
        contentDescription = getString(R.string.photo_desc_to, session.peerName)
        onCropChanged = { cropDraft = it }
        opRenderer = PhotoOpRenderer(look.semibold)
        onOpCommitted = { op -> commitOp(op) }
        onTextCommitted = { text -> commitTextEdit(text) }
        onTextPicked = { index -> pickText(index) }
    }

    private fun buildTopBar(): View {
        val ink = getColor(R.color.photo_page_ink)
        closeButton = makeBarIcon(R.id.photo_send_close, R.drawable.ic_photo_close, R.string.photo_close) {
            closeFromTopBar()
        }
        undoButton = makeBarIcon(R.id.photo_send_undo, R.drawable.ic_photo_undo, R.string.photo_undo_desc) {
            undoLast()
        }
        resetButton = makeBarIcon(R.id.photo_send_reset, R.drawable.ic_photo_reset, R.string.photo_reset_desc) {
            resetAll()
        }
        title = look.label(18f, ink, look.semibold).apply {
            id = R.id.photo_send_title
            text = getString(R.string.photo_to, session.peerName)
            maxLines = 1
            ellipsize = TextUtils.TruncateAt.END
            setPadding(look.px(8f), 0, look.px(4f), 0)
        }
        return LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            minimumHeight = look.px(56f)
            setPadding(look.px(6f), look.px(4f), look.px(6f), look.px(4f))
            addView(closeButton, LinearLayout.LayoutParams(look.px(48f), look.px(48f)))
            addView(
                title,
                LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f)
                    .apply { gravity = Gravity.CENTER_VERTICAL },
            )
            addView(undoButton, LinearLayout.LayoutParams(look.px(48f), look.px(48f)))
            addView(
                resetButton,
                LinearLayout.LayoutParams(look.px(48f), look.px(48f)).apply { marginStart = look.px(2f) },
            )
        }
    }

    private fun toolTile(iconRes: Int, labelRes: Int, descRes: Int, id: Int, action: () -> Unit): LinearLayout {
        val ink = getColor(R.color.photo_page_ink)
        val tile = LinearLayout(this).apply {
            this.id = id
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER
            isClickable = true
            isFocusable = true
            contentDescription = getString(descRes)
            background = roundBackground(getColor(R.color.photo_tool_bg), 10f)
            minimumWidth = look.px(64f)
            minimumHeight = look.px(56f)
            setPadding(look.px(8f), look.px(4f), look.px(8f), look.px(4f))
            setOnClickListener { action() }
        }
        val icon = ImageView(this).apply {
            setImageResource(iconRes)
            imageTintList = ColorStateList.valueOf(ink)
            importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
        }
        val label = look.label(12f, ink, look.medium).apply {
            text = getString(labelRes)
            maxLines = 1
            includeFontPadding = false
            importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
        }
        tile.addView(icon, LinearLayout.LayoutParams(look.px(24f), look.px(24f)))
        tile.addView(
            label,
            LinearLayout.LayoutParams(LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT)
                .apply { topMargin = look.px(2f) },
        )
        return tile
    }

    private fun buildToolsRow(): View {
        cropTool = toolTile(R.drawable.ic_photo_crop, R.string.photo_crop, R.string.photo_crop_desc,
            R.id.photo_send_crop_tool) { enterCrop(keepDraft = false) }
        rotateTool = toolTile(R.drawable.ic_photo_rotate, R.string.photo_rotate, R.string.photo_rotate_desc,
            R.id.photo_send_rotate_tool) { rotateClockwise() }
        drawTool = toolTile(R.drawable.ic_photo_draw, R.string.photo_draw, R.string.photo_draw_desc,
            R.id.photo_send_draw_tool) { enterTool(EditTool.DRAW) }
        shapesTool = toolTile(R.drawable.ic_photo_shapes, R.string.photo_shapes, R.string.photo_shapes_desc,
            R.id.photo_send_shapes_tool) { enterTool(EditTool.SHAPES) }
        textTool = toolTile(R.drawable.ic_photo_text, R.string.photo_text, R.string.photo_text_desc,
            R.id.photo_send_text_tool) { enterTextTool() }
        hideTool = toolTile(R.drawable.ic_photo_hide, R.string.photo_hide, R.string.photo_hide_desc,
            R.id.photo_send_hide_tool) { enterTool(EditTool.HIDE) }
        val row = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            setPadding(look.px(8f), look.px(4f), look.px(8f), look.px(4f))
            val tiles = listOf(cropTool, rotateTool, drawTool, shapesTool, textTool, hideTool)
            tiles.forEachIndexed { index, tile ->
                addView(
                    tile,
                    LinearLayout.LayoutParams(
                        LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT,
                    ).apply { if (index > 0) marginStart = look.px(6f) },
                )
            }
        }
        return HorizontalScrollView(this).apply {
            isHorizontalScrollBarEnabled = false
            overScrollMode = View.OVER_SCROLL_NEVER
            addView(
                row,
                android.widget.FrameLayout.LayoutParams(
                    LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT,
                ),
            )
        }
    }

    private fun swatchBackground(ink: PhotoInk, selected: Boolean): Drawable =
        GradientDrawable().apply {
            cornerRadius = look.dp(10f)
            setColor(ink.argb)
            setStroke(
                look.px(if (selected) 3f else 1f),
                if (selected) getColor(R.color.photo_page_ink) else 0x55FFFFFF,
            )
        }

    private fun buildSwatches(forText: Boolean): LinearLayout {
        val inks = PhotoInk.entries
        val descRes = listOf(
            R.string.photo_colour_white, R.string.photo_colour_black, R.string.photo_colour_red,
            R.string.photo_colour_orange, R.string.photo_colour_blue,
        )
        val ids = if (forText) listOf(
            R.id.photo_send_text_colour_0, R.id.photo_send_text_colour_1, R.id.photo_send_text_colour_2,
            R.id.photo_send_text_colour_3, R.id.photo_send_text_colour_4,
        ) else listOf(
            R.id.photo_send_draw_colour_0, R.id.photo_send_draw_colour_1, R.id.photo_send_draw_colour_2,
            R.id.photo_send_draw_colour_3, R.id.photo_send_draw_colour_4,
        )
        val list = mutableListOf<Button>()
        val row = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL }
        for (i in inks.indices) {
            val ink = inks[i]
            val swatch = Button(this).apply {
                id = ids[i]
                text = ""
                contentDescription = getString(descRes[i])
                isAllCaps = false
                minimumWidth = look.px(48f)
                minimumHeight = look.px(48f)
                setPadding(0, 0, 0, 0)
                includeFontPadding = false
                stateListAnimator = null
                background = swatchBackground(ink, false)
                setOnClickListener { onColourChosen(ink, forText) }
            }
            list += swatch
            row.addView(
                swatch,
                LinearLayout.LayoutParams(0, look.px(48f), 1f)
                    .apply { if (i > 0) marginStart = look.px(6f) },
            )
        }
        if (forText) textSwatches = list else drawSwatches = list
        return row
    }

    private fun buildToolPanel(): LinearLayout {
        drawSwatches = emptyList()
        textSwatches = emptyList()
        // Draw panel: five colours, then Thin / Thick / Done.
        thinButton = toolButton(R.string.photo_thin, R.string.photo_line_thin_desc, R.id.photo_send_thin)
        thickButton = toolButton(R.string.photo_thick, R.string.photo_line_thick_desc, R.id.photo_send_thick)
        drawDoneButton = toolButton(R.string.photo_done, R.string.photo_done_desc, R.id.photo_send_draw_done, filled = true)
        thinButton.setOnClickListener { drawWidth = PhotoStrokeWidth.THIN; styleToolPanel() }
        thickButton.setOnClickListener { drawWidth = PhotoStrokeWidth.THICK; styleToolPanel() }
        drawDoneButton.setOnClickListener { exitTool() }
        val drawRow2 = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            addView(thinButton, LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f))
            addView(
                thickButton,
                LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f)
                    .apply { marginStart = look.px(8f) },
            )
            addView(
                drawDoneButton,
                LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f)
                    .apply { marginStart = look.px(8f) },
            )
        }
        shapeArrowButton = toolButton(R.string.photo_shape_arrow, R.string.photo_shape_arrow_desc, R.id.photo_send_shape_arrow)
        shapeCircleButton = toolButton(R.string.photo_shape_circle, R.string.photo_shape_circle_desc, R.id.photo_send_shape_circle)
        shapeBoxButton = toolButton(R.string.photo_shape_box, R.string.photo_shape_box_desc, R.id.photo_send_shape_box)
        shapeArrowButton.setOnClickListener { shapeKind = PhotoShape.ARROW; styleToolPanel(); refreshStage() }
        shapeCircleButton.setOnClickListener { shapeKind = PhotoShape.CIRCLE; styleToolPanel(); refreshStage() }
        shapeBoxButton.setOnClickListener { shapeKind = PhotoShape.BOX; styleToolPanel(); refreshStage() }
        shapeRow = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            visibility = View.GONE
            addView(shapeArrowButton, LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f))
            addView(
                shapeCircleButton,
                LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f)
                    .apply { marginStart = look.px(8f) },
            )
            addView(
                shapeBoxButton,
                LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f)
                    .apply { marginStart = look.px(8f) },
            )
        }
        drawPanel = LinearLayout(this).apply {
            this.id = R.id.photo_send_panel_draw
            orientation = LinearLayout.VERTICAL
            setPadding(look.px(12f), look.px(4f), look.px(12f), look.px(4f))
            addView(buildSwatches(forText = false), LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT,
            ))
            addView(
                shapeRow,
                LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT)
                    .apply { topMargin = look.px(6f) },
            )
            addView(
                drawRow2,
                LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT)
                    .apply { topMargin = look.px(6f) },
            )
        }

        // Text panel: five colours, then the size slider and Done.
        textSlider = SeekBar(this).apply {
            id = R.id.photo_send_text_slider
            max = 100
            minimumHeight = look.px(48f)
            contentDescription = getString(R.string.photo_text_size_desc)
            progressTintList = ColorStateList.valueOf(getColor(R.color.photo_send_fill))
            thumbTintList = ColorStateList.valueOf(getColor(R.color.photo_page_ink))
            progressBackgroundTintList = ColorStateList.valueOf(getColor(R.color.photo_tool_bg))
            setPadding(look.px(4f), 0, look.px(4f), 0)
            setOnSeekBarChangeListener(object : SeekBar.OnSeekBarChangeListener {
                override fun onProgressChanged(seekBar: SeekBar?, progress: Int, fromUser: Boolean) {
                    if (suppressSlider || !fromUser) return
                    val op = selectedTextOp() ?: return
                    val size = progressToTextSize(progress)
                    val updated = op.copy(size = size)
                    textPreview = updated
                    if (::stage.isInitialized) stage.textPreview = updated
                }

                override fun onStartTrackingTouch(seekBar: SeekBar?) { }

                override fun onStopTrackingTouch(seekBar: SeekBar?) {
                    val previewed = textPreview ?: return
                    val index = selectedTextIndex ?: return
                    val op = session.state.ops.getOrNull(index) as? PhotoOp.Text ?: return
                    val updated = clampTextOp(previewed)
                    textPreview = null
                    if (::stage.isInitialized) stage.textPreview = null
                    if (updated != op) session.commit(session.state.withOpReplaced(index, updated))
                    else { styleToolPanel(); refreshStage() }
                }
            })
        }
        textDoneButton = toolButton(R.string.photo_done, R.string.photo_done_desc, R.id.photo_send_text_done, filled = true)
        textDoneButton.setOnClickListener { exitTool() }
        textAddButton = toolButton(R.string.photo_text_add, R.string.photo_text_ask_title, R.id.photo_send_text_add)
        textEditButton = toolButton(R.string.photo_edit, R.string.photo_text_edit_title, R.id.photo_send_text_edit)
        textDeleteButton = toolButton(R.string.photo_delete, R.string.photo_delete, R.id.photo_send_text_delete)
        textAddButton.setOnClickListener { askText(editing = false) }
        textEditButton.setOnClickListener { askText(editing = true) }
        textDeleteButton.setOnClickListener { deleteSelectedText() }
        val textRow2 = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            addView(
                textSlider,
                LinearLayout.LayoutParams(0, look.px(48f), 1f),
            )
            addView(
                textDoneButton,
                LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT,
                ).apply { marginStart = look.px(8f) },
            )
        }
        val textRow3 = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            addView(textAddButton, LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f))
            addView(
                textEditButton,
                LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f)
                    .apply { marginStart = look.px(8f) },
            )
            addView(
                textDeleteButton,
                LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f)
                    .apply { marginStart = look.px(8f) },
            )
        }
        textPanel = LinearLayout(this).apply {
            this.id = R.id.photo_send_panel_text
            orientation = LinearLayout.VERTICAL
            setPadding(look.px(12f), look.px(4f), look.px(12f), look.px(4f))
            addView(buildSwatches(forText = true), LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT,
            ))
            addView(
                textRow2,
                LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT)
                    .apply { topMargin = look.px(4f) },
            )
            addView(
                textRow3,
                LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT)
                    .apply { topMargin = look.px(6f) },
            )
        }

        // Hide panel: Paint or Box (solid black) and Done.
        hidePaintButton = toolButton(R.string.photo_hide_paint, R.string.photo_hide_paint_desc, R.id.photo_send_hide_paint)
        hideBoxButton = toolButton(R.string.photo_hide_box, R.string.photo_hide_box_desc, R.id.photo_send_hide_box)
        hideDoneButton = toolButton(R.string.photo_done, R.string.photo_done_desc, R.id.photo_send_hide_done, filled = true)
        hidePaintButton.setOnClickListener { hidePaintMode = true; applyModeViews(); refreshStage() }
        hideBoxButton.setOnClickListener { hidePaintMode = false; applyModeViews(); refreshStage() }
        hideDoneButton.setOnClickListener { exitTool() }
        hidePanel = LinearLayout(this).apply {
            this.id = R.id.photo_send_panel_hide
            orientation = LinearLayout.HORIZONTAL
            setPadding(look.px(12f), look.px(6f), look.px(12f), look.px(4f))
            addView(hidePaintButton, LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f))
            addView(
                hideBoxButton,
                LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f)
                    .apply { marginStart = look.px(8f) },
            )
            addView(
                hideDoneButton,
                LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f)
                    .apply { marginStart = look.px(8f) },
            )
        }

        return LinearLayout(this).apply {
            this.id = R.id.photo_send_panel
            orientation = LinearLayout.VERTICAL
            visibility = View.GONE
            addView(drawPanel, LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT,
            ))
            addView(textPanel, LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT,
            ))
            addView(hidePanel, LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT,
            ))
        }
    }

    private fun buildCropRow(): LinearLayout {
        cropFree = toolButton(R.string.photo_crop_free, R.string.photo_crop_free, R.id.photo_send_crop_free)
        cropSquare = toolButton(R.string.photo_crop_square, R.string.photo_crop_square, R.id.photo_send_crop_square)
        cropReset = toolButton(R.string.photo_crop_reset, R.string.photo_crop_reset, R.id.photo_send_crop_reset)
        cropRotate = toolButton(R.string.photo_rotate, R.string.photo_rotate_desc, R.id.photo_send_crop_rotate)
        cropMirror = toolButton(R.string.photo_mirror, R.string.photo_mirror_desc, R.id.photo_send_crop_mirror)
        cropCancel = toolButton(R.string.photo_cancel, R.string.photo_cancel, R.id.photo_send_crop_cancel)
        cropDone = toolButton(R.string.photo_crop_done, R.string.photo_crop_done, R.id.photo_send_crop_done, filled = true)
        cropFree.setOnClickListener { setAspect(PhotoAspect.FREE) }
        cropSquare.setOnClickListener { setAspect(PhotoAspect.SQUARE) }
        cropReset.setOnClickListener { resetCrop() }
        cropRotate.setOnClickListener { rotateInCrop() }
        cropMirror.setOnClickListener { mirrorInCrop() }
        cropCancel.setOnClickListener { cancelCrop() }
        cropDone.setOnClickListener { doneCrop() }
        straightenSlider = SeekBar(this).apply {
            id = R.id.photo_send_straighten_slider
            max = 90
            minimumHeight = look.px(48f)
            contentDescription = getString(R.string.photo_straighten_desc)
            progressTintList = ColorStateList.valueOf(getColor(R.color.photo_send_fill))
            thumbTintList = ColorStateList.valueOf(getColor(R.color.photo_page_ink))
            progressBackgroundTintList = ColorStateList.valueOf(getColor(R.color.photo_tool_bg))
            setPadding(look.px(4f), 0, look.px(4f), 0)
            setOnSeekBarChangeListener(object : SeekBar.OnSeekBarChangeListener {
                override fun onProgressChanged(seekBar: SeekBar?, progress: Int, fromUser: Boolean) {
                    if (suppressAngleSlider || !fromUser || !cropMode) return
                    val degrees = progressToStraighten(progress)
                    straightenPreview = degrees
                    updateAngleLabel(degrees)
                    if (::stage.isInitialized) {
                        stage.straightenGuide = straightenDragging
                    }
                    loadCropPreview(previewTransform())
                }

                override fun onStartTrackingTouch(seekBar: SeekBar?) {
                    if (!cropMode) return
                    straightenDragging = true
                    if (::stage.isInitialized) {
                        stage.straightenGuide = true
                        stage.invalidate()
                    }
                }

                override fun onStopTrackingTouch(seekBar: SeekBar?) {
                    if (!cropMode) return
                    straightenDragging = false
                    if (::stage.isInitialized) stage.straightenGuide = false
                    val degrees = straightenPreview ?: session.state.transform.normalizedStraighten
                    straightenPreview = null
                    if (kotlin.math.abs(degrees - session.state.transform.normalizedStraighten) > 1e-6) {
                        session.commit(PhotoGeometry.withStraighten(session.state, degrees))
                    } else {
                        updateAngleLabel(session.state.transform.normalizedStraighten)
                        refreshStage()
                        loadCropPreview()
                    }
                }
            })
        }
        angleButton = Button(this).apply {
            id = R.id.photo_send_angle
            isAllCaps = false
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 15f)
            typeface = look.medium
            setTextColor(getColor(R.color.photo_page_ink))
            background = roundBackground(getColor(R.color.photo_tool_bg), 10f)
            minimumWidth = look.px(64f)
            minimumHeight = look.px(48f)
            setPadding(look.px(8f), look.px(8f), look.px(8f), look.px(8f))
            includeFontPadding = false
            stateListAnimator = null
            setOnClickListener { resetStraightenAngle() }
        }
        updateAngleLabel(0.0)
        val row1 = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            addView(cropFree, LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f))
            addView(
                cropSquare,
                LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f)
                    .apply { marginStart = look.px(8f) },
            )
            addView(
                cropReset,
                LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f)
                    .apply { marginStart = look.px(8f) },
            )
        }
        val row2 = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            addView(cropRotate, LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f))
            addView(
                cropMirror,
                LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f)
                    .apply { marginStart = look.px(8f) },
            )
        }
        val row3 = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            addView(angleButton, LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT, look.px(48f),
            ))
            addView(
                straightenSlider,
                LinearLayout.LayoutParams(0, look.px(48f), 1f).apply { marginStart = look.px(8f) },
            )
        }
        val row4 = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            addView(cropCancel, LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f))
            addView(
                cropDone,
                LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f)
                    .apply { marginStart = look.px(8f) },
            )
        }
        return LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(look.px(12f), look.px(6f), look.px(12f), look.px(10f))
            addView(row1, LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT))
            addView(
                row2,
                LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT)
                    .apply { topMargin = look.px(8f) },
            )
            addView(
                row3,
                LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT)
                    .apply { topMargin = look.px(4f) },
            )
            addView(
                row4,
                LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT)
                    .apply { topMargin = look.px(8f) },
            )
        }
    }

    private fun progressToStraighten(progress: Int): Double =
        clampStraighten((progress.coerceIn(0, 90) - 45).toDouble())

    private fun updateAngleLabel(degrees: Double) {
        if (!::angleButton.isInitialized) return
        val shown = when {
            degrees > 0.04 -> "+${degrees.roundToInt()}°"
            degrees < -0.04 -> "${degrees.roundToInt()}°"
            else -> "0°"
        }
        angleButton.text = shown
        angleButton.contentDescription = getString(R.string.photo_angle_reset_desc, shown)
    }

    private fun syncStraightenUi(degrees: Double) {
        if (!::straightenSlider.isInitialized) return
        suppressAngleSlider = true
        straightenSlider.progress = (degrees.roundToInt() + 45).coerceIn(0, 90)
        suppressAngleSlider = false
        updateAngleLabel(degrees)
    }

    private fun buildDetails(): TextView = look.label(14f, getColor(R.color.photo_page_soft)).apply {
        id = R.id.photo_send_details
        maxLines = 2
        ellipsize = TextUtils.TruncateAt.END
    }

    private fun buildWaits(): TextView = look.label(14f, getColor(R.color.photo_page_wait)).apply {
        id = R.id.photo_send_waits
        visibility = View.GONE
    }

    /** Optional caption sent with the photo; at most 500 Unicode characters, several lines allowed. */
    private fun buildCaptionField(): EditText = EditText(this).apply {
        id = R.id.photo_send_caption
        hint = getString(R.string.photo_caption_hint)
        background = roundBackground(getColor(R.color.photo_tool_bg), 12f)
        setPadding(look.px(14f), look.px(10f), look.px(14f), look.px(10f))
        minHeight = look.px(46f)
        setTextSize(TypedValue.COMPLEX_UNIT_SP, 16f)
        typeface = look.text
        setTextColor(getColor(R.color.photo_page_ink))
        setHintTextColor(getColor(R.color.photo_page_soft))
        inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_CAP_SENTENCES or
            InputType.TYPE_TEXT_FLAG_MULTI_LINE
        maxLines = 4
        gravity = Gravity.TOP or Gravity.START
        filters = arrayOf(InputFilter { source, start, end, dest, dstart, dend ->
            val prefix = dest.subSequence(0, dstart).toString()
            val suffix = dest.subSequence(dend, dest.length).toString()
            val base = prefix.codePointCount(0, prefix.length) + suffix.codePointCount(0, suffix.length)
            val room = PhotoModel.MAX_CAPTION_CHARS - base
            val incoming = source.subSequence(start, end).toString()
            val count = incoming.codePointCount(0, incoming.length)
            if (room <= 0) "" else if (count <= room) null
            else incoming.substring(0, incoming.offsetByCodePoints(0, room))
        })
        setText(captionDraft)
        setSelection(text.length)
        addTextChangedListener(object : android.text.TextWatcher {
            override fun beforeTextChanged(s: CharSequence?, start: Int, count: Int, after: Int) {}
            override fun onTextChanged(s: CharSequence?, start: Int, before: Int, count: Int) {}
            override fun afterTextChanged(s: android.text.Editable?) { captionDraft = s?.toString().orEmpty() }
        })
    }

    private fun buildSendButton(): Button = Button(this).apply {
        id = R.id.photo_send_button
        text = getString(R.string.photo_send)
        isAllCaps = false
        setTextSize(TypedValue.COMPLEX_UNIT_SP, 17f)
        typeface = look.semibold
        setTextColor(getColor(R.color.photo_send_ink))
        background = roundBackground(getColor(R.color.photo_send_fill), 14f)
        minimumHeight = look.px(52f)
        setPadding(look.px(16f), look.px(12f), look.px(16f), look.px(12f))
        includeFontPadding = false
        stateListAnimator = null
        setOnClickListener { send() }
    }

    private fun currentDetailsText(): String = if (session.preparing) getString(R.string.photo_preparing)
    else getString(R.string.photo_send_details, PhotoModel.sizeWords(session.prepared.photoBytes.size))

    private fun buildDetailsSendRow(screenWidthPx: Int): View {
        details = buildDetails()
        waits = buildWaits()
        waits.setPadding(look.px(12f), 0, look.px(12f), look.px(2f))
        sendButton = buildSendButton()
        val metrics = resources.displayMetrics
        val detailsPaint = TextPaint().apply {
            typeface = look.text
            textSize = TypedValue.applyDimension(TypedValue.COMPLEX_UNIT_SP, 14f, metrics)
        }
        val sendPaint = TextPaint().apply {
            typeface = look.semibold
            textSize = TypedValue.applyDimension(TypedValue.COMPLEX_UNIT_SP, 17f, metrics)
        }
        val detailWidth = detailsPaint.measureText(currentDetailsText()).toDouble()
        val sendWidth = max(look.px(120f).toDouble(),
            sendPaint.measureText(getString(R.string.photo_send)) + look.px(32f).toDouble()).toInt()
        val gap = look.px(8f)
        val usable = screenWidthPx - look.px(24f)
        val horizontal = usable - sendWidth - gap >= detailWidth / 2.0 + look.px(4f)
        return if (horizontal) {
            LinearLayout(this).apply {
                orientation = LinearLayout.HORIZONTAL
                gravity = Gravity.CENTER_VERTICAL
                setPadding(look.px(12f), look.px(6f), look.px(12f), look.px(10f))
                addView(
                    details,
                    LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f),
                )
                addView(
                    sendButton,
                    LinearLayout.LayoutParams(sendWidth, LinearLayout.LayoutParams.WRAP_CONTENT)
                        .apply { marginStart = gap },
                )
            }
        } else {
            LinearLayout(this).apply {
                orientation = LinearLayout.VERTICAL
                setPadding(look.px(12f), look.px(6f), look.px(12f), look.px(10f))
                addView(details, LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT,
                ))
                addView(
                    sendButton,
                    LinearLayout.LayoutParams(
                        LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT,
                    ).apply { topMargin = gap },
                )
            }
        }
    }

    private fun buildPortraitLayout() {
        val ground = getColor(R.color.photo_page_ground)
        val barColor = getColor(R.color.photo_page_bar)
        val screenWidth = resources.configuration.screenWidthDp * look.density.toInt()
        val root = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(ground)
        }
        root.addView(buildTopBar(), LinearLayout.LayoutParams(
            LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT,
        ))
        stage = buildStage()
        root.addView(stage, LinearLayout.LayoutParams(
            LinearLayout.LayoutParams.MATCH_PARENT, 0, 1f,
        ))
        bottomBar = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(barColor)
        }
        toolsRow = buildToolsRow()
        toolPanel = buildToolPanel()
        captionField = buildCaptionField()
        val detailsSend = buildDetailsSendRow(screenWidth)
        detailsSendRow = detailsSend
        cropRow = buildCropRow()
        bottomBar.addView(toolsRow, LinearLayout.LayoutParams(
            LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT,
        ))
        bottomBar.addView(toolPanel, LinearLayout.LayoutParams(
            LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT,
        ))
        bottomBar.addView(waits, LinearLayout.LayoutParams(
            LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT,
        ))
        bottomBar.addView(captionField, LinearLayout.LayoutParams(
            LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT,
        ).apply {
            val side = look.px(12f)
            setMargins(side, look.px(2f), side, look.px(2f))
        })
        bottomBar.addView(detailsSend, LinearLayout.LayoutParams(
            LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT,
        ))
        bottomBar.addView(cropRow, LinearLayout.LayoutParams(
            LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT,
        ))
        root.addView(bottomBar, LinearLayout.LayoutParams(
            LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT,
        ))
        setScreen(root, keyboard = true)
    }

    private fun buildWideLayout() {
        val ground = getColor(R.color.photo_page_ground)
        val barColor = getColor(R.color.photo_page_bar)
        val root = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            setBackgroundColor(ground)
        }
        stage = buildStage()
        root.addView(stage, LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.MATCH_PARENT, 0.6f))

        val column = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(barColor)
        }
        column.addView(buildTopBar(), LinearLayout.LayoutParams(
            LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT,
        ))
        details = buildDetails()
        details.setPadding(look.px(12f), look.px(8f), look.px(12f), look.px(2f))
        waits = buildWaits()
        waits.setPadding(look.px(12f), 0, look.px(12f), look.px(4f))
        toolsRow = buildToolsRow()
        toolPanel = buildToolPanel()
        cropRow = buildCropRow()
        captionField = buildCaptionField()
        sendButton = buildSendButton()
        val content = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            addView(details, LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT,
            ))
            addView(waits, LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT,
            ))
            addView(toolsRow, LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT,
            ))
            addView(toolPanel, LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT,
            ))
            addView(cropRow, LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT,
            ))
        }
        val scroll = ScrollView(this).apply {
            isFillViewport = false
            overScrollMode = View.OVER_SCROLL_IF_CONTENT_SCROLLS
            addView(
                content,
                android.widget.FrameLayout.LayoutParams(
                    LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT,
                ),
            )
        }
        column.addView(scroll, LinearLayout.LayoutParams(
            LinearLayout.LayoutParams.MATCH_PARENT, 0, 1f,
        ))
        val sendArea = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(look.px(12f), look.px(8f), look.px(12f), look.px(12f))
            addView(captionField, LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT,
            ).apply { bottomMargin = look.px(8f) })
            addView(sendButton, LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT,
            ))
        }
        sendContainer = sendArea
        column.addView(sendArea, LinearLayout.LayoutParams(
            LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT,
        ))
        root.addView(column, LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.MATCH_PARENT, 0.4f))
        setScreen(root, keyboard = true)
    }

    /** Open in any tool (crop, draw, text or hide): Send is hidden there, as in crop. */
    private fun inToolMode(): Boolean = cropMode || activeTool != EditTool.NONE

    private fun applyModeViews() {
        if (!::stage.isInitialized) return
        val pad = look.px(if (cropMode) 24f else 8f)
        stage.setPadding(pad, pad, pad, pad)
        cropRow.visibility = if (cropMode) View.VISIBLE else View.GONE
        toolsRow.visibility = if (cropMode) View.GONE else View.VISIBLE
        val toolMode = inToolMode()
        if (::captionField.isInitialized) captionField.visibility = if (toolMode) View.GONE else View.VISIBLE
        if (wideLayout) {
            details.visibility = if (toolMode) View.GONE else View.VISIBLE
            sendContainer?.visibility = if (toolMode) View.GONE else View.VISIBLE
        } else {
            detailsSendRow?.visibility = if (toolMode) View.GONE else View.VISIBLE
        }
        styleToolPanel()
        updateWaits()
    }

    private fun styleToggle(button: Button, selected: Boolean) {
        val ink = getColor(R.color.photo_page_ink)
        val onFill = getColor(R.color.photo_send_ink)
        val fill = getColor(R.color.photo_send_fill)
        val tool = getColor(R.color.photo_tool_bg)
        button.background = roundBackground(if (selected) fill else tool, 10f)
        button.setTextColor(if (selected) onFill else ink)
    }

    private fun styleToolPanel() {
        if (!::toolPanel.isInitialized) return
        val show = !cropMode && activeTool != EditTool.NONE
        toolPanel.visibility = if (show) View.VISIBLE else View.GONE
        val drawShown = show && (activeTool == EditTool.DRAW || activeTool == EditTool.SHAPES)
        drawPanel.visibility = if (drawShown) View.VISIBLE else View.GONE
        if (::shapeRow.isInitialized) {
            shapeRow.visibility = if (show && activeTool == EditTool.SHAPES) View.VISIBLE else View.GONE
        }
        textPanel.visibility = if (show && activeTool == EditTool.TEXT) View.VISIBLE else View.GONE
        hidePanel.visibility = if (show && activeTool == EditTool.HIDE) View.VISIBLE else View.GONE
        val inks = PhotoInk.entries
        for ((i, swatch) in drawSwatches.withIndex()) {
            swatch.background = swatchBackground(inks[i], inks[i] == drawInk)
        }
        val textInk = if (activeTool == EditTool.TEXT) selectedTextOp()?.color ?: drawInk else drawInk
        for ((i, swatch) in textSwatches.withIndex()) {
            swatch.background = swatchBackground(inks[i], inks[i] == textInk)
        }
        styleToggle(thinButton, drawWidth == PhotoStrokeWidth.THIN)
        styleToggle(thickButton, drawWidth == PhotoStrokeWidth.THICK)
        if (::shapeArrowButton.isInitialized) {
            styleToggle(shapeArrowButton, shapeKind == PhotoShape.ARROW)
            styleToggle(shapeCircleButton, shapeKind == PhotoShape.CIRCLE)
            styleToggle(shapeBoxButton, shapeKind == PhotoShape.BOX)
        }
        styleToggle(hidePaintButton, hidePaintMode)
        styleToggle(hideBoxButton, !hidePaintMode)
        val hasText = activeTool == EditTool.TEXT && selectedTextOp() != null
        if (::textSlider.isInitialized) {
            textSlider.isEnabled = hasText
            textSlider.alpha = if (hasText) 1f else 0.4f
        }
        if (::textEditButton.isInitialized) {
            textEditButton.isEnabled = hasText
            textEditButton.alpha = if (hasText) 1f else 0.4f
        }
        if (::textDeleteButton.isInitialized) {
            textDeleteButton.isEnabled = hasText
            textDeleteButton.alpha = if (hasText) 1f else 0.4f
        }
    }

    private fun updateWaits() {
        if (!::waits.isInitialized) return
        if (inToolMode() || session.nearby) {
            waits.visibility = View.GONE
        } else {
            waits.visibility = View.VISIBLE
            waits.text = PhotoModel.previewWaitsNear(session.peerName, texts, session.internetNet)
        }
    }

    private fun styleAspectButtons() {
        if (!::cropFree.isInitialized) return
        val ink = getColor(R.color.photo_page_ink)
        val onFill = getColor(R.color.photo_send_ink)
        val fill = getColor(R.color.photo_send_fill)
        val tool = getColor(R.color.photo_tool_bg)
        for ((button, selected) in listOf(cropFree to (aspect == PhotoAspect.FREE), cropSquare to (aspect == PhotoAspect.SQUARE))) {
            button.background = roundBackground(if (selected) fill else tool, 10f)
            button.setTextColor(if (selected) onFill else ink)
        }
    }

    private fun updateInfo() {
        if (!::details.isInitialized) return
        details.text = currentDetailsText()
        updateWaits()
    }

    private fun updateControls() {
        if (!::sendButton.isInitialized) return
        val busy = session.preparing || sending
        val canSend = !busy && activeTool == EditTool.NONE && !cropMode && session.state == session.preparedState
        sendButton.isEnabled = canSend
        sendButton.alpha = if (canSend) 1f else 0.45f
        val toolsOn = !busy
        cropTool.isEnabled = toolsOn
        rotateTool.isEnabled = toolsOn
        cropTool.alpha = if (toolsOn) 1f else 0.5f
        rotateTool.alpha = if (toolsOn) 1f else 0.5f
        if (::undoButton.isInitialized) {
            val undoOn = session.canUndo && !sending && !straightenDragging
            val resetOn = session.state.hasEdits && !cropMode && !sending
            undoButton.isEnabled = undoOn
            resetButton.isEnabled = resetOn
            undoButton.alpha = if (undoOn) 1f else 0.35f
            resetButton.alpha = if (resetOn) 1f else 0.35f
        }
    }

    private fun refreshStage() {
        if (!::stage.isInitialized) return
        val state = session.state
        stage.sourceW = session.sourceW
        stage.sourceH = session.sourceH
        stage.ops = state.ops
        stage.selectedText = selectedTextIndex
        stage.textPreview = textPreview
        stage.drawColor = drawInk
        stage.drawWidth = drawWidth
        if (cropMode) {
            val turns = state.transform.normalizedTurns
            val (rw, rh) = PhotoGeometry.rotatedSize(session.sourceW.toDouble(), session.sourceH.toDouble(), turns)
            val shown = if (cropBitmap != null && cropBitmapTransform != null) {
                cropBitmapTransform ?: previewTransform()
            } else previewTransform()
            stage.photoW = rw
            stage.photoH = rh
            stage.cropBounds = PhotoGeometry.fullBounds(session.sourceW.toDouble(), session.sourceH.toDouble(), turns)
            stage.minCropSide = PhotoGeometry.minCropSide(rw, rh)
            stage.aspect = aspect
            stage.cropRect = cropDraft
            stage.transform = shown.copy(crop = null)
            stage.tool = PhotoTool.NONE
            stage.cropMode = true
            stage.bitmap = cropBitmap ?: if (state.transform.crop == null) pageBitmap else null
        } else {
            stage.cropMode = false
            stage.bitmap = pageBitmap
            stage.photoW = pageW.toDouble()
            stage.photoH = pageH.toDouble()
            stage.transform = pageTransform
            stage.straightenGuide = false
            stage.shapeKind = shapeKind
            stage.tool = when (activeTool) {
                EditTool.DRAW -> PhotoTool.PEN
                EditTool.SHAPES -> PhotoTool.SHAPES
                EditTool.HIDE -> if (hidePaintMode) PhotoTool.HIDE_PAINT else PhotoTool.HIDE_BOX
                EditTool.TEXT -> PhotoTool.TEXT
                EditTool.NONE -> PhotoTool.NONE
            }
        }
        stage.invalidate()
    }

    private fun syncBaseDisplay() {
        val base = session.basePrepared
        val transform = session.baseTransform
        if (base === displayedBase) return
        displayedBase = base
        val gen = ++displayGen
        val target = max(resources.displayMetrics.widthPixels, resources.displayMetrics.heightPixels)
            .coerceIn(256, 2048)
        PhotoBitmaps.decodeUncached(decode = {
            PhotoPrep.decodeReceived(base.photoBytes, target)
        }) { bitmap ->
            if (gen != displayGen || isFinishing || isDestroyed) {
                bitmap?.recycle()
                return@decodeUncached
            }
            if (bitmap != null) setPageBitmap(bitmap, transform)
        }
    }

    private fun setPageBitmap(newBitmap: Bitmap, transform: PhotoTransform) {
        val old = pageBitmap
        pageBitmap = newBitmap
        pageTransform = transform
        val dims = PhotoGeometry.editedSize(PhotoEditState(transform, emptyList()), session.sourceW, session.sourceH)
        pageW = dims.first
        pageH = dims.second
        if (::stage.isInitialized && stage.bitmap === old) stage.bitmap = newBitmap
        if (old != null && old !== newBitmap && (!::stage.isInitialized || old !== stage.bitmap) && !old.isRecycled) {
            old.recycle()
        }
        refreshStage()
    }

    private fun setCropBitmap(newBitmap: Bitmap, key: PhotoTransform) {
        val old = cropBitmap
        cropBitmap = newBitmap
        cropBitmapTransform = key
        if (stage.bitmap === old) stage.bitmap = newBitmap
        if (old != null && old !== newBitmap && old !== stage.bitmap && !old.isRecycled) old.recycle()
        refreshStage()
    }

    private fun clearCropPreview() {
        val old = cropBitmap
        cropBitmap = null
        cropBitmapTransform = null
        if (::stage.isInitialized && stage.bitmap === old) stage.bitmap = null
        if (old != null && !old.isRecycled) old.recycle()
    }

    /** The crop-tool preview transform: mirror, turns, straighten preview or committed angle, no crop. */
    private fun previewTransform(): PhotoTransform {
        val t = session.state.transform
        val deg = straightenPreview ?: t.normalizedStraighten
        return t.copy(turns = t.normalizedTurns, crop = null, straighten = clampStraighten(deg))
    }

    private fun rotateClockwise() {
        if (sending || session.preparing) return
        if (cropMode) {
            rotateInCrop()
            return
        }
        if (activeTool != EditTool.NONE) exitTool()
        val next = PhotoGeometry.rotateClockwise(session.state, session.sourceW, session.sourceH)
        session.commit(next)
    }

    private fun rotateInCrop() {
        if (!cropMode || sending || session.preparing) return
        val oldTurns = session.state.transform.normalizedTurns
        val (rw, rh) = PhotoGeometry.rotatedSize(session.sourceW.toDouble(), session.sourceH.toDouble(), oldTurns)
        cropDraft = cropDraft?.let { PhotoGeometry.rotateRectClockwise(it, rw, rh) }
        straightenPreview = null
        straightenDragging = false
        if (::stage.isInitialized) stage.straightenGuide = false
        clearCropPreview()
        val next = PhotoGeometry.rotateClockwise(session.state, session.sourceW, session.sourceH)
        session.commit(next)
    }

    private fun mirrorInCrop() {
        if (!cropMode || sending || session.preparing) return
        val oldTurns = session.state.transform.normalizedTurns
        val (rw, _) = PhotoGeometry.rotatedSize(session.sourceW.toDouble(), session.sourceH.toDouble(), oldTurns)
        cropDraft = cropDraft?.let { PhotoRect(rw - it.right, it.top, rw - it.left, it.bottom) }
        straightenPreview = null
        straightenDragging = false
        if (::stage.isInitialized) stage.straightenGuide = false
        clearCropPreview()
        val next = PhotoGeometry.mirrorTransform(session.state, session.sourceW, session.sourceH)
        session.commit(next)
    }

    private fun resetStraightenAngle() {
        if (!cropMode) return
        straightenPreview = null
        straightenDragging = false
        if (::stage.isInitialized) stage.straightenGuide = false
        syncStraightenUi(0.0)
        if (kotlin.math.abs(session.state.transform.normalizedStraighten) > 1e-6) {
            session.commit(PhotoGeometry.withStraighten(session.state, 0.0))
        } else {
            refreshStage()
            loadCropPreview()
        }
    }

    private fun enterCrop(keepDraft: Boolean) {
        if (!keepDraft && (sending || session.preparing || cropMode)) return
        if (!keepDraft && activeTool != EditTool.NONE) exitTool()
        cropMode = true
        straightenPreview = null
        straightenDragging = false
        if (!keepDraft) {
            aspect = PhotoAspect.FREE
            cropDraft = PhotoGeometry.cropInBounds(session.state, session.sourceW, session.sourceH)
        }
        if (::stage.isInitialized) stage.straightenGuide = false
        syncStraightenUi(session.state.transform.normalizedStraighten)
        applyModeViews()
        styleAspectButtons()
        updateControls()
        refreshStage()
        loadCropPreview()
    }

    private fun loadCropPreview(transformOverride: PhotoTransform? = null) {
        val base = transformOverride ?: previewTransform()
        val key = base.copy(
            turns = base.normalizedTurns, crop = null,
            straighten = clampStraighten(base.normalizedStraighten),
        )
        if (cropBitmap != null && cropBitmapTransform == key) {
            refreshStage()
            return
        }
        val gen = ++cropPreviewGen
        val target = max(resources.displayMetrics.widthPixels, resources.displayMetrics.heightPixels)
            .coerceIn(256, 2048)
        session.fullPreview(key, target) { bitmap ->
            if (gen != cropPreviewGen || isFinishing || isDestroyed || !cropMode) {
                bitmap?.recycle()
                return@fullPreview
            }
            if (bitmap == null) {
                Toast.makeText(this, getString(R.string.photo_too_large), Toast.LENGTH_LONG).show()
                leaveCrop()
                return@fullPreview
            }
            setCropBitmap(bitmap, key)
        }
    }

    private fun leaveCrop() {
        cropMode = false
        straightenPreview = null
        straightenDragging = false
        cropPreviewGen++
        if (::stage.isInitialized) stage.straightenGuide = false
        applyModeViews()
        refreshStage()
        updateControls()
    }

    private fun cancelCrop() {
        if (!cropMode) return
        cropDraft = null
        leaveCrop()
        updateInfo()
    }

    private fun doneCrop() {
        if (!cropMode || sending) return
        val draft = cropDraft ?: return
        val next = PhotoGeometry.withCrop(session.state, draft, session.sourceW, session.sourceH)
        leaveCrop()
        session.commit(next)
    }

    private fun resetCrop() {
        if (!cropMode) return
        val turns = session.state.transform.normalizedTurns
        val bounds = PhotoGeometry.fullBounds(session.sourceW.toDouble(), session.sourceH.toDouble(), turns)
        cropDraft = PhotoGeometry.resetCrop(bounds, aspect)
        refreshStage()
    }

    private fun setAspect(mode: PhotoAspect) {
        if (!cropMode) return
        aspect = mode
        val turns = session.state.transform.normalizedTurns
        val bounds = PhotoGeometry.fullBounds(session.sourceW.toDouble(), session.sourceH.toDouble(), turns)
        val current = cropDraft ?: bounds
        cropDraft = if (mode == PhotoAspect.SQUARE) {
            PhotoGeometry.toSquare(current, bounds, PhotoGeometry.minCropSide(bounds.width, bounds.height))
        } else current
        styleAspectButtons()
        refreshStage()
    }

    private fun selectedTextOp(): PhotoOp.Text? {
        val index = selectedTextIndex ?: return null
        return session.state.ops.getOrNull(index) as? PhotoOp.Text
    }

    private fun progressToTextSize(progress: Int): Double {
        val w = session.sourceW.toDouble()
        val h = session.sourceH.toDouble()
        val minS = PhotoGeometry.minTextSize(w, h)
        val maxS = PhotoGeometry.maxTextSize(w, h)
        val p = progress.coerceIn(0, 100) / 100.0
        return PhotoGeometry.clampTextSize(minS + (maxS - minS) * p, w, h)
    }

    private fun syncTextSlider(size: Double) {
        if (!::textSlider.isInitialized) return
        val w = session.sourceW.toDouble()
        val h = session.sourceH.toDouble()
        val minS = PhotoGeometry.minTextSize(w, h)
        val maxS = PhotoGeometry.maxTextSize(w, h)
        val progress = if (maxS > minS) ((size - minS) / (maxS - minS) * 100.0).roundToInt() else 0
        suppressSlider = true
        textSlider.progress = progress.coerceIn(0, 100)
        suppressSlider = false
    }

    private fun validateTextSelection() {
        if (activeTool == EditTool.TEXT) {
            val index = selectedTextIndex
            val op = index?.let { session.state.ops.getOrNull(it) as? PhotoOp.Text }
            if (index == null || op == null) {
                // Stay in Text mode so another text can be picked or a new one added.
                selectedTextIndex = null
                textPreview = null
                if (::stage.isInitialized) stage.textPreview = null
            } else {
                if (op.color != drawInk) drawInk = op.color
                if (textPreview == null) syncTextSlider(op.size)
            }
        } else {
            selectedTextIndex = null
            textPreview = null
        }
    }

    private fun commitOp(op: PhotoOp) {
        if (sending || cropMode) return
        session.commit(session.state.withOp(op))
    }

    private fun commitTextEdit(updated: PhotoOp.Text) {
        if (sending || cropMode) return
        val index = selectedTextIndex ?: return
        val current = session.state.ops.getOrNull(index) as? PhotoOp.Text ?: return
        textPreview = null
        if (::stage.isInitialized) stage.textPreview = null
        if (updated != current) {
            session.commit(session.state.withOpReplaced(index, updated))
        } else {
            refreshStage()
        }
    }

    private fun enterTool(tool: EditTool) {
        if (cropMode || sending) return
        if (activeTool == tool) {
            exitTool()
            return
        }
        activeTool = tool
        selectedTextIndex = null
        textPreview = null
        if (tool == EditTool.HIDE) hidePaintMode = true
        applyModeViews()
        refreshStage()
        updateControls()
    }

    private fun exitTool() {
        if (activeTool == EditTool.NONE && selectedTextIndex == null && textPreview == null) return
        activeTool = EditTool.NONE
        selectedTextIndex = null
        textPreview = null
        if (::stage.isInitialized) stage.textPreview = null
        applyModeViews()
        refreshStage()
        updateControls()
    }

    private fun clampTextOp(op: PhotoOp.Text): PhotoOp.Text {
        val renderer = if (::stage.isInitialized) stage.opRenderer else null
        val measure = renderer ?: PhotoOpRenderer(look.semibold)
        val pad = max(2.0, op.size * 0.12)
        val halfW = measure.measureWidth(op.text, op.size) / 2.0 + pad
        val halfH = measure.lineHeight(op.size) / 2.0 + pad
        val at = PhotoGeometry.clampTextBox(
            op.at, halfW, halfH, session.sourceW, session.sourceH, session.state.transform,
        )
        return if (at == op.at) op else op.copy(at = at)
    }

    private fun enterTextTool() {
        if (cropMode || sending || session.preparing) return
        if (activeTool == EditTool.TEXT) {
            exitTool()
            return
        }
        activeTool = EditTool.TEXT
        textPreview = null
        val last = session.state.ops.indexOfLast { it is PhotoOp.Text }
        selectedTextIndex = if (last >= 0) last else null
        validateTextSelection()
        applyModeViews()
        refreshStage()
        updateControls()
        if (last < 0) askText(editing = false)
    }

    private fun pickText(index: Int) {
        if (cropMode || sending) return
        val op = session.state.ops.getOrNull(index) as? PhotoOp.Text ?: return
        activeTool = EditTool.TEXT
        selectedTextIndex = index
        textPreview = null
        if (::stage.isInitialized) stage.textPreview = null
        if (op.color != drawInk) drawInk = op.color
        validateTextSelection()
        applyModeViews()
        refreshStage()
        updateControls()
    }

    private fun askText(editing: Boolean) {
        if (cropMode || sending) return
        val existing = if (editing) selectedTextOp() else null
        if (editing && existing == null) return
        val input = EditText(this).apply {
            hint = getString(R.string.photo_text_input_hint)
            setSingleLine(true)
            imeOptions = EditorInfo.IME_ACTION_DONE
            if (existing != null) {
                setText(existing.text)
                setSelection(existing.text.length)
            }
            setPadding(look.px(16f), look.px(8f), look.px(16f), look.px(8f))
        }
        val dialog = AlertDialog.Builder(this)
            .setTitle(if (editing) R.string.photo_text_edit_title else R.string.photo_text_ask_title)
            .setView(input)
            .setNegativeButton(R.string.photo_cancel, null)
            .setPositiveButton(if (editing) R.string.photo_text_save else R.string.photo_text_add) { _, _ ->
                if (editing) editSelectedText(input.text.toString()) else addText(input.text.toString())
            }
            .create()
        dialog.window?.setSoftInputMode(
            WindowManager.LayoutParams.SOFT_INPUT_ADJUST_RESIZE or
                WindowManager.LayoutParams.SOFT_INPUT_STATE_ALWAYS_VISIBLE,
        )
        dialog.show()
        input.requestFocus()
    }

    private fun cleanText(raw: String): String = raw.replace('\n', ' ').trim()

    /** Shrink a long line's starting size so it fits across the edited picture instead of spilling out of it. */
    private fun fitTextSize(text: String, size: Double): Double {
        val renderer = if (::stage.isInitialized) stage.opRenderer else null
        val measure = renderer ?: PhotoOpRenderer(look.semibold)
        val plan = PhotoRenderPlan.of(session.sourceW, session.sourceH, session.state, 1.0)
        val turns = session.state.transform.normalizedTurns
        val available = (if (turns % 2 == 0) plan.outWidth else plan.outHeight) * 0.92
        val width = measure.measureWidth(text, size)
        val fitted = if (width > available && width > 0f) size * available / width else size
        return PhotoGeometry.clampTextSize(fitted, session.sourceW.toDouble(), session.sourceH.toDouble())
    }

    private fun addText(raw: String) {
        if (sending || cropMode) return
        val text = cleanText(raw)
        if (text.isEmpty()) return
        val state = session.state
        val (outW, outH) = PhotoGeometry.editedSize(state, session.sourceW, session.sourceH)
        val center = PhotoGeometry.outputToSource(
            PhotoPoint(outW / 2.0, outH / 2.0), session.sourceW, session.sourceH, state.transform,
        )
        val anchor = PhotoGeometry.clampTextAnchor(center, session.sourceW, session.sourceH, state.transform)
        val size = fitTextSize(text, PhotoGeometry.defaultTextSize(session.sourceW.toDouble(), session.sourceH.toDouble()))
        val op = clampTextOp(PhotoOp.Text(text, anchor, drawInk, size))
        val next = state.withOp(op)
        activeTool = EditTool.TEXT
        selectedTextIndex = next.ops.lastIndex
        textPreview = null
        session.commit(next)
    }

    private fun editSelectedText(raw: String) {
        if (sending || cropMode) return
        val index = selectedTextIndex ?: return
        val current = session.state.ops.getOrNull(index) as? PhotoOp.Text ?: return
        val text = cleanText(raw)
        if (text.isEmpty()) return
        val fitted = fitTextSize(text, current.size)
        val updated = clampTextOp(current.copy(text = text, size = fitted))
        if (updated == current) return
        session.commit(session.state.withOpReplaced(index, updated))
    }

    private fun deleteSelectedText() {
        if (sending || cropMode) return
        val index = selectedTextIndex ?: return
        if (session.state.ops.getOrNull(index) !is PhotoOp.Text) return
        val nextOps = session.state.ops.toMutableList()
        nextOps.removeAt(index)
        textPreview = null
        if (::stage.isInitialized) stage.textPreview = null
        selectedTextIndex = null
        session.commit(session.state.copy(ops = nextOps))
    }

    private fun undoLast() {
        if (sending || (cropMode && straightenDragging)) return
        textPreview = null
        if (::stage.isInitialized) stage.textPreview = null
        if (!cropMode) {
            session.undo()
            return
        }
        val before = session.state.transform
        straightenPreview = null
        session.undo()
        val after = session.state.transform
        if (after.normalizedTurns != before.normalizedTurns || after.mirror != before.mirror ||
            after.crop != before.crop
        ) {
            cropDraft = PhotoGeometry.cropInBounds(session.state, session.sourceW, session.sourceH)
        }
        syncStraightenUi(after.normalizedStraighten)
        refreshStage()
        loadCropPreview()
    }

    private fun resetAll() {
        if (cropMode || sending) return
        activeTool = EditTool.NONE
        selectedTextIndex = null
        textPreview = null
        if (::stage.isInitialized) stage.textPreview = null
        session.resetEdits()
        applyModeViews()
        refreshStage()
        updateControls()
    }

    private fun onColourChosen(ink: PhotoInk, forText: Boolean) {
        drawInk = ink
        if (forText && activeTool == EditTool.TEXT) {
            val index = selectedTextIndex
            val op = index?.let { session.state.ops.getOrNull(it) as? PhotoOp.Text }
            if (index != null && op != null && op.color != ink) {
                textPreview = null
                if (::stage.isInitialized) stage.textPreview = null
                session.commit(session.state.withOpReplaced(index, op.copy(color = ink)))
            }
        }
        styleToolPanel()
        refreshStage()
    }

    private fun send() {
        if (sending || cropMode || session.preparing || session.state != session.preparedState) return
        sending = true
        updateControls()
        val photo = session.prepared
        val token = session.token
        val rawCaption = if (::captionField.isInitialized) captionField.text.toString() else ""
        PhotoSendHolder.complete(token, photo, PhotoModel.cleanCaption(rawCaption))
        setResult(RESULT_OK, Intent().putExtra(EXTRA_TOKEN, token))
        finish()
    }

    private fun closeFromTopBar() {
        if (cropMode) cancelCrop()
        requestClose()
    }

    private fun requestClose() {
        if (session.state.hasEdits) askDiscard() else closeNow()
    }

    private fun askDiscard() {
        AlertDialog.Builder(this)
            .setTitle(R.string.photo_discard_title)
            .setNegativeButton(R.string.photo_keep_editing, null)
            .setPositiveButton(R.string.photo_discard) { _, _ -> closeNow() }
            .show()
    }

    private fun closeNow() {
        PhotoSendHolder.cancel(session.token)
        setResult(RESULT_CANCELED)
        finish()
    }

    private fun handleBack() {
        if (!::session.isInitialized) {
            finish()
            return
        }
        if (cropMode) {
            cancelCrop()
            return
        }
        if (activeTool != EditTool.NONE) {
            exitTool()
            return
        }
        if (session.state.hasEdits) askDiscard() else closeNow()
    }

    @android.annotation.SuppressLint("GestureBackNavigation") // API 33+ uses the platform callback registered in onCreate.
    @Deprecated("Back before Android 13")
    override fun onBackPressed() = handleBack()

    override fun onDestroy() {
        cropPreviewGen++
        displayGen++
        if (::session.isInitialized) {
            if (session.listener === listener) session.listener = null
            if (!isChangingConfigurations) PhotoSendHolder.cancel(session.token)
        }
        if (::stage.isInitialized) stage.bitmap = null
        pageBitmap?.let { if (!it.isRecycled) it.recycle() }
        pageBitmap = null
        cropBitmap?.let { if (!it.isRecycled) it.recycle() }
        cropBitmap = null
        super.onDestroy()
    }
}
