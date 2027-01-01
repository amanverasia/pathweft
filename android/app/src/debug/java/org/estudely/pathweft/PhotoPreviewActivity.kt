package org.estudely.pathweft

import android.app.Activity
import android.content.Intent
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Paint
import android.os.Bundle
import android.view.View
import android.widget.Button
import android.widget.LinearLayout
import android.widget.ScrollView

/*
 * Debug only, for the on-screen photo checks (task: picker preview, bubbles in every state, full screen,
 * Settings, dark, 200%, 320 dp, landscape). It draws its own test pictures in code, puts them in a FakePhotoNode,
 * and shows the real bubble, preview and Settings rows against that fake. It is in the debug source set only and
 * never ships in a release build.
 */
class PhotoPreviewActivity : Activity() {
    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        NodeController.initialize(this)
        val pickW = intent.getIntExtra("pick_w", 0)
        if (pickW > 0) {
            // Debug only: feed a generated picture through the real picker-result path.
            val pickH = intent.getIntExtra("pick_h", pickW)
            val file = java.io.File(cacheDir, "debug-picked.jpg")
            file.writeBytes(testJpeg(pickW, pickH))
            PhotoFlow.onPickResult(
                this, PhotoFlow.REQUEST_PICK, RESULT_OK,
                Intent().setData(android.net.Uri.fromFile(file)), "Ali",
                intent.getBooleanExtra("nearby", false),
            )
            return
        }
        val look = Look(this)
        val colors = ChatColors(this)
        val jpeg = testJpeg(800, 600)
        val thumb = testJpeg(128, 96)
        val fake = FakePhotoNode(photosEnabled = true, nearby = false)
        val states = listOf(
            PhotoItem("s1", true, "Ali", PhotoStatus.SENDING, 40, 800, 600, bytesVersion = 1),
            PhotoItem("s2", true, "Ali", PhotoStatus.WAITING_NEAR, 0, 800, 600, bytesVersion = 1),
            PhotoItem("s3", true, "Ali", PhotoStatus.SENT, 100, 800, 600, bytesVersion = 1),
            PhotoItem("s4", true, "Ali", PhotoStatus.NOT_SENT_REFUSED, 0, 800, 600, bytesVersion = 1),
            PhotoItem("s5", true, "Ali", PhotoStatus.NOT_SENT_NO_ROOM, 0, 800, 600, bytesVersion = 1),
            PhotoItem("s6", true, "Ali", PhotoStatus.NOT_SENT_EXPIRED, 0, 800, 600, bytesVersion = 1),
            PhotoItem("s7", false, "Ali", PhotoStatus.RECEIVING, 30, 800, 600, bytesVersion = 1),
            PhotoItem("s8", false, "Ali", PhotoStatus.PAUSED_OUT_OF_REACH, 30, 800, 600, bytesVersion = 1),
            PhotoItem("s9", false, "Ali", PhotoStatus.RECEIVED, 100, 800, 600, bytesVersion = 1),
            PhotoItem("s10", false, "Ali", PhotoStatus.FAILED_RECEIVE, 0, 800, 600, bytesVersion = 1),
            PhotoItem("s11", false, "Ali", PhotoStatus.CANNOT_SHOW, 100, 800, 600, bytesVersion = 1),
            PhotoItem("s12", true, "Ali", PhotoStatus.NOT_SENT_REFUSED, 0, 800, 600, bytesVersion = 1, retryFromNode = true),
            PhotoItem("s13", false, "Ali", PhotoStatus.FAILED_ASK_AGAIN, 0, 800, 600, bytesVersion = 1),
            PhotoItem("s14", false, "Ali", PhotoStatus.FAILED_SPACE_FULL, 0, 800, 600, bytesVersion = 1),
            PhotoItem(
                "s15", true, "Ali", PhotoStatus.SENT, 100, 800, 600, bytesVersion = 1,
                members = listOf(
                    PhotoMember("Ali", "sent", null, 100),
                    PhotoMember("Mina", "failed", "refused", 0),
                    PhotoMember("Jo", "waiting", null, 0),
                ),
                sentCount = 3, recipientsTotal = 5,
            ),
        )
        for (item in states) fake.add(item, if (item.complete) jpeg else thumb)
        // One deliberately broken "photo": the bubble must say it cannot be shown.
        fake.add(PhotoItem("bad", false, "Ali", PhotoStatus.RECEIVED, 100, 10, 10, bytesVersion = 1), byteArrayOf(1, 2, 3))
        PhotoNodeHolder.useForTest(fake)

