package org.estudely.pathweft

import android.app.Activity
import android.content.Intent
import android.content.res.Configuration
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.view.View
import android.widget.LinearLayout

/**
 * The Apps place (D-56): the apps that ask for access, the allowed ones with the built-in chat first, and the apps
 * without access for which something is still kept. A tap opens the page of one app ([AppsPageActivity]); the chat leads
 * to the Chats place. It is also where the notification of a new request leads. What it shows is worked out in
 * [AppsModel]; nothing on this screen changes what an app is allowed.
 */
class AppApprovalsActivity : Activity() {
    private val handler = Handler(Looper.getMainLooper())
    private val texts by lazy { AppsResourceTexts(resources) }
    private val navTexts by lazy { ResourceTexts(resources) }
    private lateinit var look: Look
    private lateinit var nav: NavBar
    private lateinit var list: LinearLayout
    private lateinit var rows: AppsRowList
    private lateinit var data: AppsData
    private var roomy = true
    private var shown: AppsList? = null
    private var badgesAt = 0L

    private val tick = object : Runnable {
        override fun run() {
            data.tick()
            val now = SystemClock.elapsedRealtime()
            if (now - badgesAt >= AppsData.NODE_MS) { badgesAt = now; showBadges() }
            handler.postDelayed(this, TICK_MS)
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        NodeController.initialize(this)
        look = Look(this)
        roomy = roomy(resources.configuration)
        list = LinearLayout(this).apply {
            // The tests and the Network screen's test find the Apps place by this id, as before.
            id = R.id.app_access_list
            orientation = LinearLayout.VERTICAL
            setPadding(0, 0, 0, look.px(16f))
        }
        rows = rowsFor(list)
        nav = placeScreen(look, NavBar.Place.APPS, texts.text(AppsMsg.TITLE), list)
        data = AppsData(this) { show() }
    }

    override fun onResume() {
        super.onResume()
        data.resume()
        badgesAt = 0
        handler.post(tick)
    }

    override fun onPause() {
        data.pause()
        handler.removeCallbacks(tick)
        super.onPause()
    }

    /** The rows are laid out for the room there is: on a small phone or with large text, what stands at the end goes below. */
    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        if (roomy(newConfig) == roomy) return
        roomy = !roomy
        list.removeAllViews()
        rows = rowsFor(list)
        shown = null
        show()
    }

    private fun rowsFor(container: LinearLayout) = AppsRowList(container, ::create) { (it as AppsItem).key }

    private fun create(item: Any): View = when (item) {
        is AppsItem.App -> AppsRow(this, look, roomy, ::open)
        is AppsItem.Heading -> AppsHeadingRow(this, look)
        else -> AppsTextRow(this, look)
    }

    private fun show() {
        val screen = AppsModel.list(data.input(), texts)
        if (screen == shown) return
        val asking = shown?.asking
        shown = screen
        rows.show(screen.items)
        if (asking != screen.asking) showBadges()
    }

    private fun showBadges() = Places.badges(this) { unread, asking -> nav.showCounts(unread, asking, navTexts) }

    private fun open(item: AppsItem.App) {
        if (item.kind == AppsKind.BUILT_IN) return Places.open(this, NavBar.Place.CHATS)
        startActivity(Intent(this, AppsPageActivity::class.java).putExtra(AppsPageActivity.EXTRA_APP, item.channel))
    }

    private companion object {
        const val TICK_MS = 2_000L
        /** Below this width, in steps of the text size, the end of a row goes below it. */
        const val ROOMY_DP = 340

        fun roomy(configuration: Configuration) =
            configuration.screenWidthDp / configuration.fontScale.coerceAtLeast(0.5f) >= ROOMY_DP
    }
}
