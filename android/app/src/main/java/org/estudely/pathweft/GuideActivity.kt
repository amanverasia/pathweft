package org.estudely.pathweft

import android.app.Activity
import android.content.Context
import android.content.Intent
import android.content.res.Configuration
import android.os.Build
import android.os.Bundle
import android.view.Gravity
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.widget.LinearLayout
import android.widget.ScrollView
import android.window.OnBackInvokedDispatcher

internal object Guide {
    fun shouldShow(termsAgreed: Boolean, seen: Boolean) = termsAgreed && !seen

    private fun preferences(context: Context) = context.getSharedPreferences("guide", 0)
    fun seen(context: Context) = preferences(context).getBoolean("seen", false)
    fun markSeen(context: Context) = preferences(context).edit().putBoolean("seen", true).apply()
}

internal class GuideActivity : Activity() {
    private enum class Page(val title: Int, val first: Int, val second: Int? = null) {
        WELCOME(R.string.guide_welcome, R.string.guide_private, R.string.guide_paths),
        PEOPLE(R.string.guide_people, R.string.guide_nearby, R.string.guide_away),
        INTERNET(R.string.guide_internet, R.string.guide_relays, R.string.guide_privacy),
        CHAT(R.string.guide_chat, R.string.guide_start),
    }

    private val look by lazy { Look(this) }
    private lateinit var header: LinearLayout
    private lateinit var scroll: ScrollView
    private lateinit var footer: LinearLayout
    private lateinit var page: Page
    private var bottomInset = 0

    /** Wider than high: little height is left for the text, so the bars above and below it take less. */
    private var wide = false

    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        NodeController.initialize(this)
        val root = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(look.ground)
        }
        header = LinearLayout(this).apply { gravity = Gravity.CENTER_VERTICAL }
        scroll = ScrollView(this).apply {
            isFillViewport = true
            setBackgroundColor(look.ground)
        }
        val divider = View(this).apply { setBackgroundColor(look.line) }
        footer = LinearLayout(this).apply {
            setBackgroundColor(look.ground)
            isBaselineAligned = false // else a label of two lines pushes its button down and out of the bar
            gravity = Gravity.CENTER_VERTICAL
        }
        arrange(resources.configuration)
        root.addView(header, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        root.addView(scroll, LinearLayout.LayoutParams(MATCH_PARENT, 0, 1f))
        root.addView(divider, LinearLayout.LayoutParams(MATCH_PARENT, 1.coerceAtLeast(look.px(1f))))
        root.addView(footer, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        setScreen(root, bottomBar = { bottom ->
            bottomInset = bottom
            padBars()
        })
        if (Build.VERSION.SDK_INT >= 33) {
            onBackInvokedDispatcher.registerOnBackInvokedCallback(OnBackInvokedDispatcher.PRIORITY_DEFAULT, ::back)
        }
        show(Page.entries[state?.getInt("page") ?: 0])
    }

    private fun arrange(configuration: Configuration) {
        wide = configuration.screenWidthDp > configuration.screenHeightDp
        footer.orientation = if (wide) LinearLayout.HORIZONTAL else LinearLayout.VERTICAL
        padBars()
    }

    private fun padBars() {
        val pad = look.px(24f)
        val (top, bottom) = if (wide) look.px(4f) to look.px(4f) else look.px(12f) to look.px(16f)
        header.setPadding(pad, if (wide) 0 else look.px(16f), pad, if (wide) 0 else look.px(8f))
        footer.setPadding(pad, top, pad, bottom + bottomInset)
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        val before = wide
        arrange(newConfig)
        if (wide != before) show(page)
    }

    override fun onSaveInstanceState(outState: Bundle) {
        super.onSaveInstanceState(outState)
        outState.putInt("page", page.ordinal)
    }

    @android.annotation.SuppressLint("GestureBackNavigation") // API 33+ uses the platform callback registered in onCreate.
    @Deprecated("Back before Android 13")
    override fun onBackPressed() = back()

    private fun back() {
        if (page == Page.WELCOME) complete() else show(Page.entries[page.ordinal - 1])
    }

    private fun complete(skipped: Boolean = false) {
        Guide.markSeen(this)
        TestingTelemetry.recordGuideState(this, if (skipped) "skipped" else "done") // testing telemetry (D-118)
        finish()
    }

    private fun show(current: Page) {
        page = current
        setTitle(page.title)
        val pad = look.px(24f)
        header.removeAllViews()
        header.addView(look.label(15f, look.soft, look.medium).apply {
            text = getString(R.string.guide_step, page.ordinal + 1, Page.entries.size)
        }, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f))
        header.addView(look.button(this@GuideActivity, ButtonStyle.QUIET).apply {
            setText(R.string.guide_skip)
            setOnClickListener { complete(skipped = true) }
        })
        val column = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(pad, look.px(8f), pad, look.px(16f))
        }
        scroll.removeAllViews()
        scroll.addView(column)
        scroll.scrollTo(0, 0)
        column.addView(look.label(28f, look.ink, look.bold).apply {
            setText(page.title)
            look.heading(this)
            setPadding(0, look.px(8f), 0, look.px(16f))
        })
        if (Build.VERSION.SDK_INT >= 28) column.accessibilityPaneTitle = title
        column.paragraph(page.first)
        page.second?.let { column.paragraph(it) }
        footer.removeAllViews()
        when (page) {
            Page.WELCOME, Page.PEOPLE, Page.INTERNET -> footer.action(R.string.guide_next, marginTop = 0) {
                show(Page.entries[current.ordinal + 1])
            }
            Page.CHAT -> {
                footer.action(R.string.guide_add, marginTop = 0) {
                    startActivity(Intent(this, AddPersonActivity::class.java).putExtra(AddPersonActivity.START, true))
                    complete()
                }
                footer.action(R.string.guide_later, ButtonStyle.QUIET, marginTop = look.px(8f), click = ::complete)
            }
        }
    }

    private fun LinearLayout.paragraph(message: Int) {
        addView(look.label(18f, look.ink).apply {
            setText(message)
            setLineSpacing(0f, 1.15f)
            setPadding(0, 0, 0, look.px(16f))
        })
    }

    private fun LinearLayout.action(
        label: Int,
        style: ButtonStyle = ButtonStyle.GO,
        marginTop: Int = look.px(12f),
        click: () -> Unit,
    ) {
        // Side by side in a wide window: the main button gets the width the quiet one leaves.
        val place = when {
            !wide -> LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = marginTop }
            style == ButtonStyle.GO -> LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f)
            else -> LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { marginStart = look.px(8f) }
        }
        addView(look.button(context, style).apply {
            setText(label)
            setOnClickListener { click() }
        }, place)
    }
}
