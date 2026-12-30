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
import org.json.JSONObject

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
        if (!on) {
            takePendingBlock(context)
            NearbyAskNotify.clear(context)
        }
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

    /** Contacts met in Nearby (marked "Safety code not compared yet. You met in Nearby." on PersonActivity). */
    private val metLock = Any()

    fun isMetInNearby(context: Context, publicKey: String?, contactId: String?): Boolean {
        val set = prefs(context).getStringSet("met_in_nearby", null) ?: return false
        return (!publicKey.isNullOrEmpty() && publicKey in set) ||
            (!contactId.isNullOrEmpty() && contactId in set)
    }

    @android.annotation.SuppressLint("ApplySharedPref")
    fun markMetInNearby(context: Context, publicKey: String, contactId: String): Boolean = synchronized(metLock) {
        val next = HashSet(prefs(context).getStringSet("met_in_nearby", emptySet()).orEmpty())
        if (publicKey.isNotEmpty()) next += publicKey
        if (contactId.isNotEmpty()) next += contactId
        prefs(context).edit().putStringSet("met_in_nearby", next).commit()
    }

    @android.annotation.SuppressLint("ApplySharedPref")
    fun clearMetInNearby(context: Context, publicKey: String?, contactId: String?): Boolean = synchronized(metLock) {
        val current = prefs(context).getStringSet("met_in_nearby", null) ?: return true
        val next = HashSet(current)
        var changed = false
        if (!publicKey.isNullOrEmpty()) changed = next.remove(publicKey) || changed
        if (!contactId.isNullOrEmpty()) changed = next.remove(contactId) || changed
        if (!changed) true else prefs(context).edit().putStringSet("met_in_nearby", next).commit()
    }

    /** Incoming ask ids where the owner tapped "Yes, chat", so expiry shows "… did not finish." */
    private val askSetLock = Any()

    fun yesSentIds(context: Context): Set<String> =
        prefs(context).getStringSet("ask_yes_sent", emptySet()).orEmpty().toSet()

    fun noteYesSent(context: Context, id: String) = synchronized(askSetLock) {
        if (id.isEmpty()) return
        val next = HashSet(prefs(context).getStringSet("ask_yes_sent", emptySet()).orEmpty())
        if (next.add(id)) prefs(context).edit().putStringSet("ask_yes_sent", next).apply()
    }

    fun pruneYesSent(context: Context, activeIds: Set<String>) = synchronized(askSetLock) {
        val current = prefs(context).getStringSet("ask_yes_sent", null) ?: return
        val next = current.filterTo(HashSet()) { it in activeIds }
        if (next.size != current.size) prefs(context).edit().putStringSet("ask_yes_sent", next).apply()
    }

    /** Agreed ask ids whose "You can write to …" sheet was already shown and closed. */
    fun seenAgreedIds(context: Context): Set<String> =
        prefs(context).getStringSet("ask_seen_agreed", emptySet()).orEmpty().toSet()

    fun noteAgreedSeen(context: Context, id: String) = synchronized(askSetLock) {
        if (id.isEmpty()) return
        val next = HashSet(prefs(context).getStringSet("ask_seen_agreed", emptySet()).orEmpty())
        if (next.add(id)) prefs(context).edit().putStringSet("ask_seen_agreed", next).apply()
    }

    data class SavedAskCard(val contact: String, val publicKey: String, val cardName: String?)

    private val askCardLock = Any()

    /** Keep the contact fields of an agreed ask by row id; the node's saved rows no longer carry them. */
    fun rememberAskCard(context: Context, id: String, contact: String, publicKey: String, cardName: String?) {
        if (id.isEmpty() || contact.isEmpty() || publicKey.isEmpty()) return
        synchronized(askCardLock) {
            val all = try { JSONObject(prefs(context).getString("ask_cards", "{}") ?: "{}") } catch (_: Exception) { JSONObject() }
            all.put(id, JSONObject().put("contact", contact).put("public_key", publicKey)
                .put("card_name", cardName.orEmpty()))
            while (all.length() > 64) {
                val oldest = all.keys().next()
                all.remove(oldest)
            }
            prefs(context).edit().putString("ask_cards", all.toString()).apply()
        }
    }

    fun askCard(context: Context, id: String): SavedAskCard? = synchronized(askCardLock) {
        val all = try { JSONObject(prefs(context).getString("ask_cards", "{}") ?: "{}") } catch (_: Exception) { return null }
        val row = all.optJSONObject(id) ?: return null
        val contact = row.optString("contact")
        val publicKey = row.optString("public_key")
        if (contact.isEmpty() || publicKey.isEmpty()) return null
        SavedAskCard(contact, publicKey, row.optString("card_name").takeIf { it.isNotEmpty() })
    }

    fun pruneAskCards(context: Context, activeIds: Set<String>) = synchronized(askCardLock) {
        val all = try { JSONObject(prefs(context).getString("ask_cards", "{}") ?: "{}") } catch (_: Exception) { return }
        var changed = false
        for (id in all.keys().asSequence().toList()) {
            if (id !in activeIds) { all.remove(id); changed = true }
        }
        if (changed) prefs(context).edit().putString("ask_cards", all.toString()).apply()
    }

    /** Fill saved agreed rows' missing contact fields from the card remembered when the app saved them. */
    fun withAskCards(context: Context, rows: List<NearbyAskRow>): List<NearbyAskRow> = rows.map { row ->
        if (row.state == NearbyAskState.AGREED && (row.contact.isNullOrEmpty() || row.publicKey.isNullOrEmpty())) {
            val card = askCard(context, row.id)
            if (card != null) NearbyAskModel.withRememberedCard(row, card.contact, card.publicKey, card.cardName) else row
        } else row
    }

    fun lastAskNotifiedMs(context: Context): Long = prefs(context).getLong("last_ask_notified", 0)

    fun noteAskNotified(context: Context, nowMs: Long) {
        prefs(context).edit().putLong("last_ask_notified", nowMs).apply()
    }
}

