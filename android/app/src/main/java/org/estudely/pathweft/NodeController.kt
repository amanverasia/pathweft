package org.estudely.pathweft

import android.content.Context
import android.app.Application
import android.content.pm.PackageManager
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.util.concurrent.Future
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.RejectedExecutionException
import java.util.concurrent.ThreadPoolExecutor
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean

/** Serializes JNI calls off the UI thread; all networking runs in Rust. */
object NodeController {
    private lateinit var app: Application
    private lateinit var directory: String
    private lateinit var bluetooth: BleTransport
    private val worker = ThreadPoolExecutor(1, 1, 0, TimeUnit.SECONDS, LinkedBlockingQueue())
    private const val MAX_WAITING = 16

    /** The worker for everything but the owner's stop: when [MAX_WAITING] requests wait, another one is refused. */
    private fun worker(): ThreadPoolExecutor {
        if (worker.queue.size >= MAX_WAITING) throw RejectedExecutionException("The worker is busy")
        return worker
    }
    private val polling = AtomicBoolean(false)
    /** Link reports must not wait behind sends, and must not run on Bluetooth threads. */
    private val linkWorker = java.util.concurrent.Executors.newSingleThreadExecutor { task ->
        Thread(task, "pathweft-live-links").apply { isDaemon = true } }
    private lateinit var internetNetwork: InternetNetwork
    /** E-18: the phone's Wi-Fi, for the node to find the Pathweft devices there. Requests go with the link reports. */
    private lateinit var lan: LanWatch
    /** E-79 / E-80: shared atomic 4-link reservation budget across Wi-Fi Aware and Wi-Fi Direct. */
    private val directWifiBudget = DirectWifiBudget()
    /** E-79: Direct Wi-Fi without a router (Android 13+ Wi-Fi Aware). */
    private lateinit var wifiAware: WifiAwareTransport
    /** E-80: Direct Wi-Fi fallback over Android 13+ Wi-Fi Direct when Wi-Fi Aware cannot connect. */
    private lateinit var wifiDirect: WifiDirectTransport
    private var nativeFailure: String? = null
    private val history = EventHistory()
    /** Completed local pairings kept in memory until Done or until the screen is left; never on disk. */
    @Volatile internal var recentCompleted: List<RecentCompleted> = emptyList()
        private set
    /** Spent reply tokens in memory only: tells a double broadcast from a reply typed into a leftover notice. */
    private val spentReplies = NoticeReply.SpentReplies()

    private val chats by lazy {
        ChatCenter(app, { native("personal_messages") }, { chatRequest(it) },
            { invitationsWithInviter() },
            photoArrivals = PhotoArrivalStore(app), blockedIds = { blockedNodeIds() },
            photoCaption = { key, itemId ->
                // Cold start: captions live in memory only, so read the newest item rows once for a preview.
                val answer = runCatching {
                    native("request", JSONObject().put("command", "item_list")
                        .put(if (key.group) "group" else "contact", key.id)
                        .put("start", 0).put("limit", 100))
                }.getOrNull()
                val items = answer?.takeIf { it.optBoolean("ok") }
                    ?.optJSONObject("result")?.optJSONArray("items")
                if (items == null) null
                else {
                    var found: String? = null
                    for (i in 0 until items.length()) {
                        val row = items.optJSONObject(i) ?: continue
                        if (row.optString("id") == itemId) {
                            found = PhotoModel.cleanCaption(row.optString("caption"))
                            break
                        }
                    }
                    found
                }
            },
            pageFacts = { pageKey, label -> pageFactsOf(pageKey, label) },
            arrivalPage = { key, itemId -> pageArrivalOf(key, itemId) },
            contactNames = {
                // The owner's names for contacts, by node ID (as the Chats list shows them); runs on the worker.
                val saved = ContactNames.read(app)
                if (saved.isEmpty()) emptyMap()
                else resolveKeys(JSONArray(settingsContacts())).mapNotNull { entry ->
                    val id = entry.id
                    val name = saved[entry.key]
                    if (id != null && !name.isNullOrEmpty()) id to name else null
                }.toMap()
            })
    }
    private fun pageFactsOf(pageKey: String, label: String): PhotoArrivalStore.PageFacts? {
        val reply = runCatching {
            native("request", JSONObject().put("command", "page_read")
                .put("page_key", pageKey).put("label", label))
        }.getOrNull() ?: return null
        if (!reply.optBoolean("ok")) return null
        val result = reply.optJSONObject("result") ?: return null
        return PhotoArrivalStore.PageFacts(result.optBoolean("present"),
            result.optString("title").takeIf { it.isNotEmpty() })
    }

    private fun pageArrivalOf(key: ChatKey, itemId: String): PhotoArrivalStore.PageArrival? {
        val listed = runCatching {
            native("request", JSONObject().put("command", "item_list")
                .put(if (key.group) "group" else "contact", key.id)
                .put("start", 0).put("limit", 100))
        }.getOrNull() ?: return null
        val items = listed.takeIf { it.optBoolean("ok") }
            ?.optJSONObject("result")?.optJSONArray("items") ?: return null
        for (i in 0 until items.length()) {
            val row = items.optJSONObject(i) ?: continue
            if (row.optString("id") != itemId || row.optString("kind") != "page") continue
            val pageKey = row.optString("page_key")
            val label = row.optString("label")
            if (pageKey.isEmpty()) return null
            val facts = pageFactsOf(pageKey, label)
            return PhotoArrivalStore.PageArrival(pageKey, label, facts?.title.orEmpty(), facts?.present ?: true)
        }
        return null
    }

    internal val chatRevision get() = chats.revision
    /** Set by the open one-to-one chat (0.3.23): told on the worker when that chat's reply links or
     *  reactions changed, so it can re-read itself — silently, as the event never notifies. */
    @Volatile internal var chatExtrasListener: ((ChatKey, Boolean) -> Unit)? = null
    /** Set by an open chat while its page viewer is on top: told when a page changed (new version or take-down). */
    @Volatile internal var pagesChangedListener: (() -> Unit)? = null
    @Volatile var running = false
        private set
    @Volatile var snapshot = JSONObject().put("running", false)
        private set
    @Volatile var publicIdentity = JSONObject()
        private set
    @Volatile var lastMessage = "Ready. Connect devices to the same local network."
        private set
    /** The node's latest `sessions` rows (forward secrecy); DISABLED while it is off or the node is stopped. */
    @Volatile var sessions: SessionsView = SessionsView.DISABLED
        private set
    /** What the restart screens already reported, and the notices still shown. Persisted. */
    @Volatile var restartState = RestartUiState()
        private set
    @Volatile private var sessionsDirty = true
    private var sessionsReadAt = 0L
    /** True while the saved identity is an old single-key one that must be set aside before anything can start. */
    @Volatile var oldIdentity = false
        private set

    /** Directory holding plain internet chat settings files (`settings.json`, `forgotten`), or null before init. */
    internal fun internetDirectory(): File? = if (::directory.isInitialized) File(directory, "internet") else null

    @Synchronized fun initialize(context: Context) {
        if (::app.isInitialized) return
        app = context.applicationContext as Application
        directory = File(app.filesDir, "pathweft").absolutePath
        bluetooth = BleTransport(app, ::bluetoothLimits)
        app.registerActivityLifecycleCallbacks(InternetResume)
        internetNetwork = InternetNetwork(app, linkWorker) { native("internet_network", it) }
        lan = LanWatch(app, LanRequests { request ->
            try { linkWorker.execute { native("request", request) } } catch (_: RejectedExecutionException) { }
        })
        wifiAware = WifiAwareTransport(app, directWifiBudget)
        wifiDirect = WifiDirectTransport(
            app = app,
            budget = directWifiBudget,
            awareLinks = { directWifiBudget.count(DirectWifiBudget.Kind.AWARE) },
            awareInUse = { wifiAware.inUse() },
            awareSlotActive = { slot -> wifiAware.hasActiveSlot(slot) },
            lanLinked = { LanInput.parse(snapshot).links > 0 },
            pauseAware = { onPaused -> wifiAware.pauseForWifiDirect(onPaused) },
            resumeAware = { wifiAware.resumeFromWifiDirect() },
        )
        // Clean break (E-132): before any saved preference or store is read.
        val startedFresh = SavedState.prepare(app)
        if (startedFresh) {
            runCatching { ChatNotifications.clear(app, invitation = true) }
            runCatching { ChatNotifications.clear(app, invitation = false) }
            // The connected notice names the old contact in its title and PendingIntent.
            runCatching { ChatNotifications.cancelPendingConnected(app) }
            runCatching { ChatNotifications.cancelPendingReady(app) }
        }
        GroupActionsNames.load(app)
        CheckPrefs.init(app)
        worker.submit {
            val prefs = securePrefs()
            restartState = RestartUiState.fromJson(prefs.getString("restart_ui", null))
            loadIdentity()
            // A deletion that a stop of the app cut short: the app's own part now, the node's at the next start.
            runCatching { finishDeletions() }
        }
    }

    /**
     * Re-reads the saved identity (creating a two-key one only when there is no file). An old single-key
     * identity is reported by the bridge as an error: it is remembered here so the app can offer to set it aside.
     */
    private fun loadIdentity(): JSONObject {
        val response = native("identity")
        if (response.optBoolean("ok")) {
            publicIdentity = response.getJSONObject("result")
            oldIdentity = false
        } else if (OldIdentity.isOldIdentityError(response.optString("error"))) {
            publicIdentity = JSONObject()
        }
        return response
    }

    /** The saved settings as they count: what an older version saved for the always-on keys is left out ([NodeSwitches]). */
    fun settings(): String = NodeSwitches.effective(app.getSharedPreferences("node", 0).getString("settings",
        """{"name":"Android","listen":"0.0.0.0:0","relay":true,"contacts":[],"routes":[]}""")!!)

    private fun native(operation: String, payload: JSONObject = JSONObject()): JSONObject {
        nativeFailure?.let { return JSONObject().put("ok", false).put("error", it) }
        // delivery check (E-101): every start brings the phone as it is now, on a copy that is never saved.
        // Nearby too: the switch and the UTC offset ride along on every start, saved or not.
        val sent = if (operation == "start") {
            val start = JSONObject(payload.toString()).put("check_device", DeliveryCheck.deviceValues())
            val nearby = NearbyStart.fields(app)
            start.put("nearby", nearby.getBoolean("nearby")).put("utc_offset_secs", nearby.getInt("utc_offset_secs"))
        } else payload
        val response = try { JSONObject(NativeBridge.call(directory, operation, sent.toString())) }
        catch (_: LinkageError) {
            nativeFailure = "The native library could not be loaded. Install a corrected build."
            lastMessage = nativeFailure!!
            JSONObject().put("ok", false).put("error", nativeFailure)
        }
        // iroh trial (D-97): the network watcher follows the trial's switch.
        DirectNetwork.trialSaid(operation, response)?.let { on ->
            if (::internetNetwork.isInitialized) internetNetwork.setTrial(on)
        }
        // Any operation that needs the identity reports an old one the same way.
        if (!response.optBoolean("ok") && OldIdentity.isOldIdentityError(response.optString("error"))) oldIdentity = true
        return response
    }

    private fun identitySnapshot() = JSONObject(publicIdentity.toString()).put("running", false)

    private fun securePrefs() = app.getSharedPreferences("secure_sessions", 0)

    private fun centralPrefs() = app.getSharedPreferences("central", 0)

    private val wishes = lazy { StartWish(readWanted(app), ::saveWanted) }
    private val wish by wishes

    /**
     * Whether the owner wants the network to run (E-54). With "Start by itself" off, a restart of the phone has
     * forgotten it ([StartByItself]). Read where no node exists yet: the boot receiver and the service.
     */
    fun networkWanted(context: Context): Boolean = readWanted(context).network

    private fun readWanted(context: Context): Wanted {
        StartByItself.forgetAfterRestart(context) {
            // Read for the first time in this process: nothing holds it in memory yet, except in a test.
            if (wishes.isInitialized()) wish.networkStopped()
            else context.getSharedPreferences("starts_again", 0).edit().clear().commit()
        }
        return context.getSharedPreferences("starts_again", 0).let {
            Wanted(it.getBoolean("network", false), it.getBoolean("bluetooth", false))
        }
    }

    @android.annotation.SuppressLint("ApplySharedPref")
    private fun saveWanted(wanted: Wanted): Boolean =
        app.getSharedPreferences("starts_again", 0).edit().putBoolean("network", wanted.network)
            .putBoolean("bluetooth", wanted.bluetooth).commit()
            .also { if (!it) lastMessage = "Pathweft could not save whether it should start again by itself." }

    /**
     * The owner stops the network: nothing starts by itself any more, also not after a restart of the phone. This counts
     * at once and not when the worker gets to it, because the process may end or the app may open again before that.
     */
    fun stopWanted() = wish.networkStopped()

    /** E-40: whether this phone may scan and dial other devices. On by default; debug-only change. */
    fun centralEnabled(): Boolean =
        if (::app.isInitialized) centralPrefs().getBoolean("enabled", true) else true