        val column = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(look.ground)
            setPadding(look.px(14f), look.px(12f), look.px(14f), look.px(12f))
        }
        val heading = look.label(20f, look.ink, look.bold).apply {
            text = "Photos preview (test)"
        }
        column.addView(heading)
        // A chat with texts and photos in time order, through the real ChatModel merge (point 1 picture).
        run {
            val t0 = 1_700_000_000_000L
            val photoA = PhotoItem("mix-a", true, "Ali", PhotoStatus.SENT, 100, 800, 600, bytesVersion = 1, createdMs = t0 + 60_000)
            val photoB = PhotoItem("mix-b", false, "Ali", PhotoStatus.RECEIVED, 100, 800, 600, bytesVersion = 1, createdMs = t0 + 180_000)
            val photoC = PhotoItem("mix-c", true, "Ali", PhotoStatus.SENT, 100, 800, 600, bytesVersion = 1, createdMs = t0 + 300_000)
            fake.add(photoA, jpeg)
            fake.add(photoB, jpeg)
            fake.add(photoC, jpeg)
            val stubActions = object : ChatActions {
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
            val mixedHistory = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
            val mixedRows = ChatRows(mixedHistory, look, colors, stubActions, fake,
                onOpenPhoto = { startActivity(Intent(this, PhotoFullActivity::class.java)
                    .putExtra(PhotoFullActivity.EXTRA_ITEM, it.id).putExtra(PhotoFullActivity.EXTRA_NAME, it.peerName)
                    .putExtra(PhotoFullActivity.EXTRA_MINE, it.mine)) },
                onRetryPhoto = { })
            val page = GroupChat.Page(listOf(
                GroupChat.Message("m1", "me", t0, "Hello — here is the view from the ridge.", true),
                GroupChat.Message("m2", "ali", t0 + 120_000, "Lovely. And this one from yesterday?", true),
                GroupChat.Message("m3", "me", t0 + 240_000, "That was the lake at dawn.", true),
            ), older = null)
            val screen = ChatModel.build(ChatInput(
                id = "ali", group = false, name = "Ali", me = "me", names = emptyMap(), page = page,
                running = true, nowMs = t0 + 300_000,
                times = ChatTimes(java.time.ZoneId.systemDefault(), java.util.Locale.getDefault(), true),
                internet = NodeController.internet, photos = listOf(photoA, photoB, photoC),
            ), ResourceChatTexts(resources))
            mixedRows.show(screen.items)
            column.addView(mixedHistory)
            val statesHeading = look.label(17f, look.ink, look.bold).apply {
                text = "Every photo state (test)"
                setPadding(0, look.px(16f), 0, look.px(4f))
            }
            column.addView(statesHeading)
        }
        val addButton = PhotoButtons.create(this, look).apply { visibility = View.VISIBLE }
        column.addView(addButton, LinearLayout.LayoutParams(look.px(48f), look.px(50f)))
        val previewButton = Button(this).apply {
            id = R.id.photo_preview_send
            text = "Preview before sending"
            isAllCaps = false
            minimumHeight = look.px(48f)
            setOnClickListener {
                val prepared = PreparedPhoto(thumb + jpeg, thumb, jpeg, 800, 600)
                val source = android.graphics.BitmapFactory.decodeByteArray(jpeg, 0, jpeg.size)
                if (source != null) {
                    PhotoFlow.openSendPage(this@PhotoPreviewActivity, PhotoPrepSourceResult.Ready(prepared, source),
                        "Ali", nearby = false, ResourcePhotoTexts(resources))
                }
            }
        }
        column.addView(previewButton)
        val fullButton = Button(this).apply {
            text = "Open full photo"
            isAllCaps = false
            minimumHeight = look.px(48f)
            setOnClickListener {
                startActivity(Intent(this@PhotoPreviewActivity, PhotoFullActivity::class.java)
                    .putExtra(PhotoFullActivity.EXTRA_ITEM, "s9")
                    .putExtra(PhotoFullActivity.EXTRA_NAME, "Ali"))
            }
        }
        column.addView(fullButton)
        val settingsButton = Button(this).apply {
            text = "Open Settings place"
            isAllCaps = false
            minimumHeight = look.px(48f)
            setOnClickListener { startActivity(Intent(this@PhotoPreviewActivity, SettingsPlaceActivity::class.java)) }
        }
        column.addView(settingsButton)
        for (item in states + PhotoItem("bad", false, "Ali", PhotoStatus.RECEIVED, 100, 10, 10, bytesVersion = 1)) {
            val row = PhotoBubbleRow(this, look, colors, fake,
                onOpen = {
                    startActivity(Intent(this, PhotoFullActivity::class.java)
                        .putExtra(PhotoFullActivity.EXTRA_ITEM, it.id)
                        .putExtra(PhotoFullActivity.EXTRA_NAME, it.peerName))
                },
                onRetry = { })
            row.bind(ChatItem.Photo("photo:${item.id}", item.id, item.mine,
                author = if (!item.mine) item.peerName else null, photo = item))
            column.addView(row, LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT,
            ).apply { topMargin = look.px(8f) })
        }
        // 100 received photos for the memory picture (review point 5): only the screenful holds pictures.
        val manyHeading = look.label(17f, look.ink, look.bold).apply {
            text = "100 photos (memory test)"
            setPadding(0, look.px(16f), 0, look.px(4f))
        }
        column.addView(manyHeading)
        val many = (0 until 100).map { n ->
            PhotoItem("mem$n", false, "Ali", PhotoStatus.RECEIVED, 100, 800, 600, bytesVersion = 1, createdMs = 1_700_000_000_000L + n)
        }
        for (item in many) fake.add(item, thumb) // all in the store before any row binds and loads
        for (item in many) {
            val row = PhotoBubbleRow(this, look, colors, fake, onOpen = { }, onRetry = { })
            row.bind(ChatItem.Photo("photo:${item.id}", item.id, false, author = "Ali", photo = item))
            column.addView(row, LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT,
            ).apply { topMargin = look.px(8f) })
        }
        setScreen(ScrollView(this).apply {
            addView(column, android.widget.FrameLayout.LayoutParams(
                android.view.ViewGroup.LayoutParams.MATCH_PARENT, android.view.ViewGroup.LayoutParams.WRAP_CONTENT))
        })
    }

    @Deprecated("Debug-only result check.")
    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        @Suppress("DEPRECATION") super.onActivityResult(requestCode, resultCode, data)
        if (requestCode == PhotoFlow.REQUEST_SEND) {
            val prepared = PhotoFlow.takeSendResult(resultCode, data)
            android.widget.Toast.makeText(
                this,
                if (prepared == null) "Send page closed"
                else "Prepared ${prepared.photo.width}x${prepared.photo.height}",
                android.widget.Toast.LENGTH_LONG,
            ).show()
        }
    }

    private fun testJpeg(width: Int, height: Int): ByteArray {
        val bitmap = Bitmap.createBitmap(width, height, Bitmap.Config.ARGB_8888)
        val canvas = Canvas(bitmap)
        val paint = Paint()
        for (y in 0 until height step 40) {
            paint.color = android.graphics.Color.rgb((y * 255) / height, 120, 200 - (y * 120) / height)
            canvas.drawRect(0f, y.toFloat(), width.toFloat(), (y + 40).toFloat(), paint)
        }
        paint.color = android.graphics.Color.WHITE
        paint.textSize = minOf(36f, width / 9f) // the words fit the picture at every size, thumbnails included
        canvas.drawText("Pathweft test photo", 24f, 60f, paint)
        val raw = PhotoPrep.encodeJpeg(bitmap, 75) ?: return ByteArray(0)
        return JpegMarkers.stripForbiddenSegments(raw) ?: ByteArray(0)
    }
}
