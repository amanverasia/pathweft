package org.estudely.pathweft

import android.graphics.Rect
import android.view.View
import android.view.ViewGroup
import android.view.inspector.WindowInspector
import android.widget.TextView
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Assert.assertTrue

/**
 * That the button saying [words] is drawn whole, with all of its words. UiAutomator reports only the
 * part in sight, so a button that is cut off looks like a lower one there; the view itself knows.
 */
internal fun assertWholeButton(words: String) {
    var problem: String? = "there is no such button"
    InstrumentationRegistry.getInstrumentation().runOnMainSync {
        fun all(view: View): List<View> =
            listOf(view) + if (view is ViewGroup) (0 until view.childCount).flatMap { all(view.getChildAt(it)) } else emptyList()
        val button = WindowInspector.getGlobalWindowViews().flatMap { all(it) }.filterIsInstance<TextView>()
            .lastOrNull { it.isClickable && it.isShown && it.text.toString() == words } ?: return@runOnMainSync
        val seen = Rect()
        button.getLocalVisibleRect(seen)
        val room = button.height - button.compoundPaddingTop - button.compoundPaddingBottom
        problem = when {
            seen != Rect(0, 0, button.width, button.height) -> "only $seen of ${button.width} x ${button.height} is in sight"
            button.layout.height > room -> "its words need ${button.layout.height} and have $room"
            else -> null
        }
    }
    assertTrue("$words: $problem", problem == null)
}
