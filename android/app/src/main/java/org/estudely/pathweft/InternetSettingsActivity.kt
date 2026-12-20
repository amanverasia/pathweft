package org.estudely.pathweft

import android.app.Activity
import android.app.AlertDialog
import android.content.Intent
import android.os.Bundle
import android.text.format.DateUtils
import android.view.View
import android.widget.*
import org.json.JSONObject

internal fun Activity.internetLabel(model: InternetModel): String {
    model.label?.let { return getString(INTERNET_STRINGS.getValue(it)) }
    val count = model.relays.count { it.optBoolean("in_use") }
    return resources.getQuantityString(R.plurals.internet_on, count, count)
}

internal fun relative(seconds: Long) = DateUtils.getRelativeTimeSpanString(seconds * 1000L,
    System.currentTimeMillis(), DateUtils.MINUTE_IN_MILLIS)

internal fun Activity.notice(id: Int) = Toast.makeText(this, id, Toast.LENGTH_LONG).show()

internal fun Activity.internetCall(command: String, payload: JSONObject = JSONObject(), failed: () -> Unit = {},
    done: (JSONObject) -> Unit) {
    NodeController.internetAsk(command, payload) { reply ->
        ifOpen {
            if (reply.optBoolean("ok")) done(reply.getJSONObject("result"))
            else {
                failed()
                notice(internetError(reply.optString("error")))
            }
        }
    }
}

internal abstract class InternetPage : Activity() {
    lateinit var column: LinearLayout
    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        NodeController.initialize(this)
        column = GroupsScreen.column(this, View.NO_ID)
    }
    fun title(id: Int) {
        setTitle(id)
        column.addView(GroupsScreen.heading(this, id, top = 0))
    }
    fun note(value: CharSequence) = GroupsScreen.note(this, value).also {
        it.accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
        column.addView(it)
    }
    fun button(id: Int, action: () -> Unit) = GroupsScreen.button(this, getString(id), onClick = action)
        .also { column.addView(it) }
}

