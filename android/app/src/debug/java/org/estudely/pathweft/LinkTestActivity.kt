package org.estudely.pathweft

import android.annotation.SuppressLint
import android.app.Activity
import android.bluetooth.BluetoothAdapter
import android.content.ClipData
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import android.view.View
import android.view.WindowInsets
import android.view.WindowManager
import android.widget.Button
import android.widget.LinearLayout
import android.widget.RadioButton
import android.widget.RadioGroup
import android.widget.ScrollView
import android.widget.TextView

/** The one screen of the link test build (E-100): no computer, no adb, only "Nearby devices". Plain English only. */
class LinkTestActivity : Activity() {
    companion object {
        private val TOTALS = listOf(4, 6, 8, 12)
        private const val ASK_NEARBY = 1
        private const val ASK_BLUETOOTH = 2
        private const val PURPOSE = "Tests how many phones can stay linked over Bluetooth. Keep this screen open " +
            "while it runs."
        const val RECORDS = "Saved: phone model, Android version, battery level, link counts, when you left this " +
            "screen, and the random numbers of the phones linked to yours, so the files show who was near whom. Your random number and test data go " +
            "to the other phones by Bluetooth. No names, addresses, contacts or messages. The file is sent only if " +
            "you tap Share."
        private const val ALLOW = "Allow \"Nearby devices\" first. If Android no longer asks, tap Open settings, " +
            "then Permissions, then Nearby devices, then Allow."
    }

