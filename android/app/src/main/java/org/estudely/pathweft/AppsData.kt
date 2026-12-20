package org.estudely.pathweft

import android.app.Activity
import android.content.pm.PackageManager
import android.os.SystemClock
import android.text.format.DateFormat
import org.json.JSONArray
import org.json.JSONObject
import java.time.ZoneId
import java.util.Locale
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.RejectedExecutionException

/**
 * What the Apps screens read, and when: the registry and the names Android gives the apps on the phone, every time the
 * screen ticks; the owner's people when they or their names change; and what the node keeps for each app (messages,
 * waiting sends, groups) every [NODE_MS] while the network runs, one request at a time on the node's worker. Nothing
 * is asked of the node while the screen is not in front, and an answer that comes after it left is dropped. A part
 * that could not be read (a busy worker, say) keeps what was read before. [changed] runs on the main thread when
 * something new arrived.
 */
internal class AppsData(private val activity: Activity, private val changed: () -> Unit) {
    private var grants: List<AppGrant>? = null
    private var grantsError: String? = null
    private var grantsRead = false
    private var labels: Map<String, String> = emptyMap()
    private val looked = HashSet<String>()
    private var people: List<AppsPerson>? = null
    private var peopleProblem: String? = null
    private var peopleKey: String? = null
    private var peopleRetryAt = 0L
    private var node = AppsNode()
    private var nodeAt = 0L
    private var loadingNode = false
    /** Something changed on the node while a read ran: that read may be from before, so it is read again. */
    private var readAgain = false
    private var running = false
    private var active = false
    /**
     * Grows whenever the screen comes to the front or leaves it; an answer that belongs to an earlier one is dropped,
     * and a read stops between its requests. Read on the node's worker too.
     */
    @Volatile private var generation = 0

    fun input(): AppsInput = AppsInput(grants, grantsError, labels, people, running, node, System.currentTimeMillis(),
        NetworkTimes(ZoneId.systemDefault(), Locale.getDefault(), DateFormat.is24HourFormat(activity)), peopleProblem)

    fun resume() {
        generation++
        active = true
        loadingNode = false
        readAgain = false
        nodeAt = 0
        peopleKey = null
        // An app may have been updated with another name meanwhile.
        looked.clear()
        labels = emptyMap()
        tick()
    }

    fun pause() {
        generation++
        active = false
        loadingNode = false
        readAgain = false
    }

    /**
     * Reads what is due. With [now] the node is asked again at once, after the owner changed something there; a read
     * that is running then is dropped when it ends and made again. Does nothing while the screen is not in front.
     */
    fun tick(now: Boolean = false) {
        if (!active) return
        val time = SystemClock.elapsedRealtime()
        var fresh = readGrants()
        if (NodeController.running != running) {
            running = NodeController.running
            node = AppsNode()
            nodeAt = 0
            fresh = true
        }
        val key = NodeController.contactSettings() + ContactNames.read(activity)
        if (key != peopleKey && time >= peopleRetryAt) { peopleKey = key; readPeople() }
        if (now && loadingNode) readAgain = true
        if (running && !loadingNode && (now || time - nodeAt >= NODE_MS)) readNode()
        if (fresh) changed()
    }

    /** True when the registry says something else than before. */
    private fun readGrants(): Boolean {
        val (read, error) = try { AppAccess.list(activity) to null } catch (failure: Exception) {
            null to (failure.message ?: "")
        }
        if (grantsRead && read == grants && error == grantsError) return false
        grantsRead = true
        grants = read
        grantsError = error
        lookUpLabels()
        return true
    }

    /** The names Android gives the apps of the registry and of what the node keeps; looked up once per visit. */
    private fun lookUpLabels() {
        val names = grants.orEmpty().map { it.caller.packageName } + node.shares.orEmpty().map { it.channel } +
            node.groups.orEmpty().map { it.channel }
        val missing = names.filter { it != AppAccessProtocol.CHAT_CHANNEL && looked.add(it) }
        if (missing.isEmpty()) return
        val found = HashMap(labels)
        for (name in missing) {
            try {
                val info = activity.packageManager.getApplicationInfo(name, 0)
                found[name] = activity.packageManager.getApplicationLabel(info).toString()
            } catch (_: PackageManager.NameNotFoundException) { }
              catch (_: RuntimeException) { }
        }
        labels = found
    }

