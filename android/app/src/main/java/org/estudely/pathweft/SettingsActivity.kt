package org.estudely.pathweft

import android.app.Activity
import android.app.AlertDialog
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Intent
import android.content.pm.PackageManager
import android.content.res.ColorStateList
import android.graphics.Typeface
import android.graphics.drawable.ColorDrawable
import android.graphics.drawable.GradientDrawable
import android.graphics.drawable.RippleDrawable
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.text.InputType
import android.view.Gravity
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.view.WindowManager
import android.view.accessibility.AccessibilityNodeInfo
import android.widget.EditText
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import android.widget.Toast
import org.json.JSONArray
import org.json.JSONObject
import java.net.Inet4Address
import java.net.NetworkInterface
import java.util.concurrent.RejectedExecutionException

/**
 * "Developer & advanced", below Settings ([SettingsPlaceActivity]): the single home for the
 * live status diagnostics, Node ID and public key copy, Mailbox, Feeds, Secure sessions,
 * Saved outgoing / incoming inspectors, Fixed routes & raw JSON settings, and the in-memory
 * network log. Styled in [PathweftNetworkTheme] using [Look] (E-120 / D-136).
 */
class SettingsActivity : Activity() {
    private val handler = Handler(Looper.getMainLooper())
    private val texts by lazy { ResourceSettingsTexts(resources) }
    private lateinit var look: Look
    private lateinit var status: TextView
    private lateinit var bluetooth: TextView
    private lateinit var centralStatus: TextView
    private lateinit var yourIdRow: View
    private lateinit var yourIdText: TextView
    private lateinit var publicKeyText: TextView
    private lateinit var mailboxRow: View
    private lateinit var mailboxText: TextView
    private lateinit var feedsRow: View
    private lateinit var feedsText: TextView
    private lateinit var secureSessionsRow: View
    private lateinit var secureSessionsText: TextView
    private lateinit var log: TextView
    /** The names the owner gave, by node ID, for the log; read again each time the page comes back. */
    private var names: Map<String, String> = emptyMap()
    private var lastStatus: JSONObject? = null
    private var logAt = 0L
    private var askingLog = false
    private var generation = 0
    private val savedDialogs by lazy { SavedMessageDialogs(this) }
    private val feedDialogs by lazy { FeedDialogs(this) { cards.scan(ScannerActivity.KIND_FEED) } }
    private val mailboxDialogs by lazy { MailboxDialogs(this) { cards.scan(ScannerActivity.KIND_MAILBOX_INVITE) } }
    private val secureSessionDialogs by lazy { SecureSessionDialogs(this) }
    private val cards = CardScan(this)
    private val poll = object : Runnable {
        override fun run() { render(); handler.postDelayed(this, POLL_MS) }
    }

    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        if (BuildConfig.DEBUG) window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        NodeController.initialize(this)
        look = Look(this)