    private fun setCentralEnabled(enabled: Boolean) {
        centralPrefs().edit().putBoolean("enabled", enabled).apply()
    }

    /** E-100: how many Bluetooth links the phone holds. A release build never reads the saved test numbers. */
    private fun bluetoothLimits(): BleLinkLimits {
        if (!BuildConfig.DEBUG) return BleLinkLimits.SHIPPED
        val prefs = centralPrefs()
        fun saved(name: String) = if (prefs.contains(name)) prefs.getInt(name, 0) else null
        return BleLinkLimits.resolve(true, saved("links_total"), saved("links_kept_accepted"), saved("links_kept_dialled"))
    }

    /** The test numbers for the next start of Bluetooth; without `total`, the shipped ones again. */
    private fun setBluetoothLimits(payload: JSONObject): BleLinkLimits {
        val edit = centralPrefs().edit()
        if (payload.has("total")) {
            val limits = BleLinkLimits(payload.getInt("total"),
                payload.optInt("kept_accepted", BleLinkLimits.SHIPPED.keptAccepted),
                payload.optInt("kept_dialled", BleLinkLimits.SHIPPED.keptDialled))
            edit.putInt("links_total", limits.total).putInt("links_kept_accepted", limits.keptAccepted)
                .putInt("links_kept_dialled", limits.keptDialled)
        } else {
            edit.remove("links_total").remove("links_kept_accepted").remove("links_kept_dialled")
        }
        check(edit.commit()) { "Could not save the numbers" }
        return bluetoothLimits()
    }

    private fun appRemovalStore() = object : KeyValueStore {
        private val prefs = app.getSharedPreferences("app_removals", 0)
        override fun getString(key: String, default: String?): String? = prefs.getString(key, default)
        @android.annotation.SuppressLint("ApplySharedPref")
        override fun putString(key: String, value: String): Boolean = prefs.edit().putString(key, value).commit()
        @android.annotation.SuppressLint("ApplySharedPref")
        override fun putStrings(entries: Map<String, String>): Boolean =
            prefs.edit().apply { entries.forEach { (k, v) -> putString(k, v) } }.commit()
    }

    // One object each: the lists are changed from several threads, and each object is its own lock.
    private val removedApps by lazy { RemovedApps(appRemovalStore()) }

    private val outboxCancels by lazy { PendingOutboxCancels(appRemovalStore()) }

    /** Deleted contacts whose last steps have not all run yet (E-66 review L2): see [finishDeletions]. */
    private val deletions by lazy { GroupActionsDeletions(groupActionsStore(app)) }

    /**
     * Android reported `name` uninstalled (E-15, D-16, D-17): save it first, then delete its inbox messages, erase
     * the text of its groups and cancel its waiting outbox entries when the node runs. Called from the broadcast
     * receiver, possibly before any screen has started the app, and by the provider when a new installation of the
     * app asks for access and Android never reported the removal of the old one. It fails if the name could not be
     * saved, so that the caller keeps the record of the old installation.
     */
    fun noteAppRemoved(name: String) {
        val saved = removedApps.add(name) and outboxCancels.add(name)
        submit("apply_removed_apps")
        check(saved) { "App removal storage failed. Restart Pathweft and try again." }
    }

    // Keep draining the old list for uninstalls and revokes saved by earlier versions.
    // A failed app access store must not stop the network start; app requests still fail closed.
    private fun pendingOutboxCancels() = outboxCancels.pending().toSet() +
        runCatching { AppAccess.pendingCancels(app) }.getOrDefault(emptySet())

    /**
     * Deletes the inbox messages and the stored group text of every uninstalled app still pending, and cancels the
     * waiting outbox entries of every revoked or uninstalled app still pending. Its groups stay, so the person can
     * leave them in Pathweft (D-17). A name stays on its list until the node confirms every step.
     */
    private fun applyRemovedApps(): JSONObject {
        val applied = JSONArray()
        if (running) {
            for (name in removedApps.pending()) {
                val inbox = native("request", JSONObject().put("command", "inbox_forget_app").put("channel", name))
                val groups = native("request", JSONObject().put("command", "group_forget_app").put("channel", name))
                if (inbox.optBoolean("ok") && groups.optBoolean("ok") && removedApps.done(name)) {
                    val texts = groups.getJSONObject("result")
                    val unreadable = texts.getInt("unreadable")
                    if (unreadable > 0) lastMessage =
                        "Some saved groups cannot be read. They may still hold text of the uninstalled app $name."
                    applied.put(inbox.getJSONObject("result")
                        .put("erased", texts.getInt("erased")).put("unreadable", unreadable))
                }
            }
            for (name in pendingOutboxCancels()) {
                fun cancel() = native("request", JSONObject().put("command", "outbox_cancel_app")
                    .put("channel", name)).optBoolean("ok")
                if (name in outboxCancels.pending() && cancel()) outboxCancels.done(name)
                runCatching { AppAccess.cancelWaiting(app, name, ::cancel) }
            }
        }
        return JSONObject().put("ok", true).put("result", JSONObject().put("applied", applied)
            .put("pending", JSONArray(removedApps.pending()))
            .put("outbox_pending", JSONArray(pendingOutboxCancels())))
    }

    private fun settingsContacts(saved: Boolean = false): List<String> {
        val array = JSONObject(if (saved) settings() else contactSettings()).optJSONArray("contacts") ?: JSONArray()
        return (0 until array.length()).mapNotNull {
            array.optString(it, "").takeIf { key -> key.isNotEmpty() }
        }
    }

    private fun activeMailboxRelay(): JSONObject? =
        snapshot.optJSONObject("mailbox_client")
            ?.takeIf { it.optBoolean("configured") }
            ?.optJSONObject("relay")
            ?: JSONObject(settings()).optJSONObject("mailbox_client")?.optJSONObject("relay")

    /**
     * Saved per-contact deposit labels by contact public key, as the node last reported them
     * (refreshed after every operation that can change them, also while the network is stopped).
     */
    fun contactMailboxLabels(): Map<String, String> = labelsByKey ?: refreshLabelCache()

    /** Same map, for the Contacts screen. */
    fun mappedMailboxLabels(): Map<String, String> = contactMailboxLabels()

    @Volatile private var labelsByKey: Map<String, String>? = null

    /** The node's issued-label map by contact node ID (an empty map when it cannot be read). */
    private fun nodeLabelMap(): Map<String, String> {
        val res = native("mailbox_contact_labels")
        return if (res.optBoolean("ok")) MailboxLabelStore.parseNodeMap(res.optJSONObject("result")) else emptyMap()
    }

    private fun keyToIdMap(): Map<String, String> =
        resolveKeys(JSONArray(settingsContacts())).mapNotNull { entry -> entry.id?.let { entry.key to it } }.toMap()

    private fun refreshLabelCache(): Map<String, String> {
        val byKey = MailboxLabelStore.byKey(nodeLabelMap(), keyToIdMap())
        labelsByKey = byKey
        return byKey
    }

    private fun resolveKeys(keys: JSONArray): List<ContactChoices.Entry> {
        val out = ArrayList<ContactChoices.Entry>(keys.length())
        for (index in 0 until keys.length()) {
            val key = keys.getString(index)
            val parsed = native("contact_parse", JSONObject().put("peer", key))
            out.add(
                if (parsed.optBoolean("ok")) ContactChoices.Entry(key, parsed.getJSONObject("result").getString("id"), null)
                else ContactChoices.Entry(key, null, parsed.optString("error", "Contact cannot be used")),
            )
        }
        return out
    }

    private fun blockedNodeIds(): Set<String> {
        val res = native("contact_blocks")
        return if (res.optBoolean("ok")) ContactBlocks.parseBlockedIds(res) else emptySet()
    }

    /** Node IDs of the pinned contacts that are not blocked (the ones that may hold a deposit label). */
    private fun activeMailboxContacts(): List<String> {
        val blockedIds = blockedNodeIds()
        return resolveKeys(JSONArray(settingsContacts())).mapNotNull { it.id }.filter { it !in blockedIds }
    }

    private fun jsonArrayStrings(array: JSONArray?): List<String> =
        (0 until (array?.length() ?: 0)).mapNotNull { index ->
            if (array == null || array.isNull(index)) null
            else array.optString(index, "").takeIf { it.isNotEmpty() }
        }

    private fun syncMailboxLabelsIfActive(requireRedeemed: Boolean = false): JSONObject {
        val statusRes = native("request", JSONObject().put("command", "status"))
        if (!statusRes.optBoolean("ok")) return statusRes
        val client = statusRes.getJSONObject("result").optJSONObject("mailbox_client")
        if (client == null || !client.optBoolean("configured") || !client.optBoolean("redeemed")) {
            return if (requireRedeemed) {
                JSONObject().put("ok", false).put("error", "Redeem a mailbox invite first")
            } else {
                JSONObject().put("ok", true).put("result", JSONObject().put("skipped", true))
            }
        }
        if (client.optJSONObject("relay")?.optString("public_key", "").isNullOrEmpty()) {
            return JSONObject().put("ok", false).put("error", "Missing relay key")
        }
        val listRes = native("request", JSONObject().put("command", "mailbox_list_labels"))
        if (!listRes.optBoolean("ok")) return listRes
        val listResult = listRes.getJSONObject("result")
        val relayLabels = jsonArrayStrings(listResult.optJSONArray("labels"))
        val maxLabels = listResult.optInt("max_labels", MailboxLabels.DEFAULT_MAX_LABELS)
        val contacts = activeMailboxContacts()
        // The node keeps who holds which label (contact node ID to label), so a sync starts from it.
        val existing = nodeLabelMap()
        val plan = MailboxLabels.planSync(contacts, existing, relayLabels.toSet(), maxLabels)
        var removedCount = 0
        var addedCount = 0
        var firstError: String? = null

        // A removal is also forgotten by the node (map and pending list); an add is recorded by it.
        for (label in plan.toRemove) {
            val res = native("request", JSONObject().put("command", "mailbox_remove_label").put("label", label))
            if (res.optBoolean("ok")) removedCount++
            else if (firstError == null) firstError = res.optString("error", "Could not remove mailbox label")
        }
        for ((contact, label) in plan.toAdd) {
            val res = native("request", JSONObject().put("command", "mailbox_add_label")
                .put("label", label).put("contact", contact))
            if (res.optBoolean("ok")) addedCount++
            else if (firstError == null) firstError = res.optString("error", "Could not add mailbox label")
        }
        val labelsNow = jsonArrayStrings(native("request", JSONObject().put("command", "mailbox_list_labels"))
            .optJSONObject("result")?.optJSONArray("labels"))
        val persisted = nodeLabelMap()
        if (firstError != null) return JSONObject().put("ok", false).put("error", firstError)
        return JSONObject().put("ok", true).put("result", JSONObject()
            .put("added", addedCount)
            .put("removed", removedCount)
            .put("over_cap", JSONArray(plan.overCap))
            .put("labels", JSONArray(labelsNow.sorted()))
            .put("contact_labels", JSONObject(persisted)))
    }

    private fun collectEvents(): JSONArray {
        val response = native("events")
        if (response.optBoolean("ok")) {
            val events = response.getJSONObject("result").optJSONArray("events")
            synchronized(history) { history.addAll(events) }
            var needPairSave = false
            var completedKey: String? = null
            var completedDetails: JSONObject? = null
            var pagesChanged = false
            for (index in 0 until (events?.length() ?: 0)) {
                val event = events?.optJSONObject(index) ?: continue
                if (SecureSessions.triggersRefresh(event)) sessionsDirty = true
                val details = event.optJSONObject("details") ?: JSONObject()
                val name = event.optString("event")
                if (name == "pages_changed") pagesChanged = true
                // After every pairing event, save every row with contact_saved false and ack it.
                if (name.startsWith("pair_") || name == "internet_pending_ready") needPairSave = true
                when (name) {
                    "pair_completed" -> {
                        pairRevision++
                        recentCompleted = CompletedPairs.add(recentCompleted, details)
                        val key = details.optString("public_key")
                        val contact = details.optString("contact")
                        when (details.optString("kind")) {
                            "internet_finished" -> {
                                SafetyCodeMarks.markUncheckedIfAbsent(app, contact)
                                val saved = ContactNames.read(app)[key]?.takeIf { it.isNotBlank() }
                                val name = saved ?: details.optString("name").takeIf { it.isNotBlank() }
                                if (ChatNotifications.connectedNoticeWanted(
                                        contact, InviteOpenActivity.visibleContact,
                                        InternetRequestsActivity.visibleContact,
                                        FinishConnectingActivity.visibleContacts)) {
                                    runCatching { ChatNotifications.connected(app, contact, name) }
                                }
                            }
                            "local" -> SafetyCodeMarks.markChecked(app, contact)
                            "local_finished" -> Unit // the repair path skips the 6 digits
                            else -> Unit
                        }
                        if (key.isNotEmpty() && completedKey == null) {
                            completedKey = key
                            completedDetails = details
                        }
                    }
                    "pair_request_received", "pair_challenge_ready" -> pairRevision++
                    "pair_two_phones_collision" -> {
                        pairRevision++
                        pairCollisionNewCode = pairEventHasNewInvite(details)
                        pairCollisionSeq++
                    }
                    "pair_code_rotated" -> {
                        pairRevision++
                        pairRotatedNewCode = pairEventHasNewInvite(details)
                        pairRotatedSeq++
                    }
                    "internet_pending_ready" -> {
                        pairRevision++
                        runCatching { ChatNotifications.pendingReady(app) }
                    }
                }
            }
            if (needPairSave) {
                val extra = completedKey?.let { ContactSaveRow.fromEvent(it, completedDetails ?: JSONObject()) }
                runCatching { runPairSavingPass(extra) }
            }
            // Notification work is best-effort. Never turn a successful network call into an error.
            if (running && events != null && events.length() > 0) {
                val extras = runCatching { chats.onEvents(publicIdentity.getString("id"), events) }
                    .getOrDefault(emptyMap())
                runCatching { NearbyAskBridge.onEvents(app, events) }
                // Reply links and reactions (0.3.23) refresh the open chat only; nothing else follows.
                extras.forEach { (key, dropped) -> runCatching { chatExtrasListener?.invoke(key, dropped) } }
            }
            if (pagesChanged) runCatching { pagesChangedListener?.invoke() }
        }
        return events()
    }

