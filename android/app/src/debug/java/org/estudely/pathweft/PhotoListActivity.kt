package org.estudely.pathweft

import android.app.Activity
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Paint
import android.os.Bundle
import android.widget.LinearLayout
import android.widget.ScrollView
import java.io.ByteArrayOutputStream

/*
 * Debug only: the real chat list (ChatRows in a ScrollView, as GroupChatActivity builds it) filled with 100
 * distinct received photos, for the instrumented memory test. The newest is at the end, where a chat opens.
 */
class PhotoListActivity : Activity() {
    internal lateinit var scroll: ScrollView
    internal lateinit var history: LinearLayout
    internal lateinit var rows: ChatRows

    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        NodeController.initialize(this)
        val look = Look(this)
        val fake = FakePhotoNode(photosEnabled = true)
        val items = (0 until 100).map { n ->
            PhotoItem("list$n", false, "Ali", PhotoStatus.RECEIVED, 100, 800, 600, bytesVersion = 1,
                createdMs = 1_700_000_000_000L + n * 60_000)
        }
        for ((index, item) in items.withIndex()) fake.add(item, pictureJpeg(index), pictureJpeg(index))
        PhotoNodeHolder.useForTest(fake)
        history = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(look.px(14f), look.px(10f), look.px(14f), look.px(12f))
        }
        scroll = ScrollView(this).apply {
            isFillViewport = true
            addView(history, android.widget.FrameLayout.LayoutParams(
                android.view.ViewGroup.LayoutParams.MATCH_PARENT, android.view.ViewGroup.LayoutParams.WRAP_CONTENT))
        }
        val actions = object : ChatActions {
            override fun toggle(id: String) {}
            override fun report(about: String, id: String) {}
            override fun copy(text: String) {}
            override fun openLinks(id: String, links: List<LinkText.Link>) {}
            override fun retract(id: String) {}
            override fun page(older: Boolean) {}
            override fun earlier() {}
            override fun held() {}
            override fun reply(id: String, mine: Boolean) {}
            override fun react(id: String, mine: Boolean, emoji: Int) {}
            override fun reactions(id: String, mine: Boolean) {}
            override fun goOriginal(to: String, mine: Boolean) {}
        }
        rows = ChatRows(history, look, ChatColors(this), actions, fake)
        rows.show(items.map { ChatItem.Photo("photo:${it.id}", it.id, it.mine, author = it.peerName, photo = it) })
        setScreen(scroll)
        scroll.post { scroll.scrollTo(0, history.height) }
    }

    /** 0 is the oldest end, 1 the newest. */
    fun scrollToFraction(fraction: Float) {
        val max = history.height - scroll.height
        scroll.scrollTo(0, (max * fraction).toInt().coerceIn(0, max))
    }

    private fun pictureJpeg(seed: Int): ByteArray {
        val bitmap = Bitmap.createBitmap(800, 600, Bitmap.Config.ARGB_8888)
        val canvas = Canvas(bitmap)
        val paint = Paint()
        for (y in 0 until 600 step 60) {
            paint.color = android.graphics.Color.rgb((seed * 37 + y) % 256, 120, 200 - y / 3)
            canvas.drawRect(0f, y.toFloat(), 800f, (y + 60).toFloat(), paint)
        }
        paint.color = android.graphics.Color.WHITE
        paint.textSize = 40f
        canvas.drawText("Photo $seed", 24f, 60f, paint)
        val out = ByteArrayOutputStream()
        bitmap.compress(Bitmap.CompressFormat.JPEG, 80, out)
        bitmap.recycle()
        return JpegMarkers.stripForbiddenSegments(out.toByteArray()) ?: ByteArray(0)
    }
}
