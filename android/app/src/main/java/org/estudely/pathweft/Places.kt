package org.estudely.pathweft

import android.app.Activity
import android.content.Intent
import android.view.Gravity
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.widget.LinearLayout
import android.widget.ScrollView

/**
 * The four places at the bottom of the app (D-56): Network, Chats, Apps and Settings. Network is the start of the app.
 * Each other place opens above it, and going from one of them to another replaces it, so Back leads to Network when
 * the task opened from Network. The places are peers, so switching with the bottom bar is instant (no animation, E-78),
 * identical in every direction regardless of window layering. Back, sub-pages, and in-content shortcuts keep Android's
 * own animations.
 */
internal interface PlaceHost {
    val screenClass: Class<out Activity>
    fun start(target: Class<out Activity>, flags: Int)
    fun finish()
    fun clearTransition()
}

internal object Places {
    /** The screen of each place. When a place gets a new screen, its line here changes, and nothing else has to. */
    fun screen(place: NavBar.Place): Class<out Activity> = when (place) {
        NavBar.Place.NETWORK -> MainActivity::class.java
        NavBar.Place.CHATS -> InboxActivity::class.java
        NavBar.Place.APPS -> AppApprovalsActivity::class.java
        NavBar.Place.SETTINGS -> SettingsPlaceActivity::class.java
    }

    fun open(from: Activity, place: NavBar.Place, fromBar: Boolean = false) {
        open(object : PlaceHost {
            override val screenClass: Class<out Activity> = from.javaClass
            override fun start(target: Class<out Activity>, flags: Int) =
                from.startActivity(Intent(from, target).addFlags(flags))
            override fun finish() = from.finish()
            override fun clearTransition() {
                // Otherwise Android slides a place in as it opens above Network, and the other way when switching
                // back to Network closes the place above it. Clearing only this switch's transition (0, 0) makes
                // every bar switch instant and identical in every direction on Android 8 to 17 regardless of window
                // layering, without affecting Back (unlike overrideActivityTransition on Android 14+, which persists
                // on the activity).
                @Suppress("DEPRECATION")
                from.overridePendingTransition(0, 0)
            }
        }, place, fromBar)
    }

    internal fun open(host: PlaceHost, place: NavBar.Place, fromBar: Boolean = false) {
        val target = screen(place)
        if (host.screenClass == target) return
        host.start(target, Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP)
        if (host.screenClass != MainActivity::class.java && place != NavBar.Place.NETWORK) host.finish()
        if (fromBar) host.clearTransition()
    }

    /** The numbers on the badges: unread chats and apps that ask for access. [done] runs on the main thread. */
    fun badges(activity: Activity, done: (unread: Int, appsAsking: Int) -> Unit) {
        val asking = try { AppAccessRegistry.summarize(AppAccess.list(activity)).pending } catch (_: Exception) { 0 }
        if (!NodeController.running) return done(0, asking)
        NodeController.loadInbox { snapshot ->
            activity.runOnUiThread { if (!activity.isFinishing && !activity.isDestroyed) done(snapshot?.unread ?: 0, asking) }
        }
    }
}

/** The badges with the words that TalkBack says for them. */
internal fun NavBar.showCounts(unread: Int, appsAsking: Int, texts: NetworkTexts) = show(unread, appsAsking,
    if (unread > 0) texts.plural(Plural.NAV_CHATS_UNREAD, unread, unread) else texts.text(Msg.NAV_CHATS),
    if (appsAsking > 0) texts.plural(Plural.NAV_APPS_ASKING, appsAsking, appsAsking) else texts.text(Msg.NAV_APPS))

/**
 * The frame of a place: its [title] at the top with an optional [action] at the end, the [content], and the four places
 * at the bottom, clear of the system bars. With [scroll] the content scrolls; a screen with a list of its own or a
 * text field at the bottom passes false. Returns the bar, for [showCounts]. Use the theme `PathweftNetworkTheme`.
 */
internal fun Activity.placeScreen(
    look: Look, here: NavBar.Place, title: String, content: View, action: View? = null, scroll: Boolean = true,
): NavBar {
    val name = look.label(25f, look.ink, look.bold).apply { text = title; look.heading(this) }
    val top = LinearLayout(this).apply {
        gravity = Gravity.CENTER_VERTICAL
        minimumHeight = look.px(72f)
        setPadding(look.px(20f), look.px(8f), look.px(12f), 0)
        addView(name, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f))
        action?.let { addView(it) }
    }
    val body = if (scroll) ScrollView(this).apply { addView(content) } else content
    val nav = NavBar(this, look, here) { Places.open(this, it, fromBar = true) }
    val root = LinearLayout(this).apply {
        orientation = LinearLayout.VERTICAL
        setBackgroundColor(look.ground)
        addView(top)
        addView(body, LinearLayout.LayoutParams(MATCH_PARENT, 0, 1f))
        addView(nav, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
    }
    setScreen(root, bottomBar = { nav.setBottomInset(it) })
    return nav
}
