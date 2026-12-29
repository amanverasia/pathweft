package org.estudely.pathweft

import android.app.Activity
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build

/** This phone's Nearby choices: the rules agreed (version 1), and the quiet notice, off by default. */
internal object NearbyPrefs {
    const val RULES_VERSION = 1
    private const val NOTIFICATION_MS = 10L * 60 * 1000

    private fun prefs(context: Context) = context.getSharedPreferences("nearby", 0)

    fun rulesAgreed(context: Context): Boolean = prefs(context).getInt("rules", 0) >= RULES_VERSION

    fun agreeRules(context: Context) {
        prefs(context).edit().putInt("rules", RULES_VERSION).apply()
    }

    fun notificationsOn(context: Context): Boolean = prefs(context).getBoolean("notifications", false)

    /** The Nearby switch itself: on by default (D-122). It goes into the node's start settings. */
    fun nearbyOn(context: Context): Boolean = prefs(context).getBoolean("on", true)

    /** Off also forgets a block that waits for the mail step of a report: it names somebody. */
    fun setNearbyOn(context: Context, on: Boolean) {
        prefs(context).edit().putBoolean("on", on).apply()
        if (!on) takePendingBlock(context)
    }

    /** How long a stashed block stays offerable: the next return from the mail step, not days later. */
    const val PENDING_BLOCK_MS = 10 * 60_000L

    /** Whether a stashed block from [stashedAtMs] may still be offered at [nowMs]. Pure, for the tests. */
    fun pendingBlockOfferable(stashedAtMs: Long, nowMs: Long): Boolean =
        stashedAtMs > 0 && nowMs - stashedAtMs in 0..PENDING_BLOCK_MS

    /** A block offered after the mail step of a report, kept across screen recreation until shown once. */
    fun stashPendingBlock(context: Context, author: String, name: String, signs: String) {
        prefs(context).edit().putString("pending_block_author", author)
            .putString("pending_block_name", name).putString("pending_block_signs", signs)
            .putLong("pending_block_at", System.currentTimeMillis()).apply()
    }

    /** The stashed block (author, name, signs), cleared as it is taken; an expired one is dropped. */
    fun takePendingBlock(context: Context): Triple<String, String, String>? {
        val author = prefs(context).getString("pending_block_author", null) ?: return null
        val fresh = pendingBlockOfferable(prefs(context).getLong("pending_block_at", 0),
            System.currentTimeMillis())
        val taken = if (fresh) Triple(author, prefs(context).getString("pending_block_name", "").orEmpty(),
            prefs(context).getString("pending_block_signs", "").orEmpty()) else null
        prefs(context).edit().remove("pending_block_author").remove("pending_block_name")
            .remove("pending_block_signs").remove("pending_block_at").apply()
        return taken
    }

    /** Whether the running node has answered `nearby_status` successfully at least once. */
    fun nodeAnswered(context: Context): Boolean = prefs(context).getBoolean("node_answered", false)

    fun setNodeAnswered(context: Context, answered: Boolean) {
        prefs(context).edit().putBoolean("node_answered", answered).apply()
    }

    /** Contact labels for the look-alike warning; tests may put made-up labels here. */
    @Volatile var contactNamesOverride: List<String>? = null

    fun setNotifications(context: Context, on: Boolean) {
        prefs(context).edit().putBoolean("notifications", on).apply()
        if (!on) NearbyNotify.clear(context)
    }

    /** The last time the quiet notice was actually posted; the notice itself is at most every 10 minutes. */
    fun lastNotifiedMs(context: Context): Long = prefs(context).getLong("last_notified", 0)

    fun noteNotified(context: Context, nowMs: Long) {
        prefs(context).edit().putLong("last_notified", nowMs).apply()
    }

    /**
     * Whether a quiet notice may go up now: the choice is on, there is something unread, and 10 minutes
     * have passed since the last one. Pure given [lastMs], so the JVM tests cover the rule.
     */
    fun mayNotify(on: Boolean, unread: Int, lastMs: Long, nowMs: Long): Boolean =
        on && unread > 0 && (lastMs <= 0L || nowMs - lastMs < 0 || nowMs - lastMs >= NOTIFICATION_MS)
}

/**
 * The silent Nearby notice, when the owner turned it on: one notice that updates itself, at most every
 * 10 minutes, with no name and no message text in it (section F). Opening it goes to the channel.
 */
internal object NearbyNotify {
    private const val ID = 9
    const val CHANNEL = "nearby_messages"

    /**
     * The notice comes later, from the service, with its permission request. Until then the switch is
     * hidden in Nearby settings and this code stays unused behind this one constant.
     */
    const val ENABLED = false

