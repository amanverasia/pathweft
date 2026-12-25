package org.estudely.pathweft

import android.app.Activity
import android.content.Context
import android.content.Intent
import android.os.Build
import android.os.Bundle
import android.view.Gravity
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
    private lateinit var scroll: ScrollView
    private lateinit var page: Page

    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        NodeController.initialize(this)
        scroll = ScrollView(this).apply { setBackgroundColor(look.ground) }
        setScreen(scroll)
        if (Build.VERSION.SDK_INT >= 33) {
            onBackInvokedDispatcher.registerOnBackInvokedCallback(OnBackInvokedDispatcher.PRIORITY_DEFAULT, ::back)
        }
        show(Page.entries[state?.getInt("page") ?: 0])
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
        val column = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            val pad = look.px(24f)
            setPadding(pad, pad, pad, pad)
        }
        scroll.removeAllViews()
        scroll.addView(column)
        scroll.scrollTo(0, 0)
        val header = LinearLayout(this).apply {
            gravity = Gravity.CENTER_VERTICAL
            addView(look.label(15f, look.soft, look.medium).apply {
                text = getString(R.string.guide_step, page.ordinal + 1, Page.entries.size)
            }, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f))
            addView(look.button(this@GuideActivity, ButtonStyle.QUIET).apply {
                setText(R.string.guide_skip)
                setOnClickListener { complete(skipped = true) }
            })
        }
        column.addView(header)
        column.addView(look.label(28f, look.ink, look.bold).apply {
            setText(page.title)
            look.heading(this)
            setPadding(0, look.px(28f), 0, look.px(16f))
        })
        if (Build.VERSION.SDK_INT >= 28) column.accessibilityPaneTitle = title
        column.paragraph(page.first)
        page.second?.let { column.paragraph(it) }
        when (page) {
            Page.WELCOME, Page.PEOPLE -> column.action(R.string.guide_next) { show(Page.entries[current.ordinal + 1]) }
            Page.INTERNET -> internetActions(column)
            Page.CHAT -> {
                column.action(R.string.guide_add) {
                    startActivity(Intent(this, AddPersonActivity::class.java).putExtra(AddPersonActivity.START, true))
                    complete()
                }
                column.action(R.string.guide_later, ButtonStyle.QUIET, ::complete)
            }
        }
    }

    private fun internetActions(column: LinearLayout) {
        fun choices(enabled: Boolean) {
            if (enabled) {
                column.paragraph(R.string.guide_on)
                column.action(R.string.guide_next) { show(Page.CHAT) }
            } else {
                column.action(R.string.guide_turn_on) {
                    explainInternet { if (column.parent == scroll) show(Page.CHAT) }
                }
                column.action(R.string.guide_not_now, ButtonStyle.QUIET) { show(Page.CHAT) }
            }
        }
        internetCall("internet_status", failed = { choices(NodeController.internet.enabled) }) {
            choices(InternetModel(it).enabled)
        }
    }

    private fun LinearLayout.paragraph(message: Int) {
        addView(look.label(18f, look.ink).apply {
            setText(message)
            setLineSpacing(0f, 1.15f)
            setPadding(0, 0, 0, look.px(16f))
        })
    }

    private fun LinearLayout.action(label: Int, style: ButtonStyle = ButtonStyle.GO, click: () -> Unit) {
        addView(look.button(context, style).apply {
            setText(label)
            setOnClickListener { click() }
        }, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = look.px(12f) })
    }
}