    /** [now]: written before this returns, as the end of a delete needs it (E-66 review); otherwise in the background. */
    @android.annotation.SuppressLint("ApplySharedPref")
    private fun saveRestartState(state: RestartUiState, now: Boolean = false) {
        if (state == restartState) return
        restartState = state
        val edit = securePrefs().edit().putString("restart_ui", state.toJson().toString())
        if (now) edit.commit() else edit.apply()
    }

    /**
     * Reads the `sessions` rows when forward secrecy is on: after a relevant event, when asked ([force]) and at
     * most every 30 s otherwise. The request takes each contact's lock and reads its file, so it is never part
     * of the 500 ms status poll.
     */
    private fun refreshSessions(force: Boolean = false): JSONObject? {
        val enabled = running && snapshot.optJSONObject("sessions")?.optBoolean("enabled") == true
        if (!enabled) { sessions = SessionsView.DISABLED; return null }
        val now = System.currentTimeMillis()
        if (!force && !sessionsDirty && now - sessionsReadAt in 0 until SESSIONS_INTERVAL_MS) return null
        val response = native("request", JSONObject().put("command", "sessions"))
        if (response.optBoolean("ok")) {
            val view = SecureSessions.parse(response.optJSONObject("result"))
            sessions = view
            sessionsDirty = false
            sessionsReadAt = now
            saveRestartState(restartState.reconcile(view, now))
        }
        return response
    }

    fun events(): JSONArray = synchronized(history) { history.all() }

    fun receivedTexts(): JSONArray = synchronized(history) { history.receivedTexts() }

    internal fun internetAsk(command: String, payload: JSONObject = JSONObject(), done: (JSONObject) -> Unit) {
        require(command.startsWith("internet_"))
        val failure = JSONObject().put("ok", false).put("error", "internet:busy")
        try {
            worker().execute {
                done(runCatching { native(command, payload) }.getOrDefault(failure))
            }
        } catch (_: RejectedExecutionException) { done(failure) }
    }

    /** The pairing commands of E-121 (`pair_*` contract), always off the main thread. */
    internal fun pairAsk(command: String, payload: JSONObject = JSONObject(), done: (JSONObject) -> Unit) {
        require(command.startsWith("pair_"))
        val failure = JSONObject().put("ok", false).put("error", "failed")
        try {
            worker().execute {
                done(runCatching { native(command, payload) }.getOrDefault(failure))
            }
        } catch (_: RejectedExecutionException) { done(failure) }
    }

    /**
     * The pairing card name is the app's own name, never the general node name ("Android").
     * Called synchronously on the worker right after every node start and before any code is made.
     */
    private fun pairSetOwnNameNow() {
        if (!running) return
        native("pair_set_own_name", JSONObject().put("name", ContactNames.own(app).orEmpty()))
    }

    /** Set the node's pairing card name off the main thread and answer on the main thread. */
    internal fun pairSetOwnName(name: String? = ContactNames.own(app), done: () -> Unit = {}) {
        val value = name.orEmpty()
        val finish = { android.os.Handler(android.os.Looper.getMainLooper()).post { done() }; Unit }
        try {
            worker().execute {
                if (running) native("pair_set_own_name", JSONObject().put("name", value))
                finish()
            }
        } catch (_: RejectedExecutionException) { finish() }
    }

    /** Bumped when a pairing event or a saved-contact change may change a visible card. */
    @Volatile var pairRevision = 0L
        private set
    /** Bumped on `pair_two_phones_collision` / `pair_code_rotated`, for a one-time notice. */
    @Volatile var pairCollisionSeq = 0L
        private set
    @Volatile var pairRotatedSeq = 0L
        private set
    /** False when the event carried `new_invite_id: null`: no code was refreshed. */
    @Volatile var pairCollisionNewCode = false
        private set
    @Volatile var pairRotatedNewCode = false
        private set

    private var pairSaveQueue: List<ContactSaveRow> = emptyList()
    private var lastPairSaveAttempt = 0L

    /** The app's own durable save of a paired contact, before `pair_saved`. Fails closed. */
    private val pairContactStore = object : PairContactStore {
        override fun save(publicKey: String, name: String?, explicit: Boolean): Boolean {
            if (publicKey.isEmpty()) return false
            // Fail closed: if the node cannot say who is blocked, or cannot resolve this key, do not save.
            val blocks = native("contact_blocks")
            if (!blocks.optBoolean("ok")) return false
            val blocked = ContactBlocks.parseBlockedIds(blocks)
            val id = resolveKeys(JSONArray().put(publicKey)).firstOrNull()?.id ?: return false
            if (id in blocked) return false
            // The same path as addContact: validation, live pin, saved settings and mailbox labels.
            val added = addContact(publicKey)
            if (!added.optBoolean("ok")) return false
            val savedArray = JSONObject(settings()).optJSONArray("contacts") ?: return false
            val saved = (0 until savedArray.length()).mapNotNull { index ->
                savedArray.optString(index, "").takeIf { it.isNotEmpty() }
            }
            if (publicKey !in saved) return false
            // A claimed name fills only an empty name; only a name the owner typed replaces one.
            val names = ContactNames.read(app)
            val existing = names[publicKey]?.takeIf { it.isNotBlank() }
            if (!name.isNullOrBlank() && (explicit || existing == null)) {
                val safe = PairNames.safeNameToSave(name, publicKey, saved, names, ContactNames.own(app))
                if (safe != null && !ContactNames.save(app, publicKey, safe, now = true)) return false
            }
            return true
        }

        override fun acknowledge(publicKey: String): Boolean {
            val reply = native("pair_saved", JSONObject().put("public_key", publicKey))
            return reply.optBoolean("ok")
        }
    }

    /** Fill a contact saved without a name from a verified pairing name the node still has on file. */
    private fun applySavedNames(status: PairStatus) {
        if (status.savedNames.isEmpty()) return
        val savedContacts = settingsContacts(saved = true)
        val saved = savedContacts.toSet()
        if (saved.isEmpty()) return
        val names = ContactNames.read(app).toMutableMap()
        val blocks = native("contact_blocks")
        if (!blocks.optBoolean("ok")) return
        val blocked = ContactBlocks.parseBlockedIds(blocks)
        for (row in status.savedNames) {
            val key = row.publicKey
            if (key.isEmpty() || key !in saved || !names[key].isNullOrBlank()) continue
            val claim = row.name?.takeIf { it.isNotBlank() } ?: continue
            val safe = PairNames.safeNameToSave(claim, key, savedContacts, names, ContactNames.own(app)) ?: continue
            val id = resolveKeys(JSONArray().put(key)).firstOrNull()?.id ?: continue
            if (id in blocked) continue
            if (ContactNames.save(app, key, safe, now = true)) names[key] = safe
        }
    }

    /**
     * Saves every finishing/completed local row with `contact_saved:false` and then calls
     * `pair_saved` for it. Runs on the worker. Never calls `pair_saved` before a save succeeded;
     * repeating is safe. Returns the outcome and keeps a retry flag when anything failed.
     */
    private fun runPairSavingPass(extra: ContactSaveRow? = null, statusJson: JSONObject? = null,
                                  retry: Boolean = false): SaveOutcome {
        val reply = statusJson?.let { JSONObject().put("ok", true).put("result", it) }
            ?: native("pair_status", JSONObject().put("qr_visible", false))
        lastPairSaveAttempt = android.os.SystemClock.elapsedRealtime()
        if (!reply.optBoolean("ok")) { pairSaveQueue = emptyList(); return SaveOutcome(0, 0, 0, 0) }
        val status = reply.optJSONObject("result")?.let(PairStatus::parse) ?: PairStatus.EMPTY
        applySavedNames(status)
        val rows = if (retry) PairSaveRetry.rowsToRetry(status, pairSaveQueue)
            else (ContactSaveRow.from(status) + listOfNotNull(extra))
                .filter { it.publicKey.isNotEmpty() && !it.contactSaved }
                .distinctBy { it.publicKey }
        val outcome = PairContactSaver(pairContactStore).savePending(rows)
        // A failed save retries later from fresh pair_status rows, so a deleted or blocked person is never saved.
        pairSaveQueue = if (outcome.ok) emptyList() else rows
        if (outcome.acknowledged > 0 || outcome.failed > 0) pairRevision++
        return outcome
    }

    /**
     * Save one contact in the app's own storage and then call `pair_saved`. [explicitName] is a
     * name the person chose here (Confirm & add, Invite name) and replaces any earlier name;
     * otherwise the claimed [name] only fills an empty name and an existing saved one stays.
     */
    internal fun savePairedContact(publicKey: String, name: String?, explicitName: Boolean,
                                   done: (Boolean) -> Unit = {}) {
        if (publicKey.isEmpty()) { done(false); return }
        try {
            worker().execute {
                val row = ContactSaveRow(publicKey, name, false, explicit = explicitName)
                val outcome = PairContactSaver(pairContactStore).savePending(listOf(row))
                if (!outcome.ok) pairSaveQueue = listOf(row)
                if (outcome.acknowledged > 0 || outcome.failed > 0) pairRevision++
                done(outcome.ok && outcome.acknowledged == 1)
            }
        } catch (_: RejectedExecutionException) { done(false) }
    }

    internal fun dismissRecentCompleted(publicKey: String) {
        val next = CompletedPairs.dismiss(recentCompleted, publicKey)
        if (next == recentCompleted) return
        recentCompleted = next
        pairRevision++
    }

    internal fun clearRecentCompleted() {
        if (recentCompleted.isEmpty()) return
        recentCompleted = emptyList()
        pairRevision++
    }

    // delivery check (D-94)
    internal fun checkAsk(command: String, payload: JSONObject = JSONObject(), done: (JSONObject) -> Unit) {
        require(command.startsWith("check_") || command.startsWith("direct_") || command == "internet_status")
        val failure = JSONObject().put("ok", false).put("error", "check:busy")
        try {
            worker().execute {
                done(runCatching { native(command, payload) }.getOrDefault(failure))
            }
        } catch (_: RejectedExecutionException) { done(failure) }
    }

    private var lastSync = -30000L
    @Synchronized internal fun internetSync() {
        val now = android.os.SystemClock.elapsedRealtime()
        if (!running || !internet.enabled || now - lastSync < 30000) return
        lastSync = now
        internetAsk("internet_sync") {}
    }

    @Volatile internal var internet = InternetModel()
        private set
    private val internetPrefs get() = app.getSharedPreferences("internet", 0)

    private fun startInternet() {
        internetNetwork.setEnabled(true)
    }

    private var internetLog: JSONObject? = null

    private fun refreshInternet(next: JSONObject) {
        val result = native("internet_status").optJSONObject("result") ?: return
        if (result.optInt("relay_changes") == 1) {
            val change = native("internet_relay_changes").optJSONObject("result")?.rows("changes")?.singleOrNull()
            next.put("internet_change", change?.optString("contact"))
        }
        next.put("internet", result)
        val model = InternetModel(result)
        // Compare with the last count notified (kept across process starts), not
        // with the empty model a cold start begins with.
        if (model.enabled) {
            val seen = internetPrefs.getInt("notified_requests", 0)
            if (model.requests > seen) runCatching { ChatNotifications.request(app) }
            if (model.requests != seen) internetPrefs.edit().putInt("notified_requests", model.requests).apply()
        }
        if (model.enabled || internet.enabled) {
            val summary = when (model.state) {
                "on" -> app.getString(R.string.internet_log_on)
                "off" -> app.getString(R.string.internet_log_off)
                else -> app.getString(R.string.internet_log_wait,
                    app.getString(model.label?.let(INTERNET_STRINGS::getValue) ?: R.string.internet_starting))
            }
            if (internetLog?.optString("what") != summary) internetLog = JSONObject()
                .put("at_ms", System.currentTimeMillis()).put("what", summary)
        }
        internet = model
        saveConnected(model)
    }

