package org.estudely.pathweft

import android.content.Intent
import android.graphics.Bitmap
import android.graphics.drawable.BitmapDrawable
import android.util.Log
import android.view.View
import android.view.ViewGroup
import android.widget.ImageView
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * The memory bound of a 100-photo chat (review point 5), measured on the real chat list: [PhotoListActivity]
 * builds ChatRows with 100 distinct photos; the test scrolls newest-to-oldest and back and at several points
 * sums the DISTINCT bitmaps held by all rows (walking the tree for `ImageView.drawable`) plus the cache.
 * At most 40 MB at every point, and the rows on the screen do show their picture.
 */
class PhotoMemoryAndroidTest {
    /** [bytes]: the distinct bitmaps held by all rows. [onScreen]/[blank]: picture places on the screen with/without one. */
    private data class Held(val bytes: Long, val rows: Int, val onScreen: Int, val blank: Int)

    private fun measure(root: View): Held {
        val seen = java.util.IdentityHashMap<Bitmap, Boolean>()
        var rows = 0
        var onScreen = 0
        var blank = 0
        fun walk(view: View) {
            if (view is ImageView) {
                val bitmap = (view.drawable as? BitmapDrawable)?.bitmap
                if (bitmap != null) {
                    seen[bitmap] = true
                    rows++
                }
                if (view.id == R.id.photo_image && view.getGlobalVisibleRect(android.graphics.Rect())) {
                    if (bitmap == null) blank++ else onScreen++
                }
            }
            if (view is ViewGroup) for (i in 0 until view.childCount) walk(view.getChildAt(i))
        }
        walk(root)
        return Held(seen.keys.sumOf { it.allocationByteCount.toLong() }, rows, onScreen, blank)
    }

    /** What the screen holds once loading has settled. */
    private fun awaitStable(activity: PhotoListActivity): Held {
        val deadline = System.currentTimeMillis() + 90_000
        var previous: Held? = null
        var stable = 0
        while (System.currentTimeMillis() < deadline) {
            Thread.sleep(500)
            var now: Held? = null
            InstrumentationRegistry.getInstrumentation().runOnMainSync { now = measure(activity.window.decorView) }
            if (now == previous && now!!.blank == 0) {
                if (++stable >= 3) return now!!
            } else stable = 0
            previous = now
        }
        return previous!!
    }

    @Test fun hundredPhotoListStaysBoundedWhileScrolling() {
        PhotoBitmaps.evictAll()
        val instrumentation = InstrumentationRegistry.getInstrumentation()
        val monitor = instrumentation.addMonitor(PhotoListActivity::class.java.name, null, false)
        instrumentation.targetContext.startActivity(
            Intent(instrumentation.targetContext, PhotoListActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
        val activity = instrumentation.waitForMonitorWithTimeout(monitor, 60_000) as PhotoListActivity?
            ?: error("PhotoListActivity did not start")
        var most = 0L
        var mostRows = 0L
        val blanks = mutableListOf<String>()
        try {
            // As it opens (at the newest), then up to the oldest and back down.
            for (fraction in listOf<Float?>(null, 0.75f, 0.5f, 0.25f, 0f, 0.5f, 1f)) {
                if (fraction != null) instrumentation.runOnMainSync { activity.scrollToFraction(fraction) }
                val held = awaitStable(activity)
                val cache = PhotoBitmaps.cachedBytes()
                val line = "at ${fraction ?: "open"}: rows ${held.bytes} B in ${held.rows}, cache $cache B, " +
                    "on screen ${held.onScreen}, blank ${held.blank}"
                Log.i("PhotoMemory", line)
                most = maxOf(most, held.bytes + cache)
                mostRows = maxOf(mostRows, held.bytes)
                if (held.onScreen == 0 || held.blank > 0) blanks += line
            }
        } finally {
            instrumentation.runOnMainSync { activity.finish() }
            PhotoBitmaps.evictAll()
        }
        Log.i("PhotoMemory", "most: $most B (rows alone $mostRows B)")
        assertTrue("rows on the screen without a picture: $blanks", blanks.isEmpty())
        assertTrue("held $most B (rows alone $mostRows B), over 40 MB", most <= 40L * 1024 * 1024)
    }
}
