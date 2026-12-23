package org.estudely.pathweft

import android.app.Activity
import android.content.Intent
import android.os.Bundle
import android.view.Gravity
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ScrollView
import org.json.JSONObject

/** Together (design 4.5): show the own code big, then scan theirs on the same page. */
internal class TogetherActivity : Activity() {
    private val cards = CardScan(this)
    private val start = StartFlow(this) {}
    private val dialogs = ContactDialogs(this, { scan() }, onInvite = {
        if (!NodeController.running && !PathweftService.active && Terms.agreed(this)) start.startNetwork(bluetooth = true)
    })
    private val look by lazy { Look(this) }
    private lateinit var qr: ImageView
    private lateinit var ownName: android.widget.TextView

    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        NodeController.initialize(this)
        setTitle(R.string.add_person_together_title)
        val column = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(0, 0, 0, look.px(24f))
        }
        column.addView(PersonHead(this, look, ::finish, null).apply { title.setText(R.string.add_person_together_title) })
        column.addView(look.internetRunning(look.soft).apply {
            setText(R.string.together_intro)
            setPadding(look.px(20f), look.px(8f), look.px(20f), look.px(16f))
        })
        qr = ImageView(this).apply {
            id = R.id.together_qr
            contentDescription = getString(R.string.together_qr)
            scaleType = ImageView.ScaleType.FIT_CENTER
            adjustViewBounds = true
            visibility = View.GONE
        }
        val qrBox = LinearLayout(this).apply {
            gravity = Gravity.CENTER_HORIZONTAL
            setPadding(look.px(20f), 0, look.px(20f), 0)
            addView(qr, LinearLayout.LayoutParams(look.px(280f), look.px(280f)))
        }
        column.addView(qrBox)
        ownName = look.label(17.5f, look.ink, look.semibold).apply {
            id = R.id.together_name
            gravity = Gravity.CENTER_HORIZONTAL
            letterSpacing = -0.018f
            setPadding(look.px(20f), look.px(12f), look.px(20f), 0)
        }
        column.addView(ownName)
        column.addView(look.internetTextButton(this, getString(R.string.own_name_change), look.live) {
            dialogs.askOwnName { loadCard() }
        }.apply {
            id = R.id.together_change
            gravity = Gravity.CENTER
            setPadding(look.px(20f), look.px(4f), look.px(20f), look.px(4f))
            minimumHeight = look.px(48f)
        })
        val scan = PersonWideButton(this, look, R.drawable.ic_card).apply {
            id = R.id.together_scan
            label.setText(R.string.together_scan)
            contentDescription = getString(R.string.together_scan)
            setOnClickListener { scan() }
        }
        column.addView(scan, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply {
            setMargins(look.px(20f), look.px(12f), look.px(20f), 0)
        })
        column.addView(look.internetRunning(look.soft).apply {
            setText(R.string.together_note)
            setPadding(look.px(20f), look.px(16f), look.px(20f), 0)
        })
        setScreen(ScrollView(this).apply {
            setBackgroundColor(look.ground)
            addView(column)
        })
        loadCard()
    }

    private fun loadCard() {
        ownName.text = ContactNames.own(this).orEmpty()
        if (BuildConfig.DEBUG && pictureCard != null) {
            showCard(pictureCard!!)
            return
        }
        dialogs.requestMyCard(done = { loadCard() }) { showCard(it) }
    }

    private fun showCard(result: JSONObject) {
        ifOpen {

            qr.setImageBitmap(dialogs.qrBitmap(result.getJSONArray("qr")))
            qr.visibility = View.VISIBLE
        }
    }

    private fun scan() = cards.scan(ScannerActivity.KIND_PERSON)

    @Deprecated("Plain Activity result API")
    override fun onActivityResult(code: Int, resultCode: Int, data: Intent?) {
        @Suppress("DEPRECATION") super.onActivityResult(code, resultCode, data)
        cards.onActivityResult(code, resultCode, data) { kind, card ->
            when (kind) {
                ScannerActivity.KIND_CONTACT, ScannerActivity.KIND_INTERNET_INVITE -> dialogs.check(card)
            }
        }
    }

    override fun onRequestPermissionsResult(code: Int, permissions: Array<out String>, results: IntArray) {
        if (start.onPermissionResult(code, permissions, results)) return
        if (!cards.onPermissionResult(code, results)) super.onRequestPermissionsResult(code, permissions, results)
    }

    companion object {
        /**
         * Only for the instrumented tests of this page, and only in debug builds: a made-up own card,
         * so the page can be shown without a node. Null in the app.
         */
        @Volatile internal var pictureCard: JSONObject? = null
    }
}
