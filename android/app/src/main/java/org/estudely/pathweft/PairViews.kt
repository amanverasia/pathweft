@file:android.annotation.SuppressLint("ViewConstructor")

package org.estudely.pathweft

import android.app.Activity
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.graphics.drawable.GradientDrawable
import android.os.Build
import android.os.PersistableBundle
import android.text.Editable
import android.text.InputFilter
import android.text.InputType
import android.text.SpannableStringBuilder
import android.text.TextWatcher
import android.text.style.TtsSpan
import android.view.ActionMode
import android.view.Gravity
import android.view.View
import android.view.accessibility.AccessibilityNodeInfo
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputMethodManager
import android.widget.Button
import android.widget.EditText
import android.widget.FrameLayout
import android.widget.HorizontalScrollView
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.TextView

/** Buttons of the Add a person screens: never cut their label at 200 % text. */
private class PairButtonView(context: Context) : TextView(context) {
    override fun setEnabled(enabled: Boolean) {
        super.setEnabled(enabled)
        alpha = if (enabled) 1f else 0.4f
    }

    override fun getAccessibilityClassName(): CharSequence = Button::class.java.name
}

internal fun Look.pairButton(
    context: Context,
    label: String,
    primary: Boolean = true,
    attention: Boolean = false,
    plain: Boolean = false,
    onClick: () -> Unit,
): TextView {
    val bg = when { plain -> bar; attention -> wait; primary -> live; else -> bar }
    val fg = when { plain -> ink; attention -> onWait; primary -> onLive; else -> ink }
    return PairButtonView(context).apply {
        text = label
        setTextSize(android.util.TypedValue.COMPLEX_UNIT_SP, 16f)
        setTextColor(fg)
        typeface = semibold
        fontFeatureSettings = "tnum"
        includeFontPadding = false
        letterSpacing = -0.008f
        gravity = Gravity.CENTER
        minimumHeight = px(52f)
        setPadding(px(18f), px(10f), px(18f), px(10f))
        background = internetPressed(internetRounded(bg))
        isClickable = true
        isFocusable = true
        setOnClickListener { onClick() }
    }
}

/** One tab of Add a person: a 48 dp touch target that tells TalkBack its selected state. */
private class PairTabView(context: Context, private val selectedWord: String) : TextView(context) {
    override fun onInitializeAccessibilityNodeInfo(info: AccessibilityNodeInfo) {
        super.onInitializeAccessibilityNodeInfo(info)
        info.className = "android.widget.Button"
        info.isSelected = isSelected
        if (isSelected && Build.VERSION.SDK_INT >= 30) info.stateDescription = selectedWord
    }
}

internal fun Look.pairTab(context: Context, words: String, onClick: () -> Unit): TextView =
    PairTabView(context, context.getString(R.string.pair_tab_selected)).apply {
        text = words
        contentDescription = words
        setTextSize(android.util.TypedValue.COMPLEX_UNIT_SP, 15.5f)
        typeface = semibold
        fontFeatureSettings = "tnum"
        includeFontPadding = false
        letterSpacing = -0.01f
        gravity = Gravity.CENTER
        minimumHeight = px(48f)
        setPadding(px(10f), px(8f), px(10f), px(8f))
        isClickable = true
        isFocusable = true
        setOnClickListener { onClick() }
    }

internal fun Look.stylePairTab(view: TextView, selected: Boolean) {
    view.isSelected = selected
    view.setTextColor(if (selected) onLive else ink)
    view.background = if (selected) internetPressed(internetRounded(live, 11f)) else internetPressed(null)
}

internal fun Look.pairPill(context: Context, text: String, fill: Int, inkColor: Int, id: Int = View.NO_ID): TextView =
    label(13f, inkColor, semibold).apply {
        this.id = id
        this.text = text
        letterSpacing = -0.006f
        gravity = Gravity.CENTER
        setPadding(px(12f), px(5f), px(12f), px(5f))
        background = internetRounded(fill, 14f)
    }