    private val internetSave = InternetSave()

    /** Queue a save for each internet contact that is active but not in the saved settings yet. */
    private fun saveConnected(model: InternetModel) {
        if (!running) return
        val saved = settingsContacts(saved = true).toSet()
        for (key in model.unsaved(saved)) {
            internetSave.enqueue(key) { done ->
                submit("save_internet_contact", JSONObject().put("public_key", key), done)
            }
        }
    }

    private fun saveInternetContact(key: String): JSONObject =
        internetSave.save(key, running, { native(it) }, ::addContact, ::settings)

    /** Pin [key] live when running (no restart, Bluetooth links stay up) and keep it in settings. On the worker. */
    private fun addContact(key: String): JSONObject {
        val settings = JSONObject(settings())
        val contacts = settings.optJSONArray("contacts") ?: org.json.JSONArray()
        val known = (0 until contacts.length()).any { contacts.getString(it) == key }
        val updated = JSONObject(settings.toString()).put("contacts",
            if (known) contacts else org.json.JSONArray(contacts.toString()).put(key))
        val validation = native("validate", updated)
        return if (!validation.optBoolean("ok")) validation
        else {
            val live = if (running) native("request", JSONObject().put("command", "add_contact").put("public_key", key))
                else JSONObject().put("ok", true).put("result", JSONObject().put("added", !known))
            if (live.optBoolean("ok")) {
                if (!updateSettings(updated)) {
                    return JSONObject().put("ok", false).put("error", "the contact settings could not be saved")
                }
                if (running) {
                    val sync = syncMailboxLabelsIfActive()
                    val liveResult = live.optJSONObject("result")
                    if (sync.optBoolean("ok") && sync.optJSONObject("result")?.optBoolean("skipped", false) == false) {
                        liveResult?.put("mailbox_sync", sync.optJSONObject("result"))
                    } else if (!sync.optBoolean("ok")) {
                        liveResult?.put("mailbox_label_sync_error", sync.optString("error"))
                    }
                }
            }
            live
        }
    }

    fun contactSettings(): String = if (running) internet.contactSettings(settings()) else settings()

    private fun refresh() {
        val next = if (running) {
            val response = native("request", JSONObject().put("command", "status"))
            if (response.optBoolean("ok")) response.getJSONObject("result").put("running", true)
            else identitySnapshot().put("error", response.optString("error"))
        } else identitySnapshot()
        // A Bluetooth status problem must never break the node's refresh (and must never make a
        // successful start look failed to PathweftService).
        next.put("bluetooth", try {
            // "wanted": the owner started it, and it may be waiting for the phone's Bluetooth.
            bluetooth.status().put("wanted", bluetooth.wanted())
        } catch (failure: Exception) {
            JSONObject().put("listening", false).put("advertising", false)
                .put("error", failure.message ?: "Bluetooth status failed")
        })
        next.put("wifi_aware", try {
            wifiAware.status()
        } catch (failure: Exception) {
            JSONObject().put("supported", false).put("too_old", false).put("available", false)
                .put("missing_permission", false).put("active", false)
                .put("links", 0).put("max_links", WifiAwarePolicy.MAX_TOTAL_LINKS)
                .put("error", failure.message ?: "Direct Wi-Fi status failed")
        })
        next.put("wifi_direct", try {
            wifiDirect.status()
        } catch (failure: Exception) {
            JSONObject().put("supported", false).put("too_old", false).put("available", false)
                .put("missing_permission", false).put("blocked", false).put("active", false)
                .put("links", 0).put("max_links", WifiDirectPolicy.MAX_CLIENTS)
                .put("role", "idle").put("window", false)
                .put("error", failure.message ?: "Direct Wi-Fi status failed")
        })
        runCatching { refreshInternet(next) }
        TestingTelemetry.recordLanPeers(LanInput.parse(next).links) // testing telemetry (D-118)
        snapshot = next
        collectEvents()
        // The node's durable pairing rows drive the app's save, also when an event or page was missed:
        // every 5 s while a save waits or a pairing screen is open, otherwise only every 60 s.
        val pairingOpen = AppUpdateWork.addingPerson ||
            InviteOpenActivity.visibleContact != null ||
            InternetRequestsActivity.visibleContact != null ||
            FinishConnectingActivity.visibleContacts.isNotEmpty()
        val pairSaveInterval = if (pairSaveQueue.isNotEmpty() || pairingOpen) 5_000L else 60_000L
        if (running &&
            android.os.SystemClock.elapsedRealtime() - lastPairSaveAttempt >= pairSaveInterval) {
            runCatching { runPairSavingPass(retry = pairSaveQueue.isNotEmpty()) }
        }
        refreshSessions()
        runCatching { refreshNearbyAsks() }
    }

    private var nearbyAsksCheckedAt = 0L
    private var nearbyAsksLoadedRev = -1L
    private var nearbyAsksSupported: Boolean? = null

    /**
     * Background sync of `nearby_asks`: recovers `contact_saved: false` rows after a restart or lost
     * event and clears/updates the silent request notice. Runs on the worker; stops probing an older
     * node once it answers with `unknown variant`.
     */
    private fun refreshNearbyAsks() {
        if (!running || NearbyNodes.override != null || !NearbyPrefs.nearbyOn(app)) return
        if (nearbyAsksSupported == false) return
        val now = android.os.SystemClock.elapsedRealtime()
        if (!NearbyAskModel.shouldRefresh(
                loadedRevision = nearbyAsksLoadedRev,
                eventRevision = NearbyAskBridge.eventRevision,
                lastFetchMs = nearbyAsksCheckedAt,
                nowMs = now,
                pollMs = NEARBY_ASKS_POLL_MS,
            )) return
        nearbyAsksCheckedAt = now
        val response = native("request", JSONObject().put("command", "nearby_asks"))
        if (!response.optBoolean("ok")) {
            val err = response.optString("error")
            if (NearbyAnswer.Failed(NearbyError.of(err), err).definitive) nearbyAsksSupported = false
            return
        }
        nearbyAsksSupported = true
        val page = NearbyAsksPage.parse(response.optJSONObject("result")) ?: return
        nearbyAsksLoadedRev = page.revision
        NearbyAskBridge.handlePage(app, page)
    }

    private val NEARBY_ASKS_POLL_MS = 15_000L

    fun poll() {
        if (worker.activeCount != 0 || worker.queue.isNotEmpty() || !polling.compareAndSet(false, true)) return
        try {
            worker().submit { try { refresh() } finally { polling.set(false) } }
        } catch (_: RejectedExecutionException) { polling.set(false) }
    }

    /**
     * Written before this returns (it runs on the worker), so that nothing that follows a settings change, such as the
     * mailbox label sync taking back the label of a deleted contact, comes before the settings on disk (E-66 review).
     * False when they could not be written.
     */
    private fun updateSettings(settings: JSONObject): Boolean =
        app.getSharedPreferences("node", 0).edit().putString("settings", settings.toString()).commit()

    /** Runs on the worker, which takes one request at a time: see [AppGroups.answer] for when the grant is checked. */
    internal fun submitForApp(caller: AppCaller, request: JSONObject): Future<JSONObject> = worker().submit<JSONObject> {
        if (running && caller.packageName in AppAccess.pendingCancels(app)) applyRemovedApps()
        val cleared = !running || caller.packageName !in AppAccess.pendingCancels(app) &&
            listOf(removedApps, outboxCancels).all { list ->
                list.clearedFor(caller.packageName) { applyRemovedApps() }
            }
        if (!cleared) return@submit JSONObject().put("ok", false)
            .put("error", "Pathweft is still clearing what this app left earlier. Try again.")
        fun answer() = AppGroups.answer(request, { AppAccess.grant(app, caller) }) { contacts, groups ->
            native("app_request", JSONObject().put("channel", caller.packageName)
                .put("contacts", JSONArray(contacts)).put("request", request).put("groups", groups))
        }
        if (request.optString("command") == "queue") {
            AppAccess.queue(app, caller.packageName, ::answer)
        } else answer()
    }

    private fun chatRequest(request: JSONObject, contacts: JSONArray = JSONArray()) =
        native("app_request", JSONObject().put("channel", AppAccessProtocol.CHAT_CHANNEL)
            .put("contacts", contacts).put("groups", true).put("request", request))

    internal fun loadInbox(done: (ChatInbox.Snapshot?) -> Unit) {
        try {
            worker().execute {
                val snapshot = runCatching {
                    check(running)
                    chats.snapshot(publicIdentity.getString("id"))
                }.getOrNull()
                done(snapshot)
            }
        } catch (_: RejectedExecutionException) { done(null) }
    }

    /**
     * The node's answer about the network, every page of it, for the Network screen (D-56). With `watching` the node
     * looks for the people who have no path, so only a screen that is in front may ask. Null when there is none: the
     * network is stopped, the node answered with an error, or the worker is busy.
     */
    internal fun loadNetwork(done: (JSONObject?) -> Unit) {
        try {
            worker().execute {
                val answer = try {
                    if (!running) null
                    else allPages("network", JSONObject().put("watching", true), "people").takeIf { it.optBoolean("ok") }?.getJSONObject("result")
                } catch (_: Exception) { null }
                done(answer)
            }
        } catch (_: RejectedExecutionException) { done(null) }
    }

    /**
     * Any owner request to the node, run on the worker, for the screens of this app only (never for other apps). Use
     * [submit] instead where it has a case of its own: those also keep the saved settings in step. [done] runs on the
     * worker; a stopped network, a busy worker or a refusal give `{"ok":false,"error":…}`.
     */
    /** Called after the node deleted one photo (or all photos): clear the chat-list arrival memory. */
    internal fun photoDeleted(itemId: String) {
        if (::app.isInitialized) runCatching { chats.photoDeleted(itemId) }
    }

    internal fun photosDeleted() {
        if (::app.isInitialized) runCatching { chats.photosDeleted() }
    }

    /** A page deleted or blocked here: clear its Chats preview and unread page arrivals. */
    internal fun pageDeleted(pageKey: String, label: String? = null) {
        if (::app.isInitialized) runCatching { chats.pageDeleted(pageKey, label) }
    }

    internal fun pagesDeleted() {
        if (::app.isInitialized) runCatching { chats.pagesDeleted() }
    }

    internal fun ask(command: String, payload: JSONObject = JSONObject(), done: (JSONObject) -> Unit) {
        try {
            worker().execute {
                val reply = try {
                    if (!running) JSONObject().put("ok", false).put("error", "Start the network first")
                    else native("request", JSONObject(payload.toString()).put("command", command))
                } catch (error: Exception) {
                    JSONObject().put("ok", false).put("error", error.message ?: "The request failed")
                }
                // Only the raw settings log asks for the unfiltered network without watching.
                if (command == "network" && payload.length() == 0) internetLog?.let { entry ->
                    reply.optJSONObject("result")?.let { result ->
                        val lines = JSONArray().put(entry)
                        result.rows("lately").forEach { lines.put(it) }
                        result.put("lately", lines)
                    }
                }
                done(reply)
            }
        } catch (_: RejectedExecutionException) {
            done(JSONObject().put("ok", false).put("error", GroupChat.BUSY))
        }
    }

    /** [ask] for an answer in pages: every page, with the rows of all pages in [field] (see [allPages]). */
    internal fun askAll(command: String, payload: JSONObject, field: String, done: (JSONObject) -> Unit) {
        try {
            worker().execute {
                val reply = try {
                    if (!running) JSONObject().put("ok", false).put("error", "Start the network first")
                    else allPages(command, payload, field)
                } catch (error: Exception) {
                    JSONObject().put("ok", false).put("error", error.message ?: "The request failed")
                }
                done(reply)
            }
        } catch (_: RejectedExecutionException) {
            done(JSONObject().put("ok", false).put("error", GroupChat.BUSY))
        }
    }

    // Serialize with posting and normal reads, even in a cold process. Never start the node.
    internal fun readNotice(context: Context, token: String, done: () -> Unit) {
        worker.execute {
            try {
                val prefs = context.getSharedPreferences("chat_read", 0)
                val changes = MessageNotice.changes(prefs.all, token) { key ->
                    if (running) chats.retained(key) else null
                }
                if (changes.isEmpty()) {
                    // Spent token on a leftover notice (e.g. after a direct reply): end it too, unless a
                    // newer snapshot's alert is the one showing. A direct reply spent the token, so below
                    // API 35 this takes the forced removal steps of a reply removal, not a plain cancel.
                    val current = MessageNotice.tokenOf(prefs.getString(MessageNotice.PREF, null))
                    // Not when the showing notice is a "Reply not sent" one: that belongs to a failed reply.
                    if ((current == null || current == token) &&
                        !ChatNotifications.failureNoticeShowing(context))
                        ChatNotifications.cancelMessage(context, afterReply = true)
                    return@execute
                }
                val editor = prefs.edit()
                changes.forEach { (key, value) -> editor.putString(key, value) }
                if (editor.commit()) {
                    if (::app.isInitialized) chats.changed()
                    ChatNotifications.clear(context, invitation = false)
                }
            } catch (_: Exception) {
                // A failed local read must not crash the process or dismiss a newer alert.
            } finally {
                done()
            }
        }
    }

