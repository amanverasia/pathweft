package org.estudely.pathweft

import android.Manifest
import android.app.Activity
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Bundle
import android.view.Gravity
import android.widget.FrameLayout
import android.widget.TextView

/**
 * Full-screen camera that returns the first Pathweft contact card it sees (Camera2, no extra libraries
 * beyond ZXing core). The caller requests the CAMERA permission before starting it.
 */
class ScannerActivity : Activity() {
    private lateinit var preview: QrCameraView
    private var finished = false

    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        val kind = when (intent.getStringExtra(EXTRA_KIND)) {
            KIND_PERSON -> KIND_PERSON
            KIND_INTERNET_INVITE -> KIND_INTERNET_INVITE
            KIND_FEED -> KIND_FEED
            KIND_MAILBOX_INVITE -> KIND_MAILBOX_INVITE
            KIND_GROUP_INVITE -> KIND_GROUP_INVITE
            else -> KIND_CONTACT
        }
        val decoder = when (kind) {
            KIND_PERSON -> QrFrameDecoder.person()
            KIND_INTERNET_INVITE -> QrFrameDecoder.invite()
            KIND_FEED -> QrFrameDecoder(QrFrameDecoder.FEED_PREFIX)
            KIND_MAILBOX_INVITE -> QrFrameDecoder(QrFrameDecoder.INVITE_PREFIX)
            KIND_GROUP_INVITE -> QrFrameDecoder(QrFrameDecoder.GROUP_INVITE_PREFIX)
            else -> QrFrameDecoder(QrFrameDecoder.CARD_PREFIX)
        }
        preview = QrCameraView(this).apply {
            id = R.id.scanner_preview
            this.decoder = decoder
            onCode = { text, foundKind -> finishWith(text, foundKind) }
            onUnavailable = { finishWith(null, null) }
        }
        setScreen(FrameLayout(this).apply {
            addView(preview)
            addView(TextView(this@ScannerActivity).apply {
                id = R.id.scanner_hint
                text = when (kind) {
                    KIND_INTERNET_INVITE -> getString(R.string.internet_point)
                    KIND_FEED -> "Point the camera at the feed's QR code"
                    KIND_MAILBOX_INVITE -> "Point the camera at the mailbox invite QR code"
                    KIND_GROUP_INVITE -> "Point the camera at the group invitation QR code"
                    else -> "Point the camera at the other person's Pathweft QR code"
                }
                setTextColor(0xFFFFFFFF.toInt()); setBackgroundColor(0x99000000.toInt())
                setPadding(32, 24, 32, 24); gravity = Gravity.CENTER
            }, FrameLayout.LayoutParams(FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.WRAP_CONTENT, Gravity.BOTTOM))
        })
    }

    override fun onResume() {
        super.onResume()
        if (checkSelfPermission(Manifest.permission.CAMERA) != PackageManager.PERMISSION_GRANTED) {
            finishWith(null, null)
            return
        }
        preview.start()
    }

    override fun onPause() {
        preview.stop()
        super.onPause()
    }

    private fun finishWith(card: String?, kind: String?) {
        if (finished || isFinishing) return
        finished = true
        preview.stop()
        val result = if (card != null && kind != null) {
            Intent().putExtra(EXTRA_CARD, card).putExtra(EXTRA_KIND, kind)
        } else null
        setResult(if (result != null) RESULT_OK else RESULT_CANCELED, result)
        finish()
    }

    companion object {
        const val EXTRA_CARD = "card"
        /** Which kind of card to look for, and which kind the result is. Contacts by default. */
        const val EXTRA_KIND = "kind"
        const val KIND_PERSON = "person"
        const val KIND_CONTACT = "contact"
        const val KIND_INTERNET_INVITE = "internet_invite"
        const val KIND_FEED = "feed"
        const val KIND_MAILBOX_INVITE = "mailbox_invite"
        const val KIND_GROUP_INVITE = "group_invite"
    }
}