    /**
     * The owner's people: their node IDs from the bridge (also a saved contact it refuses, and why), the names they were
     * given, and who is blocked.
     */
    private fun readPeople() {
        val seq = generation
        // Whatever goes wrong, the same read is tried again soon, and nothing is shown that was not read.
        fun failed() = activity.runOnUiThread {
            if (seq == generation) { peopleKey = null; peopleRetryAt = SystemClock.elapsedRealtime() + RETRY_MS }
        }
        val keys = try { JSONObject(NodeController.contactSettings()).optJSONArray("contacts") ?: JSONArray() } catch (_: Exception) { JSONArray() }
        val names = ContactNames.read(activity)
        try {
            NodeController.submit("contact_ids", JSONObject().put("keys", keys)) { ids ->
                if (!ids.optBoolean("ok") || seq != generation) return@submit failed()
                try {
                    NodeController.submit("contact_blocks") { blocks ->
                        if (!blocks.optBoolean("ok")) return@submit failed()
                        val (read, problem) = AppsReplies.people(ids.optJSONObject("result") ?: JSONObject(), names,
                            ContactBlocks.parseBlockedIds(blocks))
                        activity.runOnUiThread {
                            if (seq != generation || activity.isFinishing || activity.isDestroyed) return@runOnUiThread
                            people = read
                            peopleProblem = problem
                            changed()
                        }
                    }
                } catch (_: RejectedExecutionException) { failed() }
            }
        } catch (_: RejectedExecutionException) { failed() }
    }

    /** One after the other on the node's worker: the inbox shares, the waiting sends, the groups and their channels. */
    private fun readNode() {
        val seq = generation
        loadingNode = true
        nodeAt = SystemClock.elapsedRealtime()
        fun ok(reply: JSONObject) = reply.takeIf { it.optBoolean("ok") }?.optJSONObject("result")
        NodeController.ask("inbox") { inbox ->
            if (seq != generation) return@ask
            NodeController.ask("outbox") { outbox ->
                if (seq != generation) return@ask
                NodeController.askAll("group_list", JSONObject(), "groups") { list ->
                    if (seq != generation) return@askAll
                    val listed = ok(list)
                    learnChannels(seq, listed?.let(AppsReplies::groupIds).orEmpty()) {
                        val inboxResult = ok(inbox)
                        // Null where the node did not answer; what was known stays then.
                        val read = AppsNode(
                            inboxResult?.let(AppInboxUse::shares),
                            inboxResult?.let(AppInboxUse::limits),
                            ok(outbox)?.let(AppsReplies::waiting),
                            listed?.let { AppsReplies.groups(it, channels) },
                        )
                        activity.runOnUiThread { finished(seq, read) }
                    }
                }
            }
        }
    }

    private fun finished(seq: Int, read: AppsNode) {
        if (seq != generation || activity.isFinishing || activity.isDestroyed) return
        loadingNode = false
        if (!running) return
        // Something changed meanwhile, and this read may be from before it: it is dropped and made again.
        if (readAgain) {
            readAgain = false
            readNode()
            return
        }
        node = AppsNode(read.shares ?: node.shares, read.limits ?: node.limits, read.waiting ?: node.waiting,
            read.groups ?: node.groups)
        lookUpLabels()
        changed()
    }

    /** The channel of each group not seen before, from its `group show`, one group after the other. */
    private fun learnChannels(seq: Int, groups: List<String>, done: () -> Unit) {
        val missing = groups.filter { !channels.containsKey(it) }
        fun next(index: Int) {
            if (seq != generation) return
            if (index >= missing.size) return done()
            NodeController.ask("group_show", JSONObject().put("group", missing[index])) { reply ->
                reply.takeIf { it.optBoolean("ok") }?.optJSONObject("result")?.let(AppsReplies::channel)
                    ?.let { channels[missing[index]] = it }
                next(index + 1)
            }
        }
        next(0)
    }

    companion object {
        /** How often what the node keeps is read again while the screen is in front. */
        const val NODE_MS = 10_000L
        private const val RETRY_MS = 2_000L
        /** A group's channel is signed into the group when it is made and never changes, so it is learnt only once. */
        private val channels = ConcurrentHashMap<String, String>()
    }
}