/**
 * The silent Ask-to-chat notice (owner question 1): posted even when Nearby channel notifications are off,
 * no name or id anywhere in the notice or intent, at most one every 10 minutes, and removed as soon as
 * the request is answered or ended.
 */
internal object NearbyAskNotify {
    const val ID = 10
    const val CHANNEL = "nearby_asks"
    @Volatile var reviewOpen = false

    fun maybePost(
        context: Context,
        waiting: Int,
        asksAllowed: Boolean = true,
        nowMs: Long = System.currentTimeMillis(),
    ) {
        if (waiting <= 0 || !NearbyPrefs.nearbyOn(context) || !asksAllowed) {
            clear(context)
            return
        }
        if (!NearbyAskModel.mayNotifyAsk(
                nearbyOn = NearbyPrefs.nearbyOn(context),
                asksAllowed = asksAllowed,
                waiting = waiting,
                reviewOpen = reviewOpen,
                lastNotifiedMs = NearbyPrefs.lastAskNotifiedMs(context),
                nowMs = nowMs,
            )) return
        if (Build.VERSION.SDK_INT >= 33 &&
            context.checkSelfPermission(android.Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED) return
        val manager = context.getSystemService(NotificationManager::class.java) ?: return
        if (!manager.areNotificationsEnabled()) return
        val channel = NotificationChannel(
            CHANNEL, context.getString(R.string.nearby_ask_notification_channel),
            NotificationManager.IMPORTANCE_LOW).apply {
            setSound(null, null)
            enableVibration(false)
            setShowBadge(false)
        }
        manager.createNotificationChannel(channel)
        val open = PendingIntent.getActivity(
            context, ID,
            Intent(context, InboxActivity::class.java).putExtra(InboxActivity.EXTRA_REVIEW_NEARBY_ASKS, true),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
        val notice = Notification.Builder(context, CHANNEL)
            .setSmallIcon(R.drawable.ic_pathweft)
            .setContentTitle(context.getString(R.string.nearby_ask_notification_title))
            .setVisibility(Notification.VISIBILITY_SECRET)
            .setContentIntent(open)
            .setAutoCancel(true)
            .setOnlyAlertOnce(true)
            .setSound(null)
            .setVibrate(null)
            .setDefaults(0)
            .build()
        try {
            manager.notify(ID, notice)
            NearbyPrefs.noteAskNotified(context, nowMs)
        } catch (_: SecurityException) { /* Permission changed. */ }
    }

    fun clear(context: Context) {
        context.getSystemService(NotificationManager::class.java)?.cancel(ID)
    }
}

/**
 * Shared Ask-to-chat revision tracking, event handling, and contact-saving coordination.
 * Uses [NearbyNodes.get] (or a test [contactStoreOverride]) so UI tests run cleanly with [FakeNearbyNode].
 */
internal object NearbyAskBridge {
    /** Latest revision seen from a `nearby_asks_changed` event (or -1 if none yet). */
    @Volatile var eventRevision: Long = -1L
    /** Tests may supply a custom store so UI tests can save contacts without starting the Rust node. */
    @Volatile var contactStoreOverride: NearbyContactStore? = null
    /** Tests may override verification code lookup for the Agreed sheet when the Rust node is stopped. */
    @Volatile var verificationCodeOverride: ((String) -> String?)? = null

    private var cachedApp: Context? = null
    private var defaultSaver: NearbyAskSaver? = null
    private var overrideSaver: Pair<NearbyContactStore, NearbyAskSaver>? = null

    @Synchronized fun saver(context: Context): NearbyAskSaver {
        val override = contactStoreOverride
        if (override != null) {
            val existing = overrideSaver
            if (existing != null && existing.first === override) return existing.second
            return NearbyAskSaver(override).also { overrideSaver = override to it }
        }
        val app = context.applicationContext
        if (defaultSaver == null || cachedApp !== app) {
            cachedApp = app
            defaultSaver = NearbyAskSaver(AndroidNearbyContactStore(app))
        }
        return defaultSaver!!
    }

    @Synchronized fun resetForTests() {
        eventRevision = -1L
        defaultSaver?.clear()
        overrideSaver?.second?.clear()
        overrideSaver = null
    }

    /** Process newly drained node events on the controller worker. */
    fun onEvents(context: Context, events: org.json.JSONArray) {
        val app = context.applicationContext
        var sawReceived = false
        for (index in 0 until events.length()) {
            when (val parsed = NearbyAskModel.parseEvent(events.optJSONObject(index))) {
                is NearbyAskEvent.Changed -> {
                    if (parsed.revision > eventRevision) eventRevision = parsed.revision
                }
                is NearbyAskEvent.Received -> {
                    sawReceived = true
                    if (eventRevision < 0) eventRevision = 0
                }
                is NearbyAskEvent.Agreed -> {
                    val row = NearbyAskRow(
                        id = parsed.id,
                        direction = NearbyAskDirection.OUT,
                        author = "",
                        name = parsed.name,
                        signs = parsed.signs,
                        askedAtMs = System.currentTimeMillis(),
                        expiresAtMs = 0,
                        state = NearbyAskState.AGREED,
                        contact = parsed.contact,
                        publicKey = parsed.publicKey,
                        cardName = parsed.cardName,
                        contactSaved = false,
                    )
                    saver(app).saveIfNeeded(row)
                }
                null -> Unit
            }
        }
        if (sawReceived) {
            NearbyAskNotify.maybePost(app, waiting = 1)
        }
    }

    /** Record any `yes_sent` rows observed, prune stale ids, save unsaved agreed rows, and sync the notice. */
    fun handlePage(context: Context, page: NearbyAsksPage, asksAllowed: Boolean = true) {
        val app = context.applicationContext
        if (page.revision > eventRevision) eventRevision = page.revision
        for (row in page.asks) {
            if (row.direction == NearbyAskDirection.IN && row.state == NearbyAskState.YES_SENT) {
                NearbyPrefs.noteYesSent(app, row.id)
            }
        }
        NearbyPrefs.pruneYesSent(app, page.asks.map { it.id }.toSet())
        NearbyPrefs.pruneAskCards(app, page.asks.map { it.id }.toSet())
        saver(app).saveAllUnsaved(page.asks)
        if (page.waiting <= 0 || !asksAllowed || !NearbyPrefs.nearbyOn(app)) {
            NearbyAskNotify.clear(app)
        } else {
            NearbyAskNotify.maybePost(app, page.waiting, asksAllowed = asksAllowed)
        }
    }
}

/** Real Android contact store backed by NodeController, ContactNames, NearbyPrefs, and NearbyNodes. */
internal class AndroidNearbyContactStore(private val app: Context) : NearbyContactStore {
    override fun savedContactKeys(): List<String> = try {
        val arr = org.json.JSONObject(NodeController.settings()).optJSONArray("contacts")
        if (arr == null) emptyList() else List(arr.length()) { arr.optString(it) }.filter { it.isNotEmpty() }
    } catch (_: Exception) { emptyList() }

    override fun addContact(publicKey: String, done: (Boolean) -> Unit) {
        try {
            NodeController.submit("add_contact", org.json.JSONObject().put("public_key", publicKey)) { reply ->
                if (!reply.optBoolean("ok")) {
                    done(false)
                    return@submit
                }
                // The node may be pinned live while the app's own contact list was not
                // written. Only a contact in the saved settings counts as saved.
                val saved = runCatching {
                    val arr = org.json.JSONObject(NodeController.settings()).optJSONArray("contacts")
                    arr != null && (0 until arr.length()).any { arr.optString(it) == publicKey }
                }.getOrDefault(false)
                done(saved)
            }
        } catch (_: Exception) {
            done(false)
        }
    }

    override fun contactNames(): Map<String, String> = try { ContactNames.read(app) } catch (_: Exception) { emptyMap() }

    override fun ownName(): String? = try { ContactNames.own(app) } catch (_: Exception) { null }

    override fun saveContactName(publicKey: String, name: String): Boolean =
        try { ContactNames.save(app, publicKey, name, now = true) } catch (_: Exception) { false }

    override fun markMetInNearby(publicKey: String, contactId: String): Boolean =
        try { NearbyPrefs.markMetInNearby(app, publicKey, contactId) } catch (_: Exception) { false }

    override fun rememberAsk(id: String, contact: String, publicKey: String, cardName: String?) =
        NearbyPrefs.rememberAskCard(app, id, contact, publicKey, cardName)

    override fun askSaved(id: String, done: (Boolean) -> Unit) {
        NearbyNodes.get().askSaved(id) { answer -> done(answer is NearbyAnswer.Ok) }
    }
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
    /** Same hook for reporting an incoming Ask to chat request (`nearby_ask_report_text`). */
    @Volatile var askConnector: ((NearbyAskReport, String, Boolean) -> Boolean)? = null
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

    private fun about(report: NearbyAskReport) =
        listOf(NearbySafe.askName(report.name, "Someone"), report.signs).joinToString(" ").trim()

    /** As [notSent], for the report about a request to chat. */
    fun notSentAsk(activity: Activity, report: NearbyAskReport, extra: String, timeText: String) =
        TermsDialogs(activity).noMail(about(report), report.toMailText(extra, timeText), nearby = true)

    fun submitAsk(activity: Activity, report: NearbyAskReport, extra: String, blockAfter: Boolean, timeText: String,
                  mailStarted: () -> Unit = {}): Boolean {
        askConnector?.let { return it(report, extra, blockAfter) }
        val mail = Intent(Intent.ACTION_SENDTO, android.net.Uri.parse("mailto:" + Terms.CONTACT))
        if (blockAfter && !(mailAppOverride ?: activity.packageManager.queryIntentActivities(mail, 0).isNotEmpty()))
            return false
        TermsDialogs(activity).report(about(report), report.toMailText(extra, timeText),
            nearby = true, started = mailStarted)
        return true
    }
}