internal class InternetSettingsActivity : InternetPage() {
    private val refreshTimes = mutableListOf<() -> Unit>()
    private var last = ""
    private var active = false
    private var reading = false
    // The next poll is scheduled when the last one returns, so a slow worker
    // cannot fill the shared queue with status reads.
    private val tick = Runnable { if (active) read() }
    override fun onResume() {
        super.onResume()
        active = true
        refresh()
    }
    private fun refresh() { if (!reading) read() }
    override fun onPause() {
        active = false
        column.removeCallbacks(tick)
        super.onPause()
    }
    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (hasFocus) InviteClipboard.expire(this)
    }

    private fun read() {
        InviteClipboard.expire(this)
        reading = true
        column.removeCallbacks(tick)
        NodeController.internetAsk("internet_status") { reply ->
            ifOpen {
                reading = false
                if (active) column.postDelayed(tick, 2000)
                val result = reply.optJSONObject("result")
                if (!reply.optBoolean("ok") || result == null) {
                    val error = internetError(reply.optString("error"))
                    if (last != "error:$error") {
                        last = "error:$error"
                        refreshTimes.clear()
                        column.removeAllViews()
                        title(R.string.settings_internet)
                        note(getString(error))
                    }
                    return@ifOpen
                }
                // Ignore unrelated chat traffic so it cannot reset TalkBack focus.
                val visible = JSONObject(result.toString()).apply {
                    remove("messages")
                    remove("contacts")
                }.toString()
                if (visible != last) {
                    last = visible
                    render(InternetModel(result))
                } else refreshTimes.forEach { it() }
            }
        }
    }

    private fun render(model: InternetModel) {
        val data = model.data
        refreshTimes.clear()
        column.removeAllViews()
        title(R.string.settings_internet)
        val prefs = getSharedPreferences("internet", MODE_PRIVATE)
        fun change(command: String, body: JSONObject) = internetChange(command, body, ::refresh)
        fun configure(key: String, value: Boolean) = change("internet_configure", JSONObject().put(key, value))
        fun explain() = explainInternet(model.enabled, ::refresh)
        fun toggle(key: String, label: Int, help: Int) {
            val on = data.optBoolean(key)
            column.addView(Switch(this).apply {
                text = getString(label)
                contentDescription = listOf(text, getString(help)).joinToString(", ")
                isChecked = on
                minimumHeight = (48 * resources.displayMetrics.density).toInt()
                setOnClickListener {
                    isChecked = on
                    if (key == "enabled" && !on && !prefs.getBoolean("explained", false)) explain()
                    else configure(key, !on)
                }
            })
            note(getString(help)).importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
        }
        toggle("enabled", R.string.internet_enabled, R.string.internet_enable_help)
        note(internetLabel(model))
        if (model.enabled) {
            note(getString(R.string.add_person_settings_hint))
            button(R.string.network_add_person) { startActivity(Intent(this, AddPersonActivity::class.java)) }
        }
        if (model.state == "needs_enrollment") {
            note(getString(R.string.internet_missing))
            button(R.string.internet_reset) { reset(true) }
        }
        toggle("mobile_data", R.string.internet_mobile, R.string.internet_mobile_help)
        column.addView(GroupsScreen.heading(this, R.string.internet_relays))
        for (row in model.relays) {
            val custom = row.optString("source") == "custom"
            val host = row.getString("host")
            val url = row.getString("url")
            val tag = getString(if (custom) R.string.internet_custom else R.string.internet_default)
            val verdict = model.verdict(row)
            val retry = model.retryText(row)
            val button = GroupsScreen.button(this, host) {
                val dialog = AlertDialog.Builder(this).setTitle(host).setMessage(url)
                    .setPositiveButton(R.string.internet_check) { _, _ ->
                        internetCall("internet_relay_check", JSONObject().put("url", url)) { refresh() }
                    }.setNegativeButton(android.R.string.cancel, null)
                if (custom) dialog.setNeutralButton(R.string.internet_remove) { _, _ ->
                    change("internet_relay_remove", JSONObject().put("url", url))
                }
                dialog.show()
            }
            fun updateLabel() {
                val result = if (verdict == InternetMsg.OPEN) {
                    val checked = row.optLong("checked_at")
                    val age = when (relayAge(checked, System.currentTimeMillis() / 1000)) {
                        RelayAge.UNKNOWN -> null
                        RelayAge.JUST_NOW -> getString(R.string.internet_just_now)
                        RelayAge.OLDER -> relative(checked)
                    }
                    if (age == null) getString(R.string.internet_passed)
                    else getString(if (retry != null) R.string.internet_last_pass else R.string.internet_open, age)
                } else getString(INTERNET_STRINGS.getValue(verdict))
                val warning = retry?.let { getString(it) }
                val label = listOfNotNull(tag, result, warning).joinToString(" · ")
                val text = "$host\n$label"
                if (button.text.toString() == text) return
                button.text = text
                button.contentDescription = listOfNotNull(host, if (custom) tag else getString(R.string.internet_default_voice),
                    result.replace(" · ", ", "), warning).joinToString(", ")
            }
            updateLabel()
            if (verdict == InternetMsg.OPEN) refreshTimes.add(::updateLabel)
            else button.accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
            column.addView(button)
        }
        toggle("custom_only", R.string.internet_only, R.string.internet_only_help)
        button(R.string.internet_add) {
            val field = EditText(this).apply { setHint(R.string.internet_url) }
            AlertDialog.Builder(this).setTitle(R.string.internet_add).setMessage(R.string.internet_trust).setView(field)
                .setPositiveButton(R.string.internet_add) { _, _ ->
                    change("internet_relay_add", JSONObject().put("url", field.text.toString().trim()))
                }.setNegativeButton(android.R.string.cancel, null).show()
        }
        button(R.string.internet_how) { explain() }
        button(R.string.internet_forget_setup) {
            AlertDialog.Builder(this).setTitle(R.string.internet_forget_title).setMessage(R.string.internet_forget_help)
                .setPositiveButton(R.string.internet_forget) { _, _ -> reset(false) }
                .setNegativeButton(android.R.string.cancel, null).show()
        }.setTextColor(getColor(android.R.color.holo_red_dark))
    }

    private fun reset(enroll: Boolean) {
        internetCall("internet_reset", JSONObject().put("enroll", enroll)) {
            if (!enroll) getSharedPreferences("internet", MODE_PRIVATE).edit().remove("explained").apply()
            refresh()
        }
    }
}