internal fun Look.pairCard(context: Context, fill: Int = bar, id: Int = View.NO_ID): LinearLayout =
    LinearLayout(context).apply {
        this.id = id
        orientation = LinearLayout.VERTICAL
        background = internetRounded(fill)
        setPadding(px(16f), px(14f), px(16f), px(14f))
    }

internal fun LinearLayout.pairCardLayout(look: Look, column: LinearLayout): LinearLayout {
    column.addView(this, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply {
        setMargins(look.px(20f), look.px(6f), look.px(20f), look.px(6f))
    })
    return this
}

internal fun safetyCodeSpoken(context: Context, groups: List<String>): CharSequence {
    val spoken = SpannableStringBuilder(context.getString(R.string.pair_invite_safety_label)).append(": ")
    groups.forEachIndexed { index, digits ->
        if (index > 0) spoken.append(", ")
        spoken.append(digits, TtsSpan.DigitsBuilder(digits).build(), android.text.Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
    }
    return spoken
}

internal fun safetyCodeView(context: Context, look: Look, groups: List<String>, id: Int = View.NO_ID): PersonCodeGrid =
    PersonCodeGrid(context, look).apply {
        this.id = id
        show(groups)
        contentDescription = safetyCodeSpoken(context, groups)
        isFocusable = true
        accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
        setPadding(0, look.px(4f), 0, look.px(6f))
    }

/**
 * Whole pixels per QR module, so the code stays sharp. The bridge's rows already include the
 * 4-module quiet zone; no second quiet zone is added here.
 */
internal fun qrSharpScale(moduleCount: Int, targetPx: Int): Int =
    if (moduleCount <= 0 || targetPx <= 0) 0 else (targetPx / moduleCount).coerceAtLeast(1)

internal fun qrSharpSidePx(moduleCount: Int, targetPx: Int): Int {
    val scale = qrSharpScale(moduleCount, targetPx)
    return if (scale == 0) 0 else moduleCount * scale
}

/** A white rounded square with the modules drawn at [qrSharpScale], transparent outside the corners. */
internal fun pairQrBitmap(rows: List<String>, targetPx: Int, cornerRadiusPx: Int = 0): Bitmap? {
    val modules = rows.size
    val scale = qrSharpScale(modules, targetPx)
    if (scale == 0) return null
    val side = modules * scale
    val bitmap = Bitmap.createBitmap(side, side, Bitmap.Config.ARGB_8888)
    val canvas = Canvas(bitmap)
    val background = Paint().apply {
        isAntiAlias = true
        color = Color.WHITE
    }
    val radius = cornerRadiusPx.coerceIn(0, side / 2).toFloat()
    if (radius > 0f) {
        canvas.drawRoundRect(0f, 0f, side.toFloat(), side.toFloat(), radius, radius, background)
    } else {
        canvas.drawRect(0f, 0f, side.toFloat(), side.toFloat(), background)
    }
    val dark = Paint().apply {
        isAntiAlias = false
        color = Color.BLACK
    }
    for (y in 0 until modules) {
        val row = rows[y]
        for (x in 0 until modules) {
            if (row.getOrNull(x) == '1') {
                canvas.drawRect(
                    (x * scale).toFloat(), (y * scale).toFloat(),
                    ((x + 1) * scale).toFloat(), ((y + 1) * scale).toFloat(), dark,
                )
            }
        }
    }
    return bitmap
}

/** Corner radius stays inside the quiet zone even on a small square. */
internal fun qrCornerRadiusPx(moduleCount: Int, targetPx: Int, preferredPx: Int): Int {
    val scale = qrSharpScale(moduleCount, targetPx)
    if (scale == 0) return 0
    return preferredPx.coerceAtMost(scale * 2).coerceAtLeast(0)
}

internal fun qrView(context: Context): ImageView = ImageView(context).apply {
    scaleType = ImageView.ScaleType.CENTER
    setBackgroundColor(Color.TRANSPARENT)
    importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_YES
}

/** Copy a secret (a link or card) to the clipboard, marked sensitive to Android and cleared by callers. */
internal fun copySensitive(activity: Activity, label: String, text: String) {
    val clip = ClipData.newPlainText(label, text)
    clip.description.extras = PersistableBundle().apply {
        putBoolean("android.content.extra.IS_SENSITIVE", true)
    }
    activity.getSystemService(ClipboardManager::class.java).setPrimaryClip(clip)
}

/** The bottom-sheet frame used by Add a person and the together sheet. */
internal fun pairSheetDialog(activity: Activity, look: Look, title: String, column: LinearLayout): android.app.Dialog {
    val dialog = android.app.Dialog(activity).apply {
        requestWindowFeature(android.view.Window.FEATURE_NO_TITLE)
        setTitle(title)
        setOwnerActivity(activity)
    }
    val handle = View(activity).apply {
        background = GradientDrawable().apply { cornerRadius = look.dp(2f); setColor(look.none) }
        importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
    }
    val outer = LinearLayout(activity).apply {
        orientation = LinearLayout.VERTICAL
        gravity = Gravity.CENTER_HORIZONTAL
        setPadding(look.px(20f), look.px(12f), look.px(20f), look.px(20f))
        addView(handle, LinearLayout.LayoutParams(look.px(32f), look.px(4f)).apply { bottomMargin = look.px(14f) })
        addView(column, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
    }
    outer.background = GradientDrawable().apply {
        shape = GradientDrawable.RECTANGLE
        cornerRadii = floatArrayOf(look.dp(20f), look.dp(20f), look.dp(20f), look.dp(20f), 0f, 0f, 0f, 0f)
        setColor(look.ground)
    }
    dialog.setContentView(CappedSheetScrollView(activity).apply { addView(outer) })
    dialog.window?.apply {
        addFlags(android.view.WindowManager.LayoutParams.FLAG_SECURE)
        setLayout(MATCH_PARENT, WRAP_CONTENT)
        setGravity(Gravity.BOTTOM)
        setBackgroundDrawable(android.graphics.drawable.ColorDrawable(0))
        @Suppress("DEPRECATION") addFlags(android.view.WindowManager.LayoutParams.FLAG_DIM_BEHIND)
        attributes = attributes.apply { dimAmount = 0.45f }
    }
    return dialog
}

internal fun pairCardValue(look: Look, value: String, id: Int = View.NO_ID): TextView = look.internetRunning(look.soft).apply {
    this.id = id
    text = value
    setPadding(0, look.px(2f), 0, 0)
}

/**
 * The 6-digit entry: six boxes, but one EditText for TalkBack. Digits can't be copied,
 * selected, autofilled or saved; no comparison happens here.
 */
internal class PairDigitsInput(context: Context, private val look: Look, label: String) : FrameLayout(context) {
    private val edit = EditText(context)
    private val boxes = Array(6) { TextView(context) }
    var onChanged: ((String) -> Unit)? = null
    var onDone: (() -> Unit)? = null
    private var updating = false

    init {
        val row = LinearLayout(context).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER
            setPadding(look.px(2f), look.px(2f), look.px(2f), look.px(2f))
            importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
        }
        for (index in 0 until 6) {
            val box = look.label(24f, look.ink, look.semibold).apply {
                gravity = Gravity.CENTER
                includeFontPadding = false
                minWidth = look.px(44f)
                minHeight = look.px(56f)
                setPadding(look.px(8f), look.px(8f), look.px(8f), look.px(8f))
                background = look.internetRounded(look.bar, 10f)
                importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
                isFocusable = false
            }
            boxes[index] = box
            row.addView(box, LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply {
                if (index > 0) marginStart = look.px(6f)
            })
        }
        val scroller = HorizontalScrollView(context).apply {
            isHorizontalScrollBarEnabled = false
            importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
            addView(row, FrameLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT))
        }
        addView(scroller, LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        edit.apply {
            id = R.id.pair_sheet_digits
            hint = label
            protectInput()
            isSingleLine = true
            inputType = InputType.TYPE_CLASS_NUMBER
            filters = arrayOf(InputFilter.LengthFilter(6), InputFilter { source, start, end, dest, dstart, dend ->
                val only = source.subSequence(start, end).filter(Char::isDigit)
                only
            })
            setTextColor(Color.TRANSPARENT)
            setHintTextColor(Color.TRANSPARENT)
            background = null
            includeFontPadding = false
            isCursorVisible = false
            isLongClickable = false
            setOnLongClickListener { true }
            setTextIsSelectable(false)
            customSelectionActionModeCallback = object : ActionMode.Callback {
                override fun onCreateActionMode(mode: ActionMode?, menu: android.view.Menu?) = false
                override fun onPrepareActionMode(mode: ActionMode?, menu: android.view.Menu?) = false
                override fun onActionItemClicked(mode: ActionMode?, item: android.view.MenuItem?) = false
                override fun onDestroyActionMode(mode: ActionMode?) {}
            }
            if (Build.VERSION.SDK_INT >= 23) {
                customInsertionActionModeCallback = object : ActionMode.Callback {
                    override fun onCreateActionMode(mode: ActionMode?, menu: android.view.Menu?) = false
                    override fun onPrepareActionMode(mode: ActionMode?, menu: android.view.Menu?) = false
                    override fun onActionItemClicked(mode: ActionMode?, item: android.view.MenuItem?) = false
                    override fun onDestroyActionMode(mode: ActionMode?) {}
                }
            }
            imeOptions = EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING or EditorInfo.IME_ACTION_DONE
            setOnEditorActionListener { _, actionId, _ ->
                if (actionId == EditorInfo.IME_ACTION_DONE) { onDone?.invoke(); true } else false
            }
            addTextChangedListener(object : TextWatcher {
                override fun beforeTextChanged(s: CharSequence?, start: Int, count: Int, after: Int) {}
                override fun onTextChanged(s: CharSequence?, start: Int, before: Int, count: Int) {}
                override fun afterTextChanged(s: Editable?) {
                    if (updating) { updateBoxes(); return }
                    val cleaned = s?.toString().orEmpty().filter(Char::isDigit).take(6)
                    if (cleaned != s?.toString().orEmpty()) {
                        updating = true
                        setText(cleaned)
                        setSelection(cleaned.length)
                        updating = false
                    }
                    updateBoxes()
                    onChanged?.invoke(cleaned)
                }
            })
        }
        addView(edit, LayoutParams(MATCH_PARENT, MATCH_PARENT))
        updateBoxes()
    }

    private fun updateBoxes() {
        val value = digits()
        for (index in 0 until 6) {
            val box = boxes[index]
            box.text = value.getOrNull(index)?.toString().orEmpty()
            box.background = look.internetRounded(if (index < value.length) look.tint else look.bar, 10f)
        }
    }

    fun digits(): String = edit.text?.toString().orEmpty().filter(Char::isDigit).take(6)

    fun setDigits(raw: String) {
        val cleaned = raw.filter(Char::isDigit).take(6)
        if (digits() != cleaned) {
            updating = true
            edit.setText(cleaned)
            edit.setSelection(cleaned.length)
            updating = false
        }
        updateBoxes()
        onChanged?.invoke(cleaned)
    }

    fun clear() = setDigits("")

    fun focusInput() {
        edit.requestFocus()
        val ime = context.getSystemService(Context.INPUT_METHOD_SERVICE) as? InputMethodManager
        ime?.showSoftInput(edit, InputMethodManager.SHOW_IMPLICIT)
    }
}
