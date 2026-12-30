package org.estudely.pathweft

import android.content.Intent
import android.graphics.Bitmap
import android.graphics.drawable.BitmapDrawable
import android.os.SystemClock
import android.view.View
import android.view.ViewGroup
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.TextView
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Assert.assertEquals
import org.junit.Test
import java.io.ByteArrayOutputStream

/** One photo bubble on the screen: a broken picture keeps its place, a failed read is tried again. */
class PhotoRowAndroidTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()

    private fun jpeg(): ByteArray {
        val bitmap = Bitmap.createBitmap(800, 600, Bitmap.Config.ARGB_8888)
        bitmap.eraseColor(android.graphics.Color.rgb(40, 110, 150))
        val out = ByteArrayOutputStream()
        bitmap.compress(Bitmap.CompressFormat.JPEG, 80, out)
        return JpegMarkers.stripForbiddenSegments(out.toByteArray())!!
    }

    private fun item(id: String) = PhotoItem(id, false, "Ali", PhotoStatus.RECEIVED, 100, 800, 600, bytesVersion = 1)

    private fun await(what: String, condition: () -> Boolean) {
        val deadline = SystemClock.elapsedRealtime() + 15_000
        var met = false
        while (!met) {
            check(SystemClock.elapsedRealtime() < deadline) { "Timed out: $what" }
            SystemClock.sleep(100)
            instrumentation.runOnMainSync { met = condition() }
        }
    }

    /** The rows of [items] on an empty screen, read from [node]. */
    private fun rows(node: PhotoNode, items: List<PhotoItem>, check: (List<PhotoBubbleRow>) -> Unit) {
        PhotoBitmaps.evictAll()
        val monitor = instrumentation.addMonitor(PhotoListActivity::class.java.name, null, false)
        instrumentation.targetContext.startActivity(
            Intent(instrumentation.targetContext, PhotoListActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
        val activity = instrumentation.waitForMonitorWithTimeout(monitor, 60_000)!!
        try {
            var made = emptyList<PhotoBubbleRow>()
            instrumentation.runOnMainSync {
                val column = LinearLayout(activity).apply { orientation = LinearLayout.VERTICAL }
                made = items.map { photo ->
                    PhotoBubbleRow(activity, Look(activity), ChatColors(activity), node, onOpen = {}, onRetry = {}).also {
                        it.bind(ChatItem.Photo("photo:${photo.id}", photo.id, false, author = "Ali", photo = photo))
                        column.addView(it)
                    }
                }
                activity.setContentView(column)
            }
            check(made)
        } finally {
            instrumentation.runOnMainSync { activity.finish() }
            PhotoBitmaps.evictAll()
        }
    }

    private fun image(row: View): ImageView = row.findViewById(R.id.photo_image)

    private fun texts(view: View): List<String> = when {
        view.visibility != View.VISIBLE -> emptyList()
        view is TextView -> listOf(view.text.toString())
        view is ViewGroup -> (0 until view.childCount).flatMap { texts(view.getChildAt(it)) }
        else -> emptyList()
    }

    /** The system picker closes at once when asked for at most one image, so it is not asked for a number. */
    @Test fun theSystemPickerOpens() {
        val monitor = instrumentation.addMonitor(PhotoListActivity::class.java.name, null, false)
        instrumentation.targetContext.startActivity(
            Intent(instrumentation.targetContext, PhotoListActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
        val activity = instrumentation.waitForMonitorWithTimeout(monitor, 60_000)!!
        try {
            instrumentation.runOnMainSync { PhotoFlow.launch(activity) }
            SystemClock.sleep(4_000)
            var covered = false
            instrumentation.runOnMainSync { covered = !activity.hasWindowFocus() }
            org.junit.Assert.assertTrue("the picker is open over the app", covered)
            instrumentation.uiAutomation.executeShellCommand("input keyevent 4").close()
        } finally {
            instrumentation.runOnMainSync { activity.finish() }
        }
    }

    @Test fun aBrokenPictureKeepsItsBoxAndItsWords() {
        val fake = FakePhotoNode(photosEnabled = true)
        fake.add(item("good"), jpeg())
        fake.add(item("broken"), byteArrayOf(1, 2, 3))
        val words = instrumentation.targetContext.getString(R.string.photo_cannot_show)
        rows(fake, listOf(item("good"), item("broken"))) { (good, broken) ->
            await("both settled") { (image(good).drawable as? BitmapDrawable)?.bitmap != null && words in texts(broken) && good.height > 0 }
            instrumentation.waitForIdleSync()
            instrumentation.runOnMainSync {
                assertEquals("the broken picture keeps the height of its box", good.height, broken.height)
                broken.setHeld(false)
                assertEquals("released, it still says why there is no picture", true, words in texts(broken))
            }
        }
    }

    @Test fun aPictureThatCouldNotBeReadIsTriedAgain() {
        val fake = FakePhotoNode(photosEnabled = true)
        fake.add(item("late"), jpeg())
        var reads = 0
        val slow = object : PhotoNode by fake {
            // The first read times out.
            @Synchronized override fun readPhotoBytes(itemId: String, thumbnail: Boolean): ByteArray? =
                if (reads++ == 0) null else fake.readPhotoBytes(itemId, thumbnail)
        }
        rows(slow, listOf(item("late"))) { (row) ->
            await("the picture after a second read") { (image(row).drawable as? BitmapDrawable)?.bitmap != null }
            assertEquals("read again after the first failure", 2, reads)
        }
    }
}