    /**
     * A Reply typed in a named notice (D-96), on the worker like [readNotice]; the text is never logged. This
     * only wires the Android seams of [NoticeReplyFlow] (see there for the whole flow). The tiny gap it cannot
     * close runs from spending the token until the send is made, for personal replies too: the token is already
     * spent (so nothing can be sent twice), but the text is only kept once the outcome is known — for a group
     * post, when the wait starts or the answer comes. If the process dies inside that window, that one typed
     * text is lost; outside it, the text is either sent once or kept.
     */
    internal fun replyNotice(context: Context, token: String, text: String, done: () -> Unit) {
        val finished = AtomicBoolean(false)
        fun finish() { if (finished.compareAndSet(false, true)) done() }
        worker.execute {
            val prefs = context.getSharedPreferences("chat_read", 0)
            val store = object : NoticeReplyStore {
                override fun snapshot(): Map<String, *> = prefs.all
                override fun consume(token: String): Boolean {
                    val spent = prefs.edit().remove(MessageNotice.PREF).commit()
                    if (spent) ReplyDrafts.removeRecent(context, token)
                    return spent
                }
                override fun newerSnapshot(token: String): Boolean =
                    MessageNotice.tokenOf(prefs.getString(MessageNotice.PREF, null)) != null &&
                        MessageNotice.tokenOf(prefs.getString(MessageNotice.PREF, null)) != token
                override fun switchOn(): Boolean = NoticeNames.on(context)
                override fun currentOwner(): String = publicIdentity.optString("id")
                override fun recent(token: String): NoticeReply.Recent? = ReplyDrafts.recent(context, token)
                override fun discardRecent(token: String) { ReplyDrafts.removeRecent(context, token) }
                override fun nowMs(): Long = android.os.SystemClock.elapsedRealtime()
                override fun wasSpent(token: String, text: String, nowMs: Long): Boolean =
                    spentReplies.wasSpent(token, text, nowMs)
                override fun markSpent(token: String, text: String, nowMs: Long) {
                    spentReplies.remember(token, text, nowMs)
                }
                override fun keep(owner: String, key: ChatKey, text: String): NoticeReply.KeepResult =
                    ReplyDrafts.put(context, owner, key, text)
                override fun removeEntry(key: ChatKey, id: String) {
                    ReplyDrafts.removeEntry(context, key, id)
                }
                override fun chatGone(key: ChatKey): Boolean = ReplyDrafts.isForgotten(context, key)
                override fun markRead(owner: String, key: ChatKey, ids: Set<String>) {
                    if (::app.isInitialized) chats.mark(owner, key, ids)
                }
            }
            val sender = object : NoticeReplySender {
                override fun running(): Boolean = running
                override fun personal(key: ChatKey, text: String): JSONObject =
                    native("request", JSONObject().put("command", "queue")
                        .put("to", key.id).put("message", text).put("ttl_ms", GroupChat.PERSONAL_TTL_MS))
                override fun group(key: ChatKey, text: String, checking: () -> Unit,
                                   done: (JSONObject) -> Unit) {
                    submitGroupPost(JSONObject().put("command", "group_send")
                        .put("group", key.id).put("text", text), text, checking, done)
                }
            }
            val notifier = object : NoticeReplyNotifier {
                override fun failedNotice(token: String, kind: NoticeReply.FailureKind) {
                    ChatNotifications.postReplyFailed(context, token, kind)
                }
                override fun cancelFor(token: String) { ChatNotifications.cancelFor(context, token) }
            }
            NoticeReplyFlow(store, sender, notifier).reply(token, text) { finish() }
            // A group post still waiting for its number check was registered by the flow and answers later;
            // the receiver itself ends here either way (finish() runs once).
            finish()
        }
    }

    /** A group post of this chat is still waiting (for its number check, its first answer, or the answer's
     * callbacks still running — only then may the chat take a kept reply text). */
    internal fun groupPostPending(group: String): Boolean {
        val pending = pendingPosts[group] ?: return false
        return synchronized(pending) { !pending.callbackDone }
    }

    /** Photos seen on screen (point 2): kept with the arrivals, no native call. */
    internal fun markPhotosRead(key: ChatKey, ids: Set<String>) {
        runCatching { chats.markPhotosRead(key, ids) }
    }

    /** Opening the newest chat page clears received photo/voice unread marks, also off the first page. */
    internal fun markChatPhotosRead(key: ChatKey) {
        runCatching { chats.markChatPhotosRead(key) }
    }

    /** A just-sent item previews in the chat list (point 4); runs on the caller's worker. */
    internal fun recordOwnPhoto(key: ChatKey, id: String, kind: String, caption: String? = null) {
        runCatching { chats.recordOwnItem(key, id, kind, caption) }
    }

    internal fun markRead(key: ChatKey, ids: Set<String>, retained: List<String>? = null): Boolean {
        val owner = publicIdentity.optString("id")
        if (owner.isEmpty()) return false
        return try {
            worker().execute {
                if (owner == publicIdentity.optString("id")) chats.mark(owner, key, ids, retained)
            }
            true
        } catch (_: RejectedExecutionException) { false }
    }

    /**
     * Mute or unmute [key] on the worker (the same one as message events, so the mute cannot land between an
     * arrival check and its snapshot). [done] answers false when the identity is not known, the worker is busy
     * or the committed write failed — then nothing changed, and the screen says so.
     */
    internal fun setMuted(key: ChatKey, on: Boolean, done: (Boolean) -> Unit) {
        // [done] fires exactly once, whatever fails: an exception in the notice step after a saved mute is
        // caught inside ChatCenter, and anything reaching here still answers (false) instead of crashing.
        val finished = AtomicBoolean(false)
        fun finish(saved: Boolean) { if (finished.compareAndSet(false, true)) done(saved) }
        val owner = publicIdentity.optString("id")
        if (owner.isEmpty()) { finish(false); return }
        try {
            worker().execute {
                val saved = try {
                    publicIdentity.optString("id") == owner && chats.setMuted(owner, key, on)
                } catch (_: Exception) { false }
                finish(saved)
            }
        } catch (_: RejectedExecutionException) { finish(false) }
    }

    /** One page of a chat. [since] (a group, E-72): the `last_arrived` of an earlier page, so that the node counts the
     * messages that arrived above older ones since then (`earlier`). */
    internal fun readChat(key: ChatKey, start: Int, since: String? = null, done: (JSONObject) -> Unit) {
        try {
            worker().execute {
                val reply = try {
                    check(running) { "Start the network first" }
                    val page = JSONObject().put("start", start)
                    if (key.group) {
                        if (since != null) page.put("since", since)
                        chatRequest(page.put("command", "group_messages").put("group", key.id))
                    }
                    else native("personal_messages", page.put("contact", key.id))
                } catch (error: Exception) {
                    JSONObject().put("ok", false).put("error", error.message ?: "Conversation unavailable")
                }
                done(reply)
            }
        } catch (_: RejectedExecutionException) {
            done(JSONObject().put("ok", false).put("error", "Network busy. Trying again…"))
        }
    }

    /**
     * The page that holds one message of a personal chat (0.3.23, `personal_message_page`): like
     * `personal_messages` with `contact`, holding the message, plus `start`, the page's place. A tap on a
     * quote jumps through this. An older node refuses the command and the caller says the original is gone.
     */
    internal fun readMessagePage(key: ChatKey, messageId: String, mine: Boolean, done: (JSONObject) -> Unit) {
        try {
            worker().execute {
                val reply = try {
                    check(running) { "Start the network first" }
                    native("personal_message_page", JSONObject()
                        .put("contact", key.id).put("message_id", messageId).put("mine", mine))
                } catch (error: Exception) {
                    JSONObject().put("ok", false).put("error", error.message ?: "Conversation unavailable")
                }
                done(reply)
            }
        } catch (_: RejectedExecutionException) {
            done(JSONObject().put("ok", false).put("error", "Network busy. Trying again…"))
        }
    }

    // JNI runs on one worker. Poll the read-only reach view between short
    // calls so a pending post never blocks link updates or other chats.
    // One post per group at a time. A chat screen that Android builds again
    // while the post waits (dark mode, font or display size) takes over its
    // answer, so the restored draft is cleared once the post is queued and
    // cannot be sent twice by hand.
    private class PendingPost(val draft: String?, var checking: () -> Unit, var done: (JSONObject) -> Unit) {
        var waiting = false
        var reply: JSONObject? = null
        var finishedAt = 0L
        // True once the answer's callbacks have run: until then the post still counts as pending, so an open
        // chat cannot take a kept reply text in between the answer and its removal by id.
        var callbackDone = false
    }
    private val pendingPosts = java.util.concurrent.ConcurrentHashMap<String, PendingPost>()

    internal fun submitGroupPost(request: JSONObject, draft: String?, checking: () -> Unit, done: (JSONObject) -> Unit) {
        val main = android.os.Handler(android.os.Looper.getMainLooper())
        val until = android.os.SystemClock.elapsedRealtime() + GroupChat.NUMBER_WAIT_MS
        val id = request.getString("group")
        val group = JSONObject().put("group", id)
        val pending = PendingPost(draft, checking, done)
        val earlier = pendingPosts[id]
        val taken = when {
            earlier == null -> pendingPosts.putIfAbsent(id, pending) == null
            synchronized(earlier) { earlier.reply == null } -> false
            else -> pendingPosts.replace(id, earlier, pending)
        }
        if (!taken) {
            done(JSONObject().put("ok", false).put("error", app.getString(R.string.group_chat_post_pending)))
            return
        }
        // The answer stays with the entry until a screen has shown it (groupPostShown), so a screen built after the
        // old one was destroyed still learns it.
        val finish: (JSONObject) -> Unit = { reply ->
            val callback = synchronized(pending) {
                pending.reply = reply
                pending.finishedAt = android.os.SystemClock.elapsedRealtime()
                // Nothing reads the chain once the answer is set: let closed screens go.
                pending.done.also { pending.done = {}; pending.checking = {} }
            }
            // An answer that no screen shows is not kept longer than the wait itself.
            main.postDelayed({ pendingPosts.remove(id, pending) }, GroupChat.NUMBER_WAIT_MS)
            try { callback(reply) } finally {
                synchronized(pending) { pending.callbackDone = true }
            }
        }
        fun failed() = finish(JSONObject().put("ok", false)
            .put("error", app.getString(R.string.group_chat_number_wait)))
        fun poll() {
            ask("group_reach", group) { reply ->
                when (GroupChat.numberStep(reply, android.os.SystemClock.elapsedRealtime(), until)) {
                    GroupChat.NumberStep.POLL -> main.postDelayed({ poll() }, 500)
                    GroupChat.NumberStep.FAIL -> failed()
                    GroupChat.NumberStep.STOP -> finish(reply)
                    // Only retry once, after the durable check. A changed
                    // membership still has to pass the ordinary send gates.
                    GroupChat.NumberStep.RESUBMIT -> try {
                        submitChat(request) { if (GroupChat.checkingNumbers(it)) failed() else finish(it) }
                    } catch (_: RejectedExecutionException) { failed() }
                }
            }
        }
        try {
            submitChat(request) { reply ->
                if (GroupChat.checkingNumbers(reply)) {
                    val show = synchronized(pending) { pending.waiting = true; pending.checking }
                    main.post { show() }
                    poll()
                } else finish(reply)
            }
        } catch (error: RejectedExecutionException) {
            pendingPosts.remove(id, pending)
            throw error
        }
    }

    /** A chat screen built again while its post waits, or opened again soon after it was answered, joins in:
     * [checking] shows the note and [done] gets the answer. The callbacks are added to the earlier screen's, never
     * swapped, so a screen still open below (or the debug control) keeps getting its answer; a destroyed screen
     * ignores it. True only while the post still waits; a stored answer is delivered on the main thread later. */
    internal fun resumeGroupPost(group: String, checking: () -> Unit, done: (String?) -> (JSONObject) -> Unit): Boolean {
        val pending = pendingPosts[group] ?: return false
        val callback = done(pending.draft)
        val main = android.os.Handler(android.os.Looper.getMainLooper())
        val (answered, waiting) = synchronized(pending) {
            if (pending.reply == null) {
                val before = pending.done
                val beforeChecking = pending.checking
                pending.done = { reply -> before(reply); callback(reply) }
                pending.checking = { beforeChecking(); checking() }
            }
            pending.reply to pending.waiting
        }
        if (answered != null) {
            // An answer older than the wait itself belongs to a chat that was left long ago: forget it.
            if (android.os.SystemClock.elapsedRealtime() - pending.finishedAt > GroupChat.NUMBER_WAIT_MS)
                pendingPosts.remove(group, pending)
            else main.post { callback(answered) }
            return false
        }
        if (waiting) main.post { checking() }
        return true
    }