    private val handler = Handler(Looper.getMainLooper())
    private lateinit var choices: RadioGroup
    private lateinit var start: Button
    private lateinit var stop: Button
    private lateinit var share: Button
    private lateinit var settings: Button
    /** What the test is and what it saves. Not shown while it runs, so that the numbers are in sight. */
    private lateinit var about: List<TextView>
    /** A problem found on this screen. It stays until the next Start. */
    private var notice: String? = null
    private lateinit var state: TextView
    private val refresh = object : Runnable {
        override fun run() {
            show()
            handler.postDelayed(this, 1_000)
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val pad = (20 * resources.displayMetrics.density).toInt()
        val column = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL; setPadding(pad, pad, pad, pad) }
        fun text(value: String, size: Float) = TextView(this).apply {
            text = value; textSize = size; setPadding(0, 0, 0, pad)
        }.also(column::addView)
        fun button(value: String, action: () -> Unit) = Button(this).apply {
            text = value; isAllCaps = false; textSize = 20f; setOnClickListener { action() }
        }.also(column::addView)
        text("Pathweft link test", 24f)
        about = listOf(text(PURPOSE, 18f), text(RECORDS, 14f))
        text("Links per phone. Everyone picks the same number.", 16f).setPadding(0, 0, 0, 0)
        choices = RadioGroup(this).apply { orientation = LinearLayout.HORIZONTAL }
        TOTALS.forEach { total ->
            choices.addView(RadioButton(this).apply { id = total; text = "$total"; textSize = 20f; setPadding(0, 0, pad, 0) })
        }
        choices.check(TOTALS.first())
        column.addView(choices)
        start = button("Start") { begin() }
        stop = button("Stop") { LinkTestRun.stop(this, LinkTestEnd.BUTTON); show() }
        share = button("Share results") { send() }
        state = text("", 20f)
        settings = button("Open settings") {
            startActivity(Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, Uri.fromParts("package", packageName, null)))
        }
        val scroll = ScrollView(this).apply { addView(column) }
        // Android 15 and later draw under the system bars.
        if (Build.VERSION.SDK_INT >= 30) scroll.setOnApplyWindowInsetsListener { view, insets ->
            val bars = insets.getInsets(WindowInsets.Type.systemBars())
            view.setPadding(bars.left, bars.top, bars.right, bars.bottom)
            insets
        }
        setContentView(scroll)
    }

    override fun onStart() {
        super.onStart()
        LinkTestRun.returned(this)
    }

    override fun onStop() {
        // Made again for a new theme or font size, the screen was not left.
        if (!isChangingConfigurations) LinkTestRun.left()
        super.onStop()
    }

    override fun onDestroy() {
        if (isFinishing) LinkTestRun.stop(this, LinkTestEnd.CLOSED)
        super.onDestroy()
    }

    override fun onResume() {
        super.onResume()
        handler.post(refresh)
    }

    override fun onPause() {
        handler.removeCallbacks(refresh)
        super.onPause()
    }

    @SuppressLint("MissingPermission") // Asked for above; BLUETOOTH_CONNECT is needed to ask for Bluetooth.
    private fun begin() {
        notice = null
        if (Build.VERSION.SDK_INT < BlePermissions.CENTRAL_MIN_API) {
            notice = "This test needs Android 12 or later."
            show()
            return
        }
        val missing = missing()
        if (missing.isNotEmpty()) {
            requestPermissions(missing.toTypedArray(), ASK_NEARBY)
            return
        }
        LinkTestRun.start(this, choices.checkedRadioButtonId)
        show()
        if (LinkTestRun.state().error == BluetoothOff().message) {
            startActivityForResult(Intent(BluetoothAdapter.ACTION_REQUEST_ENABLE), ASK_BLUETOOTH)
        }
    }

    private fun missing() = BlePermissions.required(Build.VERSION.SDK_INT)
        .filter { checkSelfPermission(it) != PackageManager.PERMISSION_GRANTED }

    override fun onRequestPermissionsResult(requestCode: Int, permissions: Array<out String>, results: IntArray) {
        if (requestCode != ASK_NEARBY || results.isEmpty()) return
        if (results.all { it == PackageManager.PERMISSION_GRANTED }) begin()
        else {
            notice = ALLOW
            show()
        }
    }

    @Deprecated("Deprecated in Java")
    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        if (requestCode == ASK_BLUETOOTH && resultCode == RESULT_OK) begin()
    }

    private fun send() {
        val files = LinkTestFiles.results(cacheDir)
        if (files.isEmpty()) return
        val uris = ArrayList(files.map { LinkTestFiles.uri(packageName, it) })
        val intent = if (uris.size == 1) Intent(Intent.ACTION_SEND).putExtra(Intent.EXTRA_STREAM, uris[0])
            else Intent(Intent.ACTION_SEND_MULTIPLE).putParcelableArrayListExtra(Intent.EXTRA_STREAM, uris)
        intent.setType("application/json").addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        intent.clipData = ClipData.newRawUri(files[0].name, uris[0]).also { clip ->
            uris.drop(1).forEach { clip.addItem(ClipData.Item(it)) }
        }
        startActivity(Intent.createChooser(intent, "Share results"))
    }

    private fun why(ended: String?) = when (ended) {
        LinkTestEnd.TIME -> "10 minutes are over. "
        LinkTestEnd.LEFT -> "You left this screen for more than 30 seconds. "
        else -> ""
    }

    private fun show() {
        val now = LinkTestRun.state()
        val running = LinkTestRun.running
        if (running) window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        else window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        about.forEach { it.visibility = if (running) View.GONE else View.VISIBLE }
        if (running) choices.check(now.total)
        for (i in 0 until choices.childCount) choices.getChildAt(i).isEnabled = !running
        if (notice == ALLOW && missing().isEmpty()) notice = null
        settings.visibility = if (notice == ALLOW) View.VISIBLE else View.GONE
        start.visibility = if (running) View.GONE else View.VISIBLE
        stop.visibility = if (running) View.VISIBLE else View.GONE
        val saved = if (running) 0 else LinkTestFiles.results(cacheDir).size
        share.visibility = if (saved > 0) View.VISIBLE else View.GONE
        share.text = if (saved > 1) "Share results ($saved runs)" else "Share results"
        val time = "%d:%02d".format(now.seconds / 60, now.seconds % 60)
        val delay = now.delayMs?.let { "$it ms there and back" } ?: "not measured yet"
        val problem = when (now.error) {
            null -> null
            BleWish.OFF -> "Bluetooth is off. Turn it on and the test goes on."
            BluetoothOff().message -> "Turn on Bluetooth, then tap Start."
            else -> "Problem: ${now.error}"
        }
        state.text = when {
            running -> "Running $time. Keep this screen open. It stops by itself after 10 minutes.\n\n" +
                "Links: ${now.up} of ${now.total}\nPhones linked: ${now.phones}\n" +
                "Links with no answer: ${now.silent}\nTimes a phone was lost: ${now.lost}\nDelay: $delay" +
                (problem?.let { "\n\n$it" } ?: "")
            notice != null -> notice
            problem != null -> problem
            now.seconds > 0 -> why(now.ended) + "Stopped after $time. Times a phone was lost: ${now.lost}. Delay: $delay."
            saved > 0 -> "Results from an earlier run are saved."
            else -> ""
        }
        state.visibility = if (state.text.isEmpty()) View.GONE else View.VISIBLE
    }
}
