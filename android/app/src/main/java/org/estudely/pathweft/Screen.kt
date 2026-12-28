package org.estudely.pathweft

import android.app.Activity
import android.os.Build
import android.view.View
import android.view.WindowInsets

/** Run [show] on the main thread, unless this screen is gone by then: a dialog on a closed screen crashes the app. */
internal fun Activity.ifOpen(show: () -> Unit) = runOnUiThread { if (!isFinishing && !isDestroyed) show() }

/**
 * Show [view] clear of the status bar, the navigation buttons and a camera cutout, and with [keyboard] also of the
 * keyboard. Pass the scrolling view itself: with the space inside it, text would slide under the clock.
 * With [bottomBar], the view keeps no room at the bottom: that call gets the height of the navigation bar, so that
 * a bar of the screen's own can reach under it.
 */
internal fun Activity.setScreen(view: View, keyboard: Boolean = false, bottomBar: ((Int) -> Unit)? = null) {
    view.padForBars(keyboard, bottomBar)
    setContentView(view)
}

/** Keep the content of this view clear of the system bars and a camera cutout; see [setScreen]. */
internal fun View.padForBars(keyboard: Boolean = false, bottomBar: ((Int) -> Unit)? = null) {
    val view = this
    setOnApplyWindowInsetsListener { _, insets ->
        val left: Int
        val top: Int
        val right: Int
        val bottom: Int
        if (Build.VERSION.SDK_INT >= 30) {
            val bars = WindowInsets.Type.systemBars() or WindowInsets.Type.displayCutout()
            val space = insets.getInsets(if (keyboard) bars or WindowInsets.Type.ime() else bars)
            left = space.left; top = space.top; right = space.right; bottom = space.bottom
        } else {
            @Suppress("DEPRECATION")
            run {
                left = insets.systemWindowInsetLeft; top = insets.systemWindowInsetTop
                right = insets.systemWindowInsetRight; bottom = insets.systemWindowInsetBottom
            }
        }
        view.setPadding(left, top, right, if (bottomBar == null) bottom else 0)
        bottomBar?.invoke(bottom)
        insets
    }
}