    /** The screen showed the answer of the group's post: a later screen does not get it again. */
    internal fun groupPostShown(group: String, shown: JSONObject) {
        pendingPosts[group]?.let { pending -> if (synchronized(pending) { pending.reply === shown }) pendingPosts.remove(group, pending) }
    }

    /** The built-in chat is part of this installation. It cannot choose a channel or claim
     * the owner's other groups. The only contact it needs is the pin selected for an invite. */
    internal fun submitChat(request: JSONObject, completion: (JSONObject) -> Unit): Future<JSONObject> =
        worker().submit<JSONObject> {
            val response = try {
                check(running) { "Start the network first" }
                val contacts = JSONArray()
                when (request.getString("command")) {
                    "group_add" -> {
                        val selected = request.getString("contact")
                        check(resolveKeys(JSONArray(settingsContacts())).any { it.id == selected }) {
                            "This contact is no longer pinned."
                        }
                        contacts.put(selected)
                    }
                    "group_create", "group_send", "group_retract", "group_messages" -> Unit
                    else -> error("Unknown chat operation")
                }
                chatRequest(request, contacts)
            } catch (error: Exception) {
                JSONObject().put("ok", false).put("error", error.message ?: "Group chat unavailable")
            }
            completion(response)
            response
        }

    /**
     * The contacts an approved app may use, without the ones the owner blocked. The block list is
     * read from the node (or its files while stopped); if it cannot be read the answer is an
     * error, never a list that still holds a blocked contact.
     */
    internal fun contactsForApp(caller: AppCaller): Future<JSONObject> = worker().submit<JSONObject> {
        val grant = AppAccess.grant(app, caller) ?: return@submit AppAccessProtocol.contactsResponse(null)
        val blocks = native("contact_blocks")
        if (!blocks.optBoolean("ok")) {
            return@submit JSONObject().put("ok", false).put("error", "Pathweft could not read the contact list")
        }
        AppAccessProtocol.contactsResponse(grant, ContactBlocks.parseBlockedIds(blocks))
    }

    private const val SESSIONS_INTERVAL_MS = 30_000L
    /** Most pages one screen load reads of a paged owner answer; every page already fits the control frame. */
    private const val MAX_PAGES = 64

    /**
     * Every row of a paged owner answer. The fields of the first page are kept, `field` holds the rows of all
     * pages, and `next_start` is null. A failed page gives that failure. Stops after [MAX_PAGES] pages, or when a
     * page does not move the start on, so a faulty answer cannot loop.
     */
    private fun allPages(command: String, extra: JSONObject, field: String): JSONObject {
        var merged: JSONObject? = null
        val rows = JSONArray()
        var start = 0
        var after: String? = null
        var truncated = false
        for (page in 0 until MAX_PAGES) {
            val request = JSONObject(extra.toString()).put("command", command)
            if (after == null) request.put("start", start) else request.put("after", after)
            val response = native("request", request)
            if (!response.optBoolean("ok")) return response
            val result = response.getJSONObject("result")
            if (merged == null) merged = result
            val got = result.optJSONArray(field) ?: JSONArray()
            for (index in 0 until got.length()) rows.put(got.get(index))
            // Network rows are sorted by ID. Changes before the cursor can move the numeric offset.
            if (command == "network" && !result.isNull("next_after")) {
                val next = result.getString("next_after")
                if (next <= (after ?: "") || page == MAX_PAGES - 1) { truncated = true; break }
                after = next
                continue
            }
            if (result.isNull("next_start")) break
            val next = result.optInt("next_start", -1)
            // A page that does not move the start on is a faulty answer: say rows are missing, never loop.
            if (next <= start || page == MAX_PAGES - 1) { truncated = true; break }
            start = next
        }
        val out = requireNotNull(merged)
        out.remove("next_after")
        out.put(field, rows).put("next_start", JSONObject.NULL).put("more_not_shown", truncated)
        return JSONObject().put("ok", true).put("result", out)
    }

    /**
     * `group_invitations` with the inviter's node ID and verification code filled in: a row names the inviter by public
     * key, and the bridge's `contact_parse` gives the rest for the Groups page and for invitation names (E-141).
     */
    private fun invitationsWithInviter(): JSONObject {
        val reply = native("request", JSONObject().put("command", "group_invitations"))
        if (!reply.optBoolean("ok")) return reply
        val rows = reply.getJSONObject("result").optJSONArray("invitations") ?: return reply
        for (index in 0 until rows.length()) {
            val row = rows.getJSONObject(index)
            if (row.optString("inviter_id").isNotEmpty()) continue
            val parsed = native("contact_parse", JSONObject().put("peer", row.optString("peer")))
            if (parsed.optBoolean("ok")) {
                val who = parsed.getJSONObject("result")
                row.put("inviter_id", who.optString("id")).put("inviter_code", who.optString("code"))
            }
        }
        return reply
    }

    /**
     * Claimed names the node already holds for people who are not saved contacts, by their public key: pairing rows
     * still open or saved with a claim. The invitation review window uses one when the inviter is not a contact.
     */
    private fun claimedNamesByKey(): JSONObject {
        val out = JSONObject()
        val reply = runCatching { native("pair_status", JSONObject().put("qr_visible", false)) }.getOrNull() ?: return out
        if (!reply.optBoolean("ok")) return out
        val status = reply.optJSONObject("result")?.let(PairStatus::parse) ?: return out
        fun add(publicKey: String?, name: String?) {
            val key = publicKey?.takeIf { it.isNotEmpty() } ?: return
            val clean = name?.let { FeedText.clean(it, GroupsUse.NAME_CAP) }?.takeIf { it.isNotEmpty() } ?: return
            if (!out.has(key)) out.put(key, clean)
        }
        status.incoming?.let { add(it.publicKey, it.name) }
        status.outgoing?.let { add(it.publicKey, it.name) }
        status.completed.forEach { add(it.publicKey, it.name) }
        status.finishing.forEach { add(it.publicKey, it.name) }
        status.oneSided.forEach { add(it.publicKey, it.name) }
        status.finishingInternet.forEach { add(it.publicKey, it.name) }
        status.savedNames.forEach { add(it.publicKey, it.name) }
        return out
    }

    /**
     * Everything the Groups screen needs, in one worker task (a screen of calls could overflow the worker's queue):
     * the node's group list (rows carry the signed name, pending key-change count and missing count), the group
     * places and invitation counts including the refused-offer count, and the invitations with their add event ID,
     * inviter's node ID and code.
     */
    private fun groupsOverview(): JSONObject {
        val list = allPages("group_list", JSONObject(), "groups")
        if (!list.optBoolean("ok")) return list
        val listed = list.getJSONObject("result")
        val groups = listed.getJSONArray("groups")
        val status = native("request", JSONObject().put("command", "status"))
        val statusResult = status.optJSONObject("result")
        val network = statusResult?.optJSONObject("group_network")
        val invitations = JSONArray()
        val inviteReply = invitationsWithInviter()
        val invited = if (inviteReply.optBoolean("ok")) inviteReply.getJSONObject("result").optJSONArray("invitations") else null
        for (index in 0 until (invited?.length() ?: 0)) invitations.put(invited!!.getJSONObject(index))
        val result = JSONObject().put("groups", groups).put("invitations", invitations)
            .put("more_not_shown", listed.optBoolean("more_not_shown"))
            .put("capacity", network?.optJSONObject("capacity") ?: JSONObject.NULL)
            .put("groups_checked", network?.optInt("groups_checked") ?: JSONObject.NULL)
            .put("claimed_names", claimedNamesByKey())
        statusResult?.optJSONObject("group_invitations")?.let { counts ->
            if (counts.has("refused")) result.put("refused", counts.optInt("refused"))
        }
        if (!inviteReply.optBoolean("ok")) result.put("invitations_error", inviteReply.optString("error"))
        return JSONObject().put("ok", true).put("result", result)
    }

    /**
     * One group for its detail screen: every page of `group show` and of `group keys`, the invitations this phone sent
     * for it that wait, how many may wait in one group (`group_invitation_limit`, the node's `group_limit`, E-74) and how
     * many members and waiting invitations a group may have together (`group_member_limit`), in one worker task.
     */
    private fun groupDetail(group: String): JSONObject {
        // Asked first: the node then closes the invitations that ran out, so `group show` below no longer lists them.
        val sent = native("request", JSONObject().put("command", "group_invitations"))
        val show = allPages("group_show", JSONObject().put("group", group), "reports")
        if (!show.optBoolean("ok")) return show
        val keys = allPages("group_keys", JSONObject().put("group", group), "keys")
        val result = JSONObject().put("show", show.getJSONObject("result"))
            .put("more_not_shown", show.getJSONObject("result").optBoolean("more_not_shown") ||
                (keys.optBoolean("ok") && keys.getJSONObject("result").optBoolean("more_not_shown")))
            .put("keys", if (keys.optBoolean("ok")) keys.getJSONObject("result").getJSONArray("keys") else JSONArray())
        if (!keys.optBoolean("ok")) result.put("keys_error", keys.optString("error"))
        runCatching { sentInvitations(group, sent) }.getOrNull()?.let { result.put("invitations", it) }
        runCatching {
            native("request", JSONObject().put("command", "status")).optJSONObject("result")?.optJSONObject("group_invitations")
        }.getOrNull()?.let { limits ->
            if (limits.has("group_limit")) result.put("group_invitation_limit", limits.optInt("group_limit"))
            if (limits.has("member_limit")) result.put("group_member_limit", limits.optInt("member_limit"))
        }
        return JSONObject().put("ok", true).put("result", result)
    }

    /**
     * E-66, D-62 item 5, E-74: the invitations this phone sent for [group] that wait, from the `group_invitations`
     * answer [listed]: each with its offer, whom it invites, its phase, and, while it has not reached them, whether
     * their phone is next to this one now: membership goes only straight between two phones. Asked with `network` for
     * that one contact and without `watching`, so nobody is looked for because of it. 5C (A11): also the lane of the
     * last request, whether the history is too long for the internet, and whether the internet can reach them. Null
     * when the list is unreadable.
     */
    private fun sentInvitations(group: String, listed: JSONObject): JSONArray? {
        val rows = listed.optJSONObject("result")?.optJSONArray("invitations") ?: return null
        val out = JSONArray()
        for (row in GroupActionsModel.waitingSent(group, rows)) {
            val phase = row.optString("phase")
            val id = native("contact_parse", JSONObject().put("peer", row.optString("peer")))
                .optJSONObject("result")?.optString("id")?.takeIf { it.isNotEmpty() } ?: continue
            val invitation = JSONObject().put("offer", row.optString("offer")).put("contact", id).put("phase", phase)
                .put("lane", row.optString("lane")).put("internet_proof_too_long", row.optBoolean("internet_proof_too_long"))
            if (phase == "outbound") {
                val network = native("request", JSONObject().put("command", "network").put("contact", id))
                GroupActionsModel.directPath(network.optJSONObject("result"), id)?.let { invitation.put("direct", it) }
                GroupActionsModel.internetReachable(network.optJSONObject("result"), id)?.let { invitation.put("internet_reachable", it) }
                GroupActionsModel.internetNeedsUpdate(network.optJSONObject("result"), id)?.let { invitation.put("internet_needs_update", it) }
            }
            out.put(invitation)
        }
        return out
    }

    /** Operations after which the cached contact-to-label map is read from the node again. */
    private val LABEL_OPERATIONS = setOf("start", "stop", "configure", "add_contact", "contact_block",
        "contact_unblock", "mailbox_redeem", "mailbox_add_label", "mailbox_remove_label", "mailbox_leave",
        "mailbox_sync_labels", "archive_old_identity", "delete_contact", "save_internet_contact")

    fun submit(operation: String, payload: JSONObject = JSONObject(), completion: ((JSONObject) -> Unit)? = null): Future<JSONObject> {
        if (operation == "ble_stop") wish.bluetoothStopped() // At once, as in [stopWanted].
        return submitWith(operation, payload, null, completion)
    }

    /**
     * Changes one switch ([NodeSwitches.KEYS]) on the **latest** saved settings, then validates and saves like
     * `configure`. The merge runs on the worker, after every earlier request, so two quick toggles cannot
     * overwrite each other with stale copies of the settings.
     */
    fun setSwitch(key: String, value: Boolean, completion: ((JSONObject) -> Unit)? = null): Future<JSONObject> {
        require(key in NodeSwitches.KEYS) { "not a switch: $key" }
        return submitWith("configure", JSONObject(), { latest -> NodeSwitches.withSwitch(latest, key, value) }, completion)
    }