        val hPad = look.px(16f)
        val column = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(hPad, look.px(12f), hPad, look.px(28f))
        }
        setScreen(LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(look.ground)
            addView(header(look), LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
            addView(ScrollView(this@SettingsActivity).apply {
                setBackgroundColor(look.ground)
                addView(column, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
            }, LinearLayout.LayoutParams(MATCH_PARENT, 0, 1f))
        })

        // 1. Compact live status card.
        val statusCard = card().apply {
            setPadding(look.px(16f), look.px(14f), look.px(16f), look.px(14f))
        }
        status = look.label(14.5f, look.ink).apply {
            id = R.id.network_status
            minLines = 4
            setLineSpacing(look.dp(2f), 1f)
        }
        bluetooth = look.label(14f, look.soft).apply {
            id = R.id.bluetooth_status
            setPadding(0, look.px(8f), 0, 0)
            setLineSpacing(look.dp(2f), 1f)
        }
        centralStatus = look.label(13.5f, look.wait).apply {
            id = R.id.central_status
            setPadding(0, look.px(6f), 0, 0)
            visibility = View.GONE
        }
        statusCard.addView(status, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        statusCard.addView(bluetooth, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        statusCard.addView(centralStatus, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        column.addView(statusCard, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))

        // 2. Tools & identity grouped card.
        val toolsCard = card()

        // Your ID (tap to copy full Node ID).
        val idRow = actionRow(
            viewId = R.id.settings_your_id,
            titleText = texts.text(SettingsMsg.YOUR_ID),
            showChevron = false,
            onClick = { copyId() },
        )
        yourIdRow = idRow.container
        yourIdText = idRow.subtitle
        toolsCard.addView(idRow.container, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        toolsCard.addView(divider())

        // Public key (tap the row to copy the full 128-hex key; not selectable so TalkBack has one stop).
        val keyContainer = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            minimumHeight = look.px(64f)
            setPadding(look.px(16f), look.px(12f), look.px(16f), look.px(12f))
            background = rowTouch()
            isClickable = true
            isFocusable = true
            contentDescription = "${getString(R.string.settings_public_key)}. ${getString(R.string.settings_public_key_copy)}"
            setOnClickListener { copyPublicKey() }
            addView(look.label(16.5f, look.ink, look.semibold).apply {
                text = getString(R.string.settings_public_key)
            })
            publicKeyText = look.label(12f, look.soft).apply {
                id = R.id.public_identity
                typeface = Typeface.MONOSPACE
                setPadding(0, look.px(4f), 0, 0)
                setLineSpacing(look.dp(2f), 1f)
            }
            addView(publicKeyText, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
            addView(look.label(13f, look.live, look.medium).apply {
                text = getString(R.string.settings_public_key_copy)
                setPadding(0, look.px(4f), 0, 0)
            })
        }
        toolsCard.addView(keyContainer, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        toolsCard.addView(divider())

        // Mailbox (moved from Settings — sole home).
        val mailboxViews = actionRow(
            viewId = R.id.mailbox,
            titleText = texts.text(SettingsMsg.MAILBOX),
            showChevron = true,
            onClick = { safely { mailboxDialogs.show() } },
        )
        mailboxRow = mailboxViews.container
        mailboxText = mailboxViews.subtitle
        toolsCard.addView(mailboxRow, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        toolsCard.addView(divider())

        // Feeds (moved from Settings — sole home).
        val feedsViews = actionRow(
            viewId = R.id.feeds,
            titleText = texts.text(SettingsMsg.FEEDS),
            showChevron = true,
            onClick = { safely { feedDialogs.showFeeds() } },
        )
        feedsRow = feedsViews.container
        feedsText = feedsViews.subtitle
        toolsCard.addView(feedsRow, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        toolsCard.addView(divider())

        // Secure sessions.
        val sessionsViews = actionRow(
            viewId = R.id.secure_sessions,
            titleText = getString(R.string.settings_secure_sessions),
            showChevron = true,
            onClick = { safely { secureSessionDialogs.show() } },
        )
        secureSessionsRow = sessionsViews.container
        secureSessionsText = sessionsViews.subtitle
        toolsCard.addView(secureSessionsRow, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        toolsCard.addView(divider())

        // Saved outgoing & Saved incoming inspectors.
        val outgoingRow = actionRow(
            viewId = R.id.saved_outgoing,
            titleText = getString(R.string.settings_saved_outgoing),
            showChevron = true,
            onClick = { safely { savedDialogs.showOutbox() } },
        )
        toolsCard.addView(outgoingRow.container, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        toolsCard.addView(divider())

        val incomingRow = actionRow(
            viewId = R.id.saved_incoming,
            titleText = getString(R.string.settings_saved_incoming),
            showChevron = true,
            onClick = { safely { savedDialogs.showInbox() } },
        )
        toolsCard.addView(incomingRow.container, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        toolsCard.addView(divider())

        // Fixed routes & raw settings.
        val rawRow = actionRow(
            viewId = R.id.connection_settings,
            titleText = getString(R.string.settings_connection_settings),
            subtitleText = getString(R.string.settings_connection_settings_text),
            showChevron = true,
            onClick = { safely { showConnectionSettings() } },
        )
        toolsCard.addView(rawRow.container, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))

        column.addView(toolsCard, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply {
            topMargin = look.px(16f)
        })

        // 3. Log of the network.
        column.addView(sectionCaption(getString(R.string.settings_log_title)).apply {
            setPadding(look.px(4f), look.px(20f), look.px(4f), look.px(8f))
        })
        val logCard = card().apply {
            setPadding(look.px(14f), look.px(12f), look.px(14f), look.px(12f))
        }
        log = look.label(13.5f, look.ink, look.text).apply {
            id = R.id.raw_log
            fontFeatureSettings = "tnum"
            setTextIsSelectable(true)
            setLineSpacing(look.dp(2.5f), 1f)
            text = getString(R.string.settings_log_off)
        }
        logCard.addView(log, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        column.addView(logCard, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
    }

    private class RowViews(val container: LinearLayout, val subtitle: TextView)

    private fun sectionCaption(label: String): TextView = look.label(13.5f, look.soft, look.semibold).apply {
        text = label
        setPadding(look.px(4f), look.px(4f), look.px(4f), look.px(8f))
        look.heading(this)
    }

    private fun card(): LinearLayout = LinearLayout(this).apply {
        orientation = LinearLayout.VERTICAL
        background = GradientDrawable().apply {
            cornerRadius = look.dp(14f)
            setColor(look.bar)
            setStroke(1.coerceAtLeast(look.px(1f)), look.line)
        }
        clipToOutline = true
    }

    private fun divider(): View = View(this).apply {
        setBackgroundColor(look.line)
        importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
        layoutParams = LinearLayout.LayoutParams(MATCH_PARENT, 1.coerceAtLeast(look.px(1f)))
    }

    private fun rowTouch() =
        RippleDrawable(ColorStateList.valueOf((look.ink and 0x00FFFFFF) or 0x22000000), null, ColorDrawable(0xFFFFFFFF.toInt()))

    private fun actionRow(
        viewId: Int,
        titleText: String,
        subtitleText: String? = null,
        showChevron: Boolean,
        onClick: () -> Unit,
    ): RowViews {
        val subtitle = look.label(14.5f, look.soft).apply {
            setPadding(0, look.px(2f), 0, 0)
            if (subtitleText == null) {
                visibility = View.GONE
            } else {
                text = subtitleText
                visibility = View.VISIBLE
            }
        }
        val row = object : LinearLayout(this) {
            override fun onInitializeAccessibilityNodeInfo(info: AccessibilityNodeInfo) {
                super.onInitializeAccessibilityNodeInfo(info)
                info.className = "android.widget.Button"
            }
        }.apply {
            id = viewId
            gravity = Gravity.CENTER_VERTICAL
            minimumHeight = look.px(if (subtitleText == null) 56f else 64f)
            setPadding(look.px(16f), look.px(10f), look.px(14f), look.px(10f))
            background = rowTouch()
            isClickable = true
            isFocusable = true
            setOnClickListener { onClick() }
            val textColumn = LinearLayout(this@SettingsActivity).apply {
                orientation = LinearLayout.VERTICAL
                addView(look.label(16.5f, look.ink, look.semibold).apply { text = titleText })
                addView(subtitle)
            }
            addView(textColumn, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f).apply { marginEnd = look.px(12f) })
            if (showChevron) {
                addView(ImageView(this@SettingsActivity).apply {
                    setImageResource(R.drawable.ic_settings_chevron)
                    imageTintList = ColorStateList.valueOf(look.soft)
                    importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
                }, LinearLayout.LayoutParams(look.px(20f), look.px(20f)))
            }
            if (subtitleText != null) {
                contentDescription = texts.text(SettingsMsg.ROW_SPOKEN, titleText, subtitleText)
            } else {
                contentDescription = titleText
            }
        }
        return RowViews(row, subtitle)
    }

    private fun safely(action: () -> Unit) {
        try {
            action()
        } catch (_: RejectedExecutionException) {
            Toast.makeText(this, R.string.settings_busy, Toast.LENGTH_SHORT).show()
        }
    }

    private fun copyId() {
        val id = NodeController.publicIdentity.optString("id")
        if (id.isEmpty()) return
        getSystemService(ClipboardManager::class.java).setPrimaryClip(
            ClipData.newPlainText(getString(R.string.settings_id_clip), id)
        )
        if (Build.VERSION.SDK_INT < 33) {
            Toast.makeText(this, R.string.settings_id_copied, Toast.LENGTH_SHORT).show()
        }
    }

    private fun copyPublicKey() {
        val key = NodeController.publicIdentity.optString("public_key")
        if (key.isEmpty()) return
        getSystemService(ClipboardManager::class.java).setPrimaryClip(
            ClipData.newPlainText(getString(R.string.settings_public_key_clip), key)
        )
        if (Build.VERSION.SDK_INT < 33) {
            Toast.makeText(this, R.string.settings_public_key_copied, Toast.LENGTH_SHORT).show()
        }
    }

    /**
     * The settings JSON plus the catch-up relays. The relay field is the only editor of `feeds.sync_from`:
     * the JSON shown has that key removed and Apply writes the field's relays back into it.
     */
    private fun showConnectionSettings() {
        val saved = JSONObject(NodeController.settings())
        val column = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        fun label(value: String, size: Float = 14f) = TextView(this).apply {
            text = value; textSize = size; setPadding(0, 12, 0, 4); column.addView(this)
        }
        label("Catch-up relays", 16f).setTypeface(null, Typeface.BOLD)
        val relays = EditText(this).apply {
            id = R.id.catchup_relays; setText(CatchupRelays.format(CatchupRelays.relaysIn(saved)))
            hint = "192.168.0.5:47001, one per line"; minLines = 2; textSize = 12f; typeface = Typeface.MONOSPACE
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_MULTI_LINE or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
            column.addView(this)
        }
        label("Relays you choose here will learn which feeds you follow.").id = R.id.catchup_relays_help
        val problem = label("").apply {
            id = R.id.catchup_relays_error; visibility = View.GONE; setTextColor(getColor(R.color.pw_wait))
        }
        label("Settings (JSON)")
        val input = EditText(this).apply {
            id = R.id.settings_json; setText(CatchupRelays.withRelays(saved, emptyList()).toString())
            minLines = 8; textSize = 12f; typeface = Typeface.MONOSPACE
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_MULTI_LINE; column.addView(this)
        }
        val dialog = AlertDialog.Builder(this).setTitle("Pinned contacts and manual routes")
            .setView(ScrollView(this).apply { setPadding(48, 0, 48, 0); addView(column) })
            .setMessage("Set pinned contacts, routes and a mailbox relay for development.")
            .setNeutralButton("Mailbox key") { _, _ -> showMailboxKey() }
            .setNegativeButton("Cancel", null).setPositiveButton("Apply", null).show()
        // Stay open when a relay line is wrong, so nothing typed is lost.
        dialog.getButton(AlertDialog.BUTTON_POSITIVE).setOnClickListener {
            val parsed = CatchupRelays.parse(relays.text.toString())
            if (parsed is CatchupRelays.Parsed.Invalid) {
                problem.text = parsed.message; problem.visibility = View.VISIBLE
                return@setOnClickListener
            }
            try {
                NodeController.submit("configure", CatchupRelays.withRelays(
                    JSONObject(input.text.toString()), (parsed as CatchupRelays.Parsed.Relays).relays)) { response ->
                    if (!response.optBoolean("ok")) {
                        ifOpen {
                            Toast.makeText(this, response.optString("error").ifEmpty { "Could not save settings" },
                                Toast.LENGTH_LONG).show()
                        }
                    }
                }
            } catch (_: Exception) {
                Toast.makeText(this, "Settings must be valid JSON", Toast.LENGTH_LONG).show()
            }
            dialog.dismiss()
        }
    }

    /** Back to Settings, and the title "Developer & advanced". */
    private fun header(look: Look) = LinearLayout(this).apply {
        gravity = Gravity.CENTER_VERTICAL
        minimumHeight = look.px(60f)
        setPadding(look.px(4f), look.px(4f), look.px(20f), look.px(4f))
        addView(ImageView(this@SettingsActivity).apply {
            id = R.id.raw_settings_back
            setImageResource(R.drawable.ic_settings_back)
            imageTintList = ColorStateList.valueOf(look.ink)
            scaleType = ImageView.ScaleType.CENTER
            contentDescription = getString(R.string.settings_back)
            background = RippleDrawable(ColorStateList.valueOf((look.ink and 0x00FFFFFF) or 0x22000000), null, null)
            isClickable = true
            isFocusable = true
            setOnClickListener { finish() }
        }, LinearLayout.LayoutParams(look.px(48f), look.px(48f)))
        addView(look.label(23f, look.ink, look.bold).apply {
            id = R.id.raw_settings_title
            setText(R.string.settings_raw)
            look.heading(this)
        }, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f).apply { marginStart = look.px(4f) })
    }

    private fun showMailboxKey() {
        NodeController.submit("mailbox_identity") { response ->
            ifOpen {
                if (!response.optBoolean("ok")) {
                    Toast.makeText(this, response.optString("error").ifEmpty { "Could not get the mailbox public key" },
                        Toast.LENGTH_LONG).show()
                    return@ifOpen
                }
                val key = response.getJSONObject("result").getString("public_key")
                AlertDialog.Builder(this).setTitle("Mailbox public key")
                    .setMessage("Give this key to the mailbox relay operator.\n\n$key")
                    .setNegativeButton("Close", null)
                    .setPositiveButton("Copy key") { _, _ ->
                        getSystemService(ClipboardManager::class.java).setPrimaryClip(
                            ClipData.newPlainText("Pathweft mailbox public key", key))
                    }.show()
            }
        }
    }

    private fun wifiAddress(): String = try {
        NetworkInterface.getNetworkInterfaces().toList().filter { it.name == "wlan0" }
            .flatMap { it.inetAddresses.toList() }.filterIsInstance<Inet4Address>().firstOrNull()?.hostAddress ?: "not connected"
    } catch (_: Exception) { "unavailable" }

    private fun render() {
        NodeController.poll()
        val running = NodeController.running || PathweftService.active
        val snapshot = NodeController.snapshot
        val live = snapshot.takeIf { NodeController.running && it.optBoolean("running") }
        lastStatus = if (running) live ?: lastStatus else null
        val savedSettings = try { JSONObject(NodeController.settings()) } catch (_: Exception) { JSONObject() }

        // Status card.
        val listener = snapshot.optString("listen", "")
        val found = snapshot.optJSONObject("discovery")?.takeIf { it.optBoolean("enabled") }
            ?.let { "\nRoutes found automatically: ${it.optInt("routes")}" } ?: ""
        val modeTag = if (snapshot.optBoolean("protected_links", false)) "Protected · " else ""
        status.show(
            if (NodeController.running) {
                "Running · ${modeTag}Wi-Fi ${wifiAddress()}\nTCP $listener\nForwarded packets: ${snapshot.optInt("forwarded")} · Received: ${snapshot.optInt("delivered_texts")}$found"
            } else {
                "Network stopped · Wi-Fi ${wifiAddress()}"
            }
        )
        val ble = snapshot.optJSONObject("bluetooth") ?: JSONObject()
        val links = ble.optJSONArray("links") ?: JSONArray()
        val blePrefix = if (ble.optBoolean("protected", false)) "Bluetooth (protected)" else "Bluetooth"
        bluetooth.show(
            ble.optString("error").takeIf { it != "null" && it.isNotEmpty() }
                ?: if (ble.optBoolean("listening")) {
                    "$blePrefix ${if (ble.optBoolean("advertising")) "listening" else "starting"} · ${links.length()} links\n" +
                        (0 until links.length()).joinToString("\n") { links.getJSONObject(it).optString("local", "Connecting…") }
                } else {
                    "Bluetooth stopped"
                }
        )
        val centralOff = when {
            !BlePermissions.centralSupported(Build.VERSION.SDK_INT) ->
                "Dialling other devices is off: it needs Android 12 or later."
            !NodeController.centralEnabled() ->
                "Dialling other devices is off in this build."
            checkSelfPermission(BlePermissions.SCAN) != PackageManager.PERMISSION_GRANTED ->
                "Dialling other devices is off: allow Nearby devices for Bluetooth to use it."
            else -> ""
        }
        centralStatus.show(centralOff)
        centralStatus.visibility = if (centralOff.isEmpty()) View.GONE else View.VISIBLE

        // Your ID & Public key.
        val ownId = NodeController.publicIdentity.optString("id")
        val idInfo = DeveloperSettingsModel.yourId(ownId, texts)
        yourIdText.showLine(idInfo.text)
        yourIdRow.contentDescription = idInfo.spoken
        val pubKey = NodeController.publicIdentity.optString("public_key")
        publicKeyText.show(pubKey.ifEmpty { texts.text(SettingsMsg.YOUR_ID_UNKNOWN) })

        // Mailbox & Feeds (using the shared formatters extracted from SettingsModel).
        val mailboxSummary = DeveloperSettingsModel.mailboxSummary(running, savedSettings, lastStatus, texts)
        mailboxText.showLine(mailboxSummary)
        mailboxRow.contentDescription = if (mailboxSummary.isEmpty()) texts.text(SettingsMsg.MAILBOX)
            else texts.text(SettingsMsg.ROW_SPOKEN, texts.text(SettingsMsg.MAILBOX), mailboxSummary)

        val feedsSummary = DeveloperSettingsModel.feedsSummary(running, lastStatus, texts)
        feedsText.showLine(feedsSummary)
        feedsRow.contentDescription = if (feedsSummary.isEmpty()) texts.text(SettingsMsg.FEEDS)
            else texts.text(SettingsMsg.ROW_SPOKEN, texts.text(SettingsMsg.FEEDS), feedsSummary)

        // Secure sessions.
        val sessions = NodeController.sessions
        val notices = NodeController.restartState.notices
        val sessionSummary = if (!running) texts.text(SettingsMsg.WHEN_ON)
            else SecureSessions.summary(sessions, notices.size) ?: texts.text(SettingsMsg.NONE)
        secureSessionsText.showLine(sessionSummary)
        secureSessionsRow.contentDescription = texts.text(SettingsMsg.ROW_SPOKEN, getString(R.string.settings_secure_sessions), sessionSummary)

        showLog()
    }

    /**
     * The node's whole short log. It is asked without `watching`, so nobody is looked for because this page is open.
     * The first page of the answer has all of it: the pages are of people.
     */
    private fun showLog() {
        if (!NodeController.running) { log.show(getString(R.string.settings_log_off)); return }
        val now = SystemClock.elapsedRealtime()
        if (askingLog || now - logAt < LOG_MS) return
        askingLog = true
        logAt = now
        val seq = generation
        NodeController.ask("network") { reply ->
            runOnUiThread {
                if (seq != generation) return@runOnUiThread
                askingLog = false
                val answer = reply.optJSONObject("result")?.takeIf { reply.optBoolean("ok") } ?: return@runOnUiThread
                val lines = RawLog.lines(
                    answer,
                    names,
                    NetworkTimes(
                        java.time.ZoneId.systemDefault(),
                        java.util.Locale.getDefault(),
                        android.text.format.DateFormat.is24HourFormat(this),
                    ),
                    System.currentTimeMillis(),
                    ResourceTexts(resources),
                    ResourceSettingsTexts(resources),
                )
                log.show(if (lines.isEmpty()) getString(R.string.settings_log_empty) else lines.joinToString("\n") { it.time + "  " + it.text })
            }
        }
    }

    /** Polling runs every 500 ms; only touch views whose text changed, so selections and UI inspection are not disrupted. */
    private fun TextView.show(value: String) {
        if (text.toString() != value) text = value
    }

    /** Keeps row height stable while waiting for an unread status value. */
    private fun TextView.showLine(value: String) {
        val shown = value.ifEmpty { " " }
        if (text.toString() != shown) text = shown
        visibility = View.VISIBLE
    }

    @Deprecated("Plain Activity result API; this app has no AndroidX dependency.")
    override fun onActivityResult(code: Int, resultCode: Int, data: Intent?) {
        @Suppress("DEPRECATION") super.onActivityResult(code, resultCode, data)
        cards.onActivityResult(code, resultCode, data) { kind, card ->
            when (kind) {
                ScannerActivity.KIND_FEED -> feedDialogs.followScanned(card)
                ScannerActivity.KIND_MAILBOX_INVITE -> mailboxDialogs.handleScanned(card)
            }
        }
    }

    override fun onRequestPermissionsResult(code: Int, permissions: Array<out String>, results: IntArray) {
        super.onRequestPermissionsResult(code, permissions, results)
        cards.onPermissionResult(code, results)
    }

    /** Grows whenever the page comes to the front or leaves it; a pending read is dropped and can never stay stuck. */
    private fun invalidateReads() {
        generation++
        askingLog = false
    }

    override fun onResume() {
        super.onResume()
        // The identity file can change while the app is closed; look again every time the screen returns.
        if (!NodeController.running) try { NodeController.submit("identity") }
            catch (_: RejectedExecutionException) { }
        // E-54: what the owner wanted and is not running (a refused or failed start) comes back when the app opens.
        if (!PathweftService.active && NodeController.networkWanted(this) && Terms.agreed(this)) {
            try { startForegroundService(Intent(this, PathweftService::class.java)) } catch (_: Exception) { }
        }
        invalidateReads()
        logAt = 0
        try {
            GroupsScreen.loadPinned(this) { pinned ->
                runOnUiThread { if (pinned != null) { names = pinned.names; logAt = 0 } }
            }
        } catch (_: RejectedExecutionException) { }
        handler.post(poll)
    }

    override fun onPause() {
        invalidateReads()
        handler.removeCallbacks(poll)
        super.onPause()
    }

    private companion object {
        const val POLL_MS = 500L
        /** The log is asked for this often while the page is in front. */
        const val LOG_MS = 2_000L
    }
}