    fun maybePost(context: Context, unread: Int, nowMs: Long = System.currentTimeMillis()) {
        if (!ENABLED) return
        if (!NearbyPrefs.mayNotify(NearbyPrefs.notificationsOn(context), unread,
                NearbyPrefs.lastNotifiedMs(context), nowMs)) return
        if (Build.VERSION.SDK_INT >= 33 &&
            context.checkSelfPermission(android.Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED) return
        val manager = context.getSystemService(NotificationManager::class.java) ?: return
        if (!manager.areNotificationsEnabled()) return
        manager.createNotificationChannel(
            NotificationChannel(CHANNEL, context.getString(R.string.nearby_notification_channel),
                NotificationManager.IMPORTANCE_LOW))
        val open = PendingIntent.getActivity(
            context, ID, Intent(context, NearbyActivity::class.java),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
        val notice = Notification.Builder(context, CHANNEL)
            .setSmallIcon(R.drawable.ic_pathweft)
            .setContentTitle(context.getString(R.string.nearby_notification_title))
            .setVisibility(Notification.VISIBILITY_SECRET)
            .setContentIntent(open)
            .setAutoCancel(true)
            .setOnlyAlertOnce(true)
            .build()
        try {
            manager.notify(ID, notice)
            NearbyPrefs.noteNotified(context, nowMs)
        } catch (_: SecurityException) { /* Permission changed. */ }
    }

    fun clear(context: Context) {
        context.getSystemService(NotificationManager::class.java)?.cancel(ID)
    }
}

/**
 * The two Nearby start-settings fields the app adds to every node start (like `check_device`):
 * the switch and this phone's UTC offset in seconds. The offset goes in whether or not the
 * delivery check runs; [sendNow] hands a later time-zone change to the running node.
 */
internal object NearbyStart {
    fun fields(on: Boolean, utcOffsetSecs: Int): org.json.JSONObject =
        org.json.JSONObject().put("nearby", on).put("utc_offset_secs", utcOffsetSecs)

    fun fields(context: Context): org.json.JSONObject =
        fields(NearbyPrefs.nearbyOn(context), offsetSecsNow())

    fun offsetSecsNow(): Int =
        java.util.TimeZone.getDefault().getOffset(System.currentTimeMillis()) / 1000

    @Volatile private var lastSent: Int? = null

    /** Whether [nowSecs] differs from what was last handed over. Pure, for the tests. */
    fun offsetChanged(sentSecs: Int?, nowSecs: Int): Boolean = sentSecs != nowSecs

    /**
     * Hand the offset to the running node when it changed (a time zone change, or daylight
     * saving, which has no broadcast). An older node may not know the command. Ignored then.
     */
    fun sendNow() {
        val now = offsetSecsNow()
        // A node that is not running gets the offset with its start settings.
        if (!NodeController.running || !offsetChanged(lastSent, now)) return
        lastSent = now
        NodeController.ask("nearby_set_utc_offset",
            org.json.JSONObject().put("utc_offset_secs", now)) { reply ->
            // A busy worker is tried again on the next tick; an unknown command (older node) is not.
            if (reply.optString("error") == GroupChat.BUSY) lastSent = null
        }
    }
}

/**
 * What became of the last Nearby send, kept in memory across a screen recreation: the new
 * instance reads it to know whether the restored draft was sent (clear it) or failed (keep it).
 */
internal object NearbySendOutcome {
    enum class State { PENDING, SENT, FAILED, UNKNOWN }

    private var text: String? = null
    private var state = State.UNKNOWN

    /** Before the send: an earlier send of the same words must not answer for this one. */
    @Synchronized fun begin(sentText: String) {
        text = sentText; state = State.PENDING
    }

    @Synchronized fun record(sentText: String, success: Boolean) {
        text = sentText; state = if (success) State.SENT else State.FAILED
    }

    /** UNKNOWN: nothing is known, as after the app's process ended. */
    @Synchronized fun forText(sentText: String): State = if (text == sentText) state else State.UNKNOWN

    @Synchronized fun forget() {
        text = null; state = State.UNKNOWN
    }
}

/**
 * Where a report goes. The main agent connects the in-app report here later; until then the one
 * function opens the existing mail report with exactly what `nearby_report_text` returned.
 * [submit] returns false when nothing was handed over (no mail app), so the sheet can say so.
 * By mail, [mailStarted] runs only once the mail app really opens; Cancel never runs it.
 */
internal object NearbyReports {
    /** Set by the app once the in-app report exists; tests set it to see the hand-over without mail. */
    @Volatile var connector: ((NearbyReport, String, Boolean) -> Boolean)? = null
    /** Tests set false: the test package brings a mail app of its own. */
    @Volatile var mailAppOverride: Boolean? = null

    private fun about(report: NearbyReport) =
        listOf(report.name.ifEmpty { "Someone" }, report.signs).joinToString(" ").trim()

    /** "Report and block" without a mail app: say that nothing was sent, with the report to take along. */
    fun notSent(activity: Activity, report: NearbyReport, extra: String, timeText: String) =
        TermsDialogs(activity).noMail(about(report), report.toMailText(extra, timeText), nearby = true)

    fun submit(activity: Activity, report: NearbyReport, extra: String, blockAfter: Boolean, timeText: String,
               mailStarted: () -> Unit = {}): Boolean {
        connector?.let { return it(report, extra, blockAfter) }
        // No mail app: before a block, say so to the caller, which offers the block at once. A report on
        // its own goes on to the mail step, which then shows the address to write to.
        val mail = Intent(Intent.ACTION_SENDTO, android.net.Uri.parse("mailto:" + Terms.CONTACT))
        if (blockAfter && !(mailAppOverride ?: activity.packageManager.queryIntentActivities(mail, 0).isNotEmpty()))
            return false
        // The existing mail report (TermsDialogs): the reported name and signs, and the report's own text.
        TermsDialogs(activity).report(about(report), report.toMailText(extra, timeText),
            nearby = true, started = mailStarted)
        return true
    }
}