    /**
     * Deletes the contact [id] (D-62 item 4, E-66), on the worker and only while the network runs: (1) the node cancels
     * everything that still waits for them, also apps' messages and the update about this phone's mailbox, and closes
     * open invitations to and from them (`contact_forget`); (2) the chat with them goes, as Delete chat does
     * (`personal_forget`); (3) their key, and a fixed route to them, leave the saved settings and the node starts again
     * without them, as other settings changes do; (4) [finishDeletion]: no app keeps access to them, their name, their
     * open restart question and the chat's read marks go, what came from them meanwhile goes the same way, and the node,
     * now that they are no contact, takes back their mailbox label. Step 4 is saved before step 3 and runs again on the
     * next start if the app stops in between (review L2).
     *
     * A delete that fails, or that the app's stop cuts short, before step 3 is saved leaves a contact who can be deleted
     * again, but steps 1 and 2 stay done: their chat is gone, what waited for them is cancelled, invitations to and from
     * them are closed, and the update about this phone's mailbox is marked unconfirmed (only Mailbox drop-off → Retry
     * sends it again). They are not told. Groups keep them as a member (now a member who is not a contact). Their block,
     * their forward-secrecy session and where mail for them is left stay unused while they are no contact, so adding
     * them again from their card goes on as before.
     */
    fun deleteContact(id: String, completion: ((JSONObject) -> Unit)? = null): Future<JSONObject> =
        submitWith("delete_contact", JSONObject().put("contact", id), null, completion)

    private fun deleteContactNow(id: String): JSONObject {
        check(running) { app.getString(R.string.group_actions_delete_contact_off) }
        val key = resolveKeys(JSONArray(settingsContacts())).firstOrNull { it.id == id }?.key
            ?: error(app.getString(R.string.group_actions_delete_contact_gone))
        val forget = JSONObject().put("command", "contact_forget").put("contact", id)
        val cancelled = native("request", forget)
        if (!cancelled.optBoolean("ok")) return cancelled
        SafetyCodeMarks.remove(app, id)
        ChatNotifications.cancelPendingConnected(app)
        val chat = native("personal_forget", JSONObject().put("contact", id))
        if (!chat.optBoolean("ok")) return chat
        val next = GroupActionsModel.settingsWithoutContact(JSONObject(settings()), key, id)
        val validation = native("validate", next)
        if (!validation.optBoolean("ok")) return validation
        check(deletions.begin(id, key)) { app.getString(R.string.group_actions_delete_contact_unsaved) }
        val restarted = applySettings(next)
        if (!restarted.optBoolean("ok")) { deletions.done(id); return restarted }
        // The node's part (their mailbox label) only once the settings without them are on disk; if they could not be
        // written, the saved deletion stays and the next start decides by what is on disk then.
        val last = finishDeletion(id, key, node = restarted.optBoolean("settings_saved", true))
        fun count(reply: JSONObject?, field: String) = reply?.optJSONObject("result")?.optInt(field) ?: 0
        val result = JSONObject().put("contact", id)
            .put("deleted_messages", count(chat, "deleted") + count(last.chat, "deleted"))
            .put("cancelled_messages", count(cancelled, "cancelled_messages") + count(last.node, "cancelled_messages"))
            .put("closed_invitations", count(cancelled, "closed_invitations") + count(last.node, "closed_invitations"))
            .put("apps", last.apps)
        last.node?.optJSONObject("result")?.let { second ->
            if (second.has("mailbox_label")) result.put("mailbox_label_removed", second.optBoolean("mailbox_label_removed"))
        }
        return JSONObject().put("ok", true).put("result", result)
    }

    /** What the last steps of a deletion did; [chat] and [node] are null when the node's part did not run. */
    private class DeletionEnd(val apps: Int, val chat: JSONObject?, val node: JSONObject?)

    /**
     * The last steps of deleting [id] (key [key]), after it left the settings; they can run again (E-66 review L2). No
     * app keeps access to them, and their name, their open restart question and the chat's read marks go. With [node]
     * and while the network runs, what came from them meanwhile is deleted and the node is asked once more
     * (`contact_forget`): now that they are no contact, it also takes back their mailbox label. The saved deletion
     * ends when all of it was done.
     */
    private fun finishDeletion(id: String, key: String, node: Boolean = true): DeletionEnd {
        SafetyCodeMarks.remove(app, id)
        ChatNotifications.cancelPendingConnected(app)
        val apps = try { AppAccess.removeContact(app, id) } catch (_: Exception) { -1 }
        ContactNames.save(app, key, null, now = true)
        runCatching { NearbyPrefs.clearMetInNearby(app, key, id) }
        saveRestartState(restartState.answered(id), now = true)
        runCatching { chats.forget(ChatKey(id, false)) }
        if (!node || !running) return DeletionEnd(apps, null, null)
        val chat = native("personal_forget", JSONObject().put("contact", id))
        val again = native("request", JSONObject().put("command", "contact_forget").put("contact", id))
        if (apps >= 0 && chat.optBoolean("ok") && again.optBoolean("ok")) deletions.done(id)
        return DeletionEnd(apps, chat, again)
    }

    /**
     * Finishes the deletions that a stop of the app cut short after their settings change (E-66 review L2): when the
     * app starts, its own part, and after each start of the network, the node's part too. A saved deletion whose
     * contact is in the settings again never got that far, or they were added again since: it is dropped, and they
     * stay a contact.
     */
    private fun finishDeletions() {
        if (deletions.pending().isEmpty()) return
        // Saved contacts only: a stale internet status may still list a contact being deleted.
        val keys = settingsContacts(saved = true)
        val (finish, drop) = deletions.split(resolveKeys(JSONArray(keys)).mapNotNull { it.id }.toSet(), keys.toSet())
        drop.forEach { deletions.done(it) }
        finish.forEach { (id, key) -> finishDeletion(id, key) }
    }

    /**
     * Saves [payload] as the node settings. A running node stops and starts again with them, as the owner's switches
     * do, and Bluetooth comes back as it was; when they cannot start, the old settings run again and nothing is saved.
     */
    private fun applySettings(payload: JSONObject): JSONObject {
        val old = JSONObject(settings())
        val wasRunning = running
        val bluetoothWanted = bluetooth.wanted()
        if (wasRunning) {
            lan.setEnabled(false)
            internetNetwork.setEnabled(false)
            wifiAware.setEnabled(false, null)
            wifiDirect.setEnabled(false, null)
            bluetooth.stop()
            native("stop")
            running = false
        }
        collectEvents()
        val result = if (wasRunning) native("start", payload) else
            JSONObject().put("ok", true).put("result", JSONObject().put("saved", true))
        if (result.optBoolean("ok")) {
            val saved = updateSettings(payload); running = wasRunning
            // For example after a contact was deleted to make room (review D-78 L2).
            internetSave.clear()
            result.put("settings_saved", saved)
            if (running) {
                synchronized(history) { history.clear() }
                sessionsDirty = true
                nearbyAsksSupported = null
                nearbyAsksLoadedRev = -1L
                nearbyAsksCheckedAt = 0L
                // The sync may take back the label of a contact who left the settings: only once they are on disk.
                if (saved) syncMailboxLabelsIfActive()
            }
        }
        else if (wasRunning) { running = native("start", old).optBoolean("ok") }
        if (running) pairSetOwnNameNow()
        if (running) startInternet()
        if (running) runCatching { runPairSavingPass() }
        if (running && bluetoothWanted) runCatching { listenAgain() }
        return result
    }

    private fun syncWifiAware(savedSettings: JSONObject, force: Boolean = false) {
        val on = NodeSwitches.wifiAwareEnabled(running, savedSettings)
        wifiAware.setEnabled(on, if (on) File(directory, "adapter.sock").absolutePath else null, force = force)
    }

    private fun syncWifiDirect(savedSettings: JSONObject, force: Boolean = false) {
        val on = NodeSwitches.wifiDirectEnabled(running, savedSettings)
        wifiDirect.setEnabled(on, if (on) File(directory, "adapter.sock").absolutePath else null, force = force)
    }

    /** Re-evaluates Direct Wi-Fi (Wi-Fi Aware and Wi-Fi Direct) after permissions or screen resume change while running. */
    internal fun refreshDirectWifi() {
        try {
            worker().submit {
                val saved = JSONObject(settings())
                if (::wifiAware.isInitialized) syncWifiAware(saved, force = true)
                if (::wifiDirect.isInitialized) syncWifiDirect(saved, force = true)
            }
        } catch (_: RejectedExecutionException) {
        }
    }

    /** The Bluetooth start that fits the running node. Only protected links may dial other phones (E-40, D-49). */
    private fun bleStart(central: Boolean) = BleStart(
        BleLinkMode(File(directory, "adapter.sock").absolutePath), central)

    /** The network started again, with other settings or by itself. Bluetooth goes on as the owner left it. */
    private fun listenAgain() {
        refresh()
        val mayScan = app.checkSelfPermission(BlePermissions.SCAN) == PackageManager.PERMISSION_GRANTED
        bluetooth.listen(bleStart(centralEnabled() && mayScan), again = true)
    }

    /** The network runs and the owner wants it: remember that, and bring back Bluetooth if it is wanted but not running. */
    private fun comeBack(asked: Asked) {
        wish.networkStarted(asked)
        if (wish.bluetoothToBringBack(bluetooth.wanted())) runCatching { listenAgain() }
    }

    private fun submitWith(
        operation: String,
        given: JSONObject,
        merge: ((JSONObject) -> JSONObject)?,
        completion: ((JSONObject) -> Unit)?,
        asked: Asked? = if (operation == "start" || operation == "ble_start") wish.asked() else null,
    ): Future<JSONObject> = (if (operation == "stop" || operation == "ble_stop") worker else worker()).submit<JSONObject> {
        val payload = merge?.invoke(JSONObject(settings())) ?: given
        val outcome = try {
            val response = when (operation) {
                "identity" -> loadIdentity()
                "archive_old_identity" -> {
                    val moved = if (running) JSONObject().put("ok", false)
                        .put("error", "Stop the network before setting the older identity aside")
                        else native("archive_old_identity")
                    if (moved.optBoolean("ok")) {
                        val result = moved.getJSONObject("result")
                        val folder = OldIdentity.folderName(result.getString("archived_to"))
                        result.put("folder", folder)
                        // The new identity comes from the existing creation path (the "identity" operation).
                        loadIdentity()
                        try { AppAccess.setAsideForOldIdentity(app, folder) }
                        catch (error: Exception) { result.put("approvals_note", error.message ?: "App approvals were not set aside") }
                    }
                    moved
                }
                "contact_ids" -> {
                    // Node IDs come from the bridge; a key the Rust side refuses (such as an old 64-hex one) keeps its error text.
                    val contacts = JSONArray()
                    for (entry in resolveKeys(payload.getJSONArray("keys"))) {
                        contacts.put(JSONObject().put("key", entry.key).also {
                            if (entry.id != null) it.put("id", entry.id)
                            else it.put("error", entry.error ?: "Contact cannot be used")
                        })
                    }
                    JSONObject().put("ok", true).put("result", JSONObject().put("contacts", contacts))
                }
                "start" -> (if (running) JSONObject().put("ok", true).put("result", snapshot)
                    else if (asked?.let(wish::networkCounts) == false) JSONObject().put("ok", false).put("error", "Stopped meanwhile")
                    else native("start", JSONObject(settings())).also {
                        running = it.optBoolean("ok")
                        if (running) asked?.let(wish::networkStarted)
                        if (running) {
                            synchronized(history) { history.clear() }
                            sessionsDirty = true
                            nearbyAsksSupported = null
                            nearbyAsksLoadedRev = -1L
                            nearbyAsksCheckedAt = 0L
                            NearbyAskBridge.saver(app).clear()
                        }
                        // Apps uninstalled while the network was stopped (or before the process started).
                        if (running) { pairSetOwnNameNow(); startInternet(); applyRemovedApps(); runCatching { finishDeletions() } }
                        // E-121: after every node start, save and acknowledge any pairing rows the app never saved.
                        if (running) runCatching { runPairSavingPass() }
                        // A start gives refused internet contact saves another try (review D-78 L2).
                        if (running) internetSave.clear()
                    }).also { if (running) asked?.let(::comeBack) }
                "apply_removed_apps" -> applyRemovedApps()
                "stop" -> {
                            lan.setEnabled(false)
                    internetNetwork.setEnabled(false)
                    wifiAware.setEnabled(false, null)
                    wifiDirect.setEnabled(false, null)
                    bluetooth.stop()
                    native("stop").also { if (it.optBoolean("ok")) running = false }
                }
                "settings" -> JSONObject().put("ok", true).put("result", JSONObject(settings()))
                "status" -> { refresh(); JSONObject().put("ok", true).put("result", snapshot) }
                "events" -> JSONObject().put("ok", true).put("result", JSONObject().put("events", collectEvents()))
                "ble_start" -> {
                    check(running) { "Start the network first" }
                    check(asked?.let(wish::bluetoothCounts) != false) { "Bluetooth was stopped meanwhile" }
                    // The caller may turn the central off for this start (e.g. scan permission denied in MainActivity).
                    val start = bleStart(BleStartRequest.centralAllowed(centralEnabled(), payload))
                    // "wait": the owner's switch started it, so a Bluetooth that is off is waited for, as after a restart.
                    JSONObject().put("ok", true).put("result", bluetooth.listen(start, again = payload.optBoolean("wait")))
                        .also { asked?.let(wish::bluetoothStarted) }
                }
                "ble_trace" -> if (BuildConfig.DEBUG) JSONObject().put("ok", true).put("result", bluetooth.trace())
                    else JSONObject().put("ok", false).put("error", "Only available in debug builds")
                "ble_stop" -> { bluetooth.stop(); JSONObject().put("ok", true).put("result", bluetooth.status()) }
                // E-40 debug switch: choose which phone may dial during the phone runs. Release builds ignore it.
                "central", "central_off", "central_on" -> {
                    if (!BuildConfig.DEBUG) {
                        JSONObject().put("ok", false).put("error", "The central switch is only available in debug builds")
                    } else {
                        val enabled = when (operation) {
                            "central_off" -> false
                            "central_on" -> true
                            else -> if (payload.has("enabled")) payload.getBoolean("enabled") else centralEnabled()
                        }
                        setCentralEnabled(enabled)
                        JSONObject().put("ok", true).put("result", JSONObject().put("enabled", enabled))
                    }
                }
                // E-100 debug switch: try other numbers of links. It counts from the next start of Bluetooth.
                "ble_limits" -> {
                    if (!BuildConfig.DEBUG) {
                        JSONObject().put("ok", false).put("error", "The link numbers can only be set in debug builds")
                    } else {
                        val limits = setBluetoothLimits(payload)
                        JSONObject().put("ok", true).put("result", JSONObject().put("total", limits.total)
                            .put("max_accepted", limits.maxAccepted).put("max_dialled", limits.maxDialled))
                    }
                }
                "configure" -> {
                    // The raw editor can still name the keys that are always on: they are dropped.
                    val given = NodeSwitches.effective(payload)
                    val validation = native("validate", given)
                    if (!validation.optBoolean("ok")) return@submit validation.also {
                        lastMessage = it.optString("error", "Invalid settings")
                        completion?.invoke(it)
                    }
                    applySettings(given)
                }
                "delete_contact" -> deleteContactNow(payload.getString("contact"))
                "contact_card", "contact_parse", "verification_code", "mailbox_identity", "mailbox_invite_parse" ->
                    native(operation, payload)
                "mailbox_redeem" -> {
                    check(running) { "Start the network first" }
                    val card = payload.getString("card")
                    val parsed = native("mailbox_invite_parse", JSONObject().put("card", card))
                    if (!parsed.optBoolean("ok")) parsed
                    else {
                        val explicitLabels = payload.optJSONArray("labels")
                        val assigned = if (explicitLabels != null) emptyMap()
                            else MailboxLabels.initialLabelsForContacts(activeMailboxContacts())
                        val request = JSONObject().put("card", card)
                            .put("labels", explicitLabels ?: JSONArray(assigned.values.toList()))
                        // The node records which contact got which label.
                        if (assigned.isNotEmpty()) request.put("contact_labels", MailboxLabelStore.entriesJson(assigned))
                        native("mailbox_redeem", request)
                    }
                }
                // Photos (contract): `item_send` is a bridge operation of its own, not a `request` command.
                "item_send" -> native("item_send", payload)
                "mailbox_add_label", "mailbox_list_labels" -> {
                    check(running) { "Start the network first" }
                    native("request", JSONObject(payload.toString()).put("command", operation))
                }
                "mailbox_remove_label" -> {
                    check(running) { "Start the network first" }
                    // The node forgets the label's contact entry (and any pending removal) itself.
                    native("request", JSONObject(payload.toString()).put("command", operation))
                }
                "mailbox_leave" -> {
                    check(running) { "Start the network first" }
                    // The bridge leaves through the node, then deletes the mailbox key unless the
                    // Connection settings still use it. The node drops the contact-label map with the account.
                    native("mailbox_leave")
                }
                "mailbox_sync_labels" -> {
                    check(running) { "Start the network first" }
                    syncMailboxLabelsIfActive(requireRedeemed = true)
                }
                "queue_mailbox" -> {
                    val relay = payload.optJSONObject("relay") ?: activeMailboxRelay()
                        ?: error("Configure or redeem a mailbox relay first")
                    native("request", JSONObject(payload.toString()).put("command", operation).put("relay", relay))
                }
                "add_contact" -> addContact(payload.getString("public_key"))
                // Owner, 20 Dec 2026 (D-78): a contact connected over the internet is saved once active. Checked again here,
                // after any delete or block queued before it, so a withdrawn binding is never saved back.
                "save_internet_contact" -> saveInternetContact(payload.getString("public_key"))
                "contact_blocks" -> native("contact_blocks")
                "contact_block" -> {
                    // The node removes the contact's mailbox deposit label itself (now when the relay
                    // answers, otherwise in the background, also after a restart) and reports it in
                    // `mailbox_label_removed` / `mailbox_label_pending`.
                    native("contact_block", JSONObject().put("contact", payload.getString("contact")))
                }
                "contact_unblock" -> {
                    val contact = payload.getString("contact")
                    val res = native("contact_unblock", JSONObject().put("contact", contact))
                    // The name kept from a group for a blocked member who is no contact is not needed any more (E-66).
                    if (res.optBoolean("ok")) runCatching { GroupActionsNames.remember(app, contact, null) }
                    if (res.optBoolean("ok") && running) {
                        val sync = syncMailboxLabelsIfActive()
                        val result = res.optJSONObject("result")
                        if (sync.optBoolean("ok") && !sync.getJSONObject("result").optBoolean("skipped", false)) {
                            result?.put("mailbox_sync", sync.getJSONObject("result"))
                        } else if (!sync.optBoolean("ok")) {
                            result?.put("mailbox_label_sync_error", sync.optString("error"))
                        }
                    }
                    res
                }
                "send", "queue", "route", "outbox", "inbox", "cancel", "forget",
                "inbox_read", "inbox_forget", "inbox_forget_app", "feed_follow", "feed_unfollow", "feed_list", "feed_read" ->
                    native("request", JSONObject(payload.toString()).put("command", operation))
                "mailbox_drop_status", "mailbox_drop_set", "mailbox_drop_clear",
                "mailbox_drop_automatic", "mailbox_drop_retry", "mailbox_drop_manual_only" -> {
                    check(running) { ContactMailboxDrop.START_NETWORK }
                    native("request", JSONObject(payload.toString()).put("command", operation))
                }
                // E-7 part 2c on Android: the owner's group screens. Every one needs the running node, which owns the
                // group files. The owner `group_create` here is only for test fixtures; the UI uses submitChat.
                "groups_overview" -> { check(running) { "Start the network first" }; groupsOverview() }
                "group_detail" -> { check(running) { "Start the network first" }; groupDetail(payload.getString("group")) }
                "group_key_approve", "group_key_reject", "group_forget", "group_invite_import",
                "group_invite_accept", "group_invite_decline", "group_create", "group_leave", "group_remove", "group_promote" -> {
                    check(running) { "Start the network first" }
                    native("request", JSONObject(payload.toString()).put("command", operation))
                }
                // 0.3.23 search: one big page of one chat (up to 512 rows), the owner's own read only.
                "chat_texts" -> {
                    check(running) { "Start the network first" }
                    native("chat_texts", payload)
                }
                // Replies and reactions (0.3.23): the owner's own reaction, from the chat screen only.
                "reaction_set" -> {
                    check(running) { "Start the network first" }
                    native("reaction_set", payload)
                }
                // E-49: one whole personal chat, with its history and what still waits to be sent.
                "personal_forget" -> {
                    check(running) { "Start the network first" }
                    native("personal_forget", payload)
                }
                // Forward-secrecy restarts. With forward secrecy off the node answers `sessions` with nothing and
                // refuses the other three ("forward secrecy is not enabled").
                "sessions" -> {
                    check(running) { "Start the network first" }
                    refreshSessions(force = true)
                        ?: JSONObject().put("ok", true).put("result", JSONObject().put("forward_secrecy", false).put("sessions", JSONArray()))
                }
                "set_strict_restart", "approve_restart", "reject_restart" -> {
                    check(running) { "Start the network first" }
                    val contact = payload.getString("contact")
                    native("request", JSONObject(payload.toString()).put("command", operation)).also {
                        val answered = operation != "set_strict_restart" || !payload.getBoolean("strict")
                        if (it.optBoolean("ok") && answered) saveRestartState(restartState.answered(contact))
                        sessionsDirty = true
                        refreshSessions(force = true)
                    }
                }
                "dismiss_restart_notices" -> {
                    saveRestartState(restartState.dismissAll())
                    JSONObject().put("ok", true).put("result", JSONObject())
                }
                else -> JSONObject().put("ok", false).put("error", "Unknown operation")
            }
            val savedSettings = JSONObject(settings())
            lan.setEnabled(NodeSwitches.lanEnabled(running, savedSettings))
            syncWifiAware(savedSettings)
            syncWifiDirect(savedSettings)
            if (operation !in setOf("events", "status", "identity", "outbox", "inbox", "inbox_read",
                    "contact_card", "contact_parse", "verification_code", "mailbox_identity",
                    "mailbox_invite_parse", "mailbox_list_labels",
                    "mailbox_drop_status", "mailbox_drop_set", "mailbox_drop_clear",
                    "mailbox_drop_automatic", "mailbox_drop_retry", "mailbox_drop_manual_only",
                    "feed_list", "feed_read", "contact_ids", "contact_blocks", "sessions",
                    "dismiss_restart_notices", "apply_removed_apps", "groups_overview", "group_detail", "ble_trace",
                    "save_internet_contact", "reaction_set")) {
                lastMessage = if (response.optBoolean("ok")) {
                    when (operation) {
                        "send" -> "Delivered: recipient authenticated the message."
                        "queue", "queue_mailbox" -> "Saved in outbox; delivery will retry in the background."
                        "add_contact" -> "Contact added."
                        "contact_block" -> ContactBlocks.blockResultSummary(response.getJSONObject("result"))
                        "contact_unblock" -> ContactBlocks.unblockResultSummary(response.getJSONObject("result"))
                        "mailbox_redeem" -> "Mailbox invite redeemed."
                        "mailbox_add_label" -> "Mailbox deposit label added."
                        "mailbox_remove_label" -> "Mailbox deposit label removed."
                        "mailbox_leave" -> "Left the mailbox."
                        "mailbox_sync_labels" -> response.getJSONObject("result").let {
                            "Mailbox labels synced (${it.optInt("added")} added, ${it.optInt("removed")} removed)."
                        }
                        "archive_old_identity" -> response.getJSONObject("result").let {
                            app.getString(R.string.old_identity_archived, it.getString("folder")) +
                                it.optString("approvals_note").let { note -> if (note.isEmpty()) "" else " $note" }
                        }
                        "inbox_forget_app" -> response.getJSONObject("result").let {
                            "Deleted ${it.optInt("deleted")} saved messages for ${it.optString("channel")}."
                        }
                        "group_key_approve" -> "Key change approved for this group."
                        "group_key_reject" -> "Key change rejected for this group."
                        "group_forget" -> "Group forgotten."
                        "group_leave" -> "You left the group."
                        "group_remove" -> "Member removed from the group."
                        "group_promote" -> "Member made an admin."
                        "delete_contact" -> "Contact deleted."
                        "personal_forget" -> "Chat deleted."
                        "group_invite_import" -> GroupsUse.importResultText(response.getJSONObject("result"))
                        "group_invite_accept" -> "Invitation accepted. This device joins when the inviter confirms."
                        "group_invite_decline" -> "Invitation declined."
                        "group_create" -> "Group created."
                        "feed_follow" -> "Feed followed."
                        "feed_unfollow" -> "Feed unfollowed."
                        "set_strict_restart" -> if (payload.getBoolean("strict")) "Strict mode on for this contact."
                            else "Strict mode off for this contact."
                        "approve_restart" -> RestartWording.APPROVED_RESULT
                        "reject_restart" -> RestartWording.REJECTED_RESULT
                        "ble_limits" -> "Link numbers saved."
                        "central", "central_off", "central_on" ->
                            if (response.getJSONObject("result").optBoolean("enabled")) "Dialling other devices is on."
                            else "Dialling other devices is off."
                        else -> "$operation complete"
                    }
                } else response.optString("error", "Operation failed")
            }
            // Post-operation status/label reads are housekeeping: an exception there must not
            // turn a completed operation into a failure (which would stop PathweftService on start).
            if (response.optBoolean("ok")) when (operation) {
                "group_forget" -> runCatching { chats.forget(ChatKey(payload.getString("group"), true)) }
                // Chats and the chat read the group again: the person is no member any more, or one fewer is.
                "group_leave", "group_remove" -> runCatching { chats.changed() }
                "personal_forget" -> runCatching { chats.forget(ChatKey(payload.getString("contact"), false)) }
            }
            runCatching { refresh() }
            if (operation in LABEL_OPERATIONS) runCatching { refreshLabelCache() }
            response
        } catch (error: Exception) {
            lastMessage = error.message ?: "Operation failed"
            JSONObject().put("ok", false).put("error", lastMessage)
        }
        completion?.invoke(outcome)
        outcome
    }
}
