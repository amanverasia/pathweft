package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject

internal interface KeyValueStore {
    fun getString(key: String, default: String?): String?
    fun putString(key: String, value: String): Boolean
    fun putStrings(entries: Map<String, String>): Boolean
}

internal data class AppCaller(
    val packageName: String,
    val signers: List<String>,
    val installedAt: Long,
)

/**
 * [contacts] is null while the request is pending. [groups] is the owner's groups permission (D-39): off unless
 * the owner switched it on for an approved app.
 */
internal data class AppGrant(val caller: AppCaller, val contacts: List<String>?, val groups: Boolean = false)

internal data class AppAccessSummary(val pending: Int, val approved: Int)

/** Pure-Kotlin field and response contract for `AppAccessProvider`. */
internal object AppAccessProtocol {
    const val MAX_FIELD_UTF8_BYTES = 512
    const val MIN_LIFETIME_MS = 1_000L
    const val MAX_LIFETIME_MS = 7L * 24 * 60 * 60 * 1000
    const val MIN_HOPS = 1
    const val MAX_HOPS = 8
    /** The app protocol's major version (E-17, D-7). Within a major version a change only adds. */
    const val PROTOCOL_VERSION = 1
    /** `preview` until groups (E-7) and wake (E-8) are built, then `stable`. */
    const val PROTOCOL_STATUS = "preview"
    /**
     * The features this provider supports, one per group of operations (docs/app-protocol.md). It
     * is the desktop list in `pathweft_node::APP_FEATURES` plus `contacts`, which only Android has.
     * A Rust test in `pathweft-android` checks the two lists agree. Add a feature to both, to
     * [featureMethods] and to the document together.
     */
    val FEATURES = listOf("send", "queue", "outbox_cancel", "outbox_forget", "inbox", "groups", "contacts")
    /** Methods every provider has, so an app can always ask for the status and the features. */
    val BASE_METHODS = setOf("request_access", "access_status")
    /**
     * The channel of the groups in the built-in chat. A group tells it to every member's phone, so it never changes and
     * is the same in all builds, whatever the package name of a build is.
     */
    const val CHAT_CHANNEL = "com.pathweft.app"
    private val channelName = Regex("[a-z][a-z0-9_]*(\\.[a-z][a-z0-9_]*)+")
    private val nodeIdPattern = Regex("[0-9a-f]{64}")
    /** Fields that hold a node, group or group message id: always 64 lowercase hex digits. */
    private val hexFields = setOf("source", "group", "contact", "target_msg_id")

    fun isValidChannelName(name: String): Boolean = name.length <= 64 && channelName.matches(name)

    /**
     * May an app with this package name have a channel? A test build of Pathweft can be on one phone with the app that
     * has the name of the built-in chat. That app must not get the chat's groups, and they stay when it is uninstalled.
     */
    fun isAppChannel(name: String): Boolean = name != CHAT_CHANNEL && isValidChannelName(name)

    fun isValidNodeId(id: String): Boolean = nodeIdPattern.matches(id)

    /** The methods an app may call once it sees [feature] in `access_status`. */
    fun featureMethods(feature: String): Set<String> = when (feature) {
        "send" -> setOf("send")
        "queue" -> setOf("queue", "outbox")
        "outbox_cancel" -> setOf("outbox_cancel")
        "outbox_forget" -> setOf("outbox_forget")
        "inbox" -> setOf("inbox", "inbox_read", "inbox_forget")
        "groups" -> GROUP_METHODS
        "contacts" -> setOf("contacts")
        else -> error("Unknown app feature")
    }

    /**
     * Group operations (D-6, D-17, D-39), all under the feature `groups` (E-17). Each needs approval and the owner's
     * Groups switch, and reaches only groups of the app's own package. A Rust test in `pathweft-android` checks that
     * the node takes every one of them.
     */
    val GROUP_METHODS = setOf("group_status", "group_create", "group_add", "group_messages", "group_message_read",
        "group_message_forget", "group_send", "group_retract", "group_outbox", "group_outbox_cancel",
        "group_outbox_forget")

    fun expectedFields(method: String): Set<String> = when (method) {
        "request_access", "access_status", "contacts", "inbox", "outbox", "group_status" -> emptySet()
        "send", "queue" -> setOf("to", "message")
        // D-16: an app cancels or forgets one of its own queued sends by message id.
        "inbox_read", "inbox_forget", "outbox_cancel", "outbox_forget" -> setOf("message_id")
        "group_create" -> setOf("name")
        "group_add" -> setOf("group", "contact")
        "group_messages", "group_outbox" -> setOf("group")
        "group_message_read", "group_message_forget", "group_outbox_cancel", "group_outbox_forget" ->
            setOf("group", "message_id")
        "group_send" -> setOf("group", "text")
        "group_retract" -> setOf("group", "target_msg_id")
        else -> error("Unknown app operation")
    }

    /** Fields an app may add. `source` names the sender when two senders used one message id (S-21). */
    fun optionalFields(method: String): Set<String> = when (method) {
        "queue", "group_send", "group_retract" -> setOf("lifetime_ms", "hops")
        "inbox_read", "inbox_forget" -> setOf("source")
        // Where the next page begins; the node gives it as `next_start`.
        "group_status", "group_messages", "group_outbox" -> setOf("start")
        else -> emptySet()
    }

    fun validateFields(
        method: String,
        providedKeys: Set<String>,
        reader: (String) -> Any?,
    ): JSONObject {
        val required = expectedFields(method)
        val optional = optionalFields(method)
        require(providedKeys.containsAll(required) && (providedKeys - required).all { it in optional }) {
            "Invalid app request fields"
        }
        val fields = required + (providedKeys intersect optional)
        val request = JSONObject().put("command", method)
        for (field in fields) {
            val raw = requireNotNull(reader(field)) { "Invalid app request field" }
            when (field) {
                "lifetime_ms" -> {
                    val value = when (raw) {
                        is Long -> raw
                        is Int -> raw.toLong()
                        else -> throw IllegalArgumentException("Invalid app request field")
                    }
                    require(value in MIN_LIFETIME_MS..MAX_LIFETIME_MS) {
                        "App request lifetime_ms is out of range"
                    }
                    request.put(field, value)
                }
                "start" -> {
                    val value = when (raw) {
                        is Int -> raw.toLong()
                        is Long -> raw
                        else -> throw IllegalArgumentException("Invalid app request field")
                    }
                    require(value >= 0) { "App request start is out of range" }
                    request.put(field, value)
                }
                "hops" -> {
                    val value = when (raw) {
                        is Int -> raw.toLong()
                        is Long -> raw
                        else -> throw IllegalArgumentException("Invalid app request field")
                    }
                    require(value in MIN_HOPS.toLong()..MAX_HOPS.toLong()) {
                        "App request hops is out of range"
                    }
                    request.put(field, value.toInt())
                }
                else -> {
                    val value = raw as? String
                        ?: throw IllegalArgumentException("Invalid app request field")
                    require(value.toByteArray(Charsets.UTF_8).size <= MAX_FIELD_UTF8_BYTES) {
                        "App request field is too long"
                    }
                    // A group message id is a hash in hex. The other message ids are UUIDs, which the node checks.
                    if (field in hexFields || field == "message_id" && method in GROUP_METHODS) {
                        require(isValidNodeId(value)) { "Invalid app request field" }
                    }
                    request.put(field, value)
                }
            }
        }
        return request
    }

    fun statusResponse(grant: AppGrant?): JSONObject {
        val status = when {
            grant == null -> "none"
            grant.contacts == null -> "pending"
            else -> "approved"
        }
        // E-17: the protocol fields are added next to `status`; nothing existing changes.
        return JSONObject().put("ok", true).put("result", JSONObject().put("status", status)
            .put("protocol_version", PROTOCOL_VERSION)
            .put("protocol_status", PROTOCOL_STATUS)
            .put("features", JSONArray(FEATURES)))
    }

    /**
     * The contacts an app may use. Contacts the owner blocked are left out, so an app cannot tell a
     * blocked contact from one it was never granted (D-18 review).
     */
    fun contactsResponse(grant: AppGrant?, blocked: Set<String> = emptySet()): JSONObject {
        val contacts = grant?.contacts
            ?: return JSONObject().put("ok", false).put("error", "App access is not approved")
        return JSONObject().put("ok", true)
            .put("result", JSONObject().put("contacts", JSONArray(contacts.filter { it !in blocked })))
    }
}

/** Platform-independent serialized registry backing Android app-access grants. */
internal class AppAccessRegistry {
    private var failed = false

    private fun load(store: KeyValueStore): JSONObject {
        check(!failed) { STORAGE_FAILED }
        return JSONObject(store.getString(RECORDS, "{}")!!)
    }

    private fun save(
        store: KeyValueStore,
        records: JSONObject,
        revoked: Map<String, Long> = revoked(store),
        cancel: String? = null,
    ) {
        val rows = revoked.map { (name, installedAt) -> JSONArray(listOf(name, installedAt)) }
        val changes = mutableMapOf(RECORDS to records.toString(), REVOKED to JSONArray(rows).toString())
        if (cancel != null) changes[CANCELS] = JSONArray(pendingCancels(store) + cancel).toString()
        if (!store.putStrings(changes)) {
            failed = true
            error(STORAGE_FAILED)
        }
    }

    /**
     * When the revoked apps were installed, oldest first. Their messages stay until they are uninstalled, and Android
     * does not report every uninstall, so this is what tells a later installation of the same name apart.
     */
    private fun revoked(store: KeyValueStore): Map<String, Long> {
        val rows = JSONArray(store.getString(REVOKED, "[]")!!)
        return List(rows.length(), rows::getJSONArray).associate { it.getString(0) to it.getLong(1) }
    }

    private fun strings(array: JSONArray): List<String> = List(array.length(), array::getString)

    private fun record(name: String, value: JSONObject): AppGrant = AppGrant(
        AppCaller(name, strings(value.getJSONArray("signers")), value.getLong("installed_at")),
        value.optJSONArray("contacts")?.let(::strings),
        value.optBoolean("groups", false),
    )

    @Synchronized fun list(store: KeyValueStore): List<AppGrant> {
        val records = load(store)
        return records.keys().asSequence().sorted().map { record(it, records.getJSONObject(it)) }.toList()
    }

    @Synchronized fun grant(store: KeyValueStore, caller: AppCaller): AppGrant? =
        load(store).optJSONObject(caller.packageName)?.let { record(caller.packageName, it) }
            ?.takeIf { it.caller == caller }

    /**
     * Returns true only when the owner has a new request to review. A record from an earlier installation, also one
     * the owner revoked, means that Android removed that app and has not told Pathweft, or not yet. [removed] then
     * notes that what was kept for it must go. If the note cannot be saved, the old record stays and the next request
     * notices it again. An app updated in place keeps its first install time, so a new signing key alone does not
     * count.
     */
    @Synchronized fun request(store: KeyValueStore, caller: AppCaller, removed: () -> Unit): Boolean {
        val records = load(store)
        val existing = records.optJSONObject(caller.packageName)?.let { record(caller.packageName, it).caller }
        if (existing == caller) return false
        check(existing != null || records.length() < MAX_APPS) { "Pathweft's app request list is full" }
        val revoked = revoked(store)
        val installedBefore = existing?.installedAt ?: revoked[caller.packageName]
        if (installedBefore != null && installedBefore != caller.installedAt) removed()
        records.put(
            caller.packageName,
            JSONObject().put("signers", JSONArray(caller.signers)).put("installed_at", caller.installedAt),
        )
        save(store, records, revoked - caller.packageName)
        return true
    }

    @Synchronized fun approve(
        store: KeyValueStore,
        caller: AppCaller,
        contacts: List<String>,
        verifyInstalled: (String) -> AppCaller,
    ) {
        require(contacts.size <= MAX_CONTACTS && contacts.distinct() == contacts) {
            "Choose up to $MAX_CONTACTS contacts"
        }
        require(contacts.all(AppAccessProtocol::isValidNodeId)) { "Invalid contact ID" }
        val records = load(store)
        val value = current(records, caller)
        check(verifyInstalled(caller.packageName) == caller) {
            "This app changed. Ask it to request access again."
        }
        value.put("contacts", JSONArray(contacts))
        save(store, records)
    }

    /**
     * Sets or clears the groups permission of an approved app (D-39). A pending request has no grant to put it on,
     * and a caller that no longer matches the saved request is refused. It is left out of the saved record while
     * off, so a registry that never used it keeps its earlier layout. Approving again keeps it, and revoking the
     * app removes the whole record, so a new request starts with it off.
     */
    @Synchronized fun setGroups(store: KeyValueStore, caller: AppCaller, enabled: Boolean) {
        val records = load(store)
        val value = current(records, caller)
        check(value.has("contacts")) { "Approve this app before changing its groups permission." }
        if (enabled) value.put("groups", true) else value.remove("groups")
        save(store, records)
    }

    /**
     * A new identity has new node IDs, so approvals made for the old identity can never match a contact.
     * They are set aside under their own key (never deleted); apps ask again and the owner approves again.
     */
    @Synchronized fun setAsideForOldIdentity(store: KeyValueStore, folder: String) {
        val current = load(store)
        if (current.length() == 0) return
        if (!store.putStrings(mapOf("set_aside_$folder" to current.toString(), RECORDS to "{}"))) {
            failed = true
            error(STORAGE_FAILED)
        }
    }

    @Synchronized fun revoke(store: KeyValueStore, caller: AppCaller) {
        val records = load(store)
        val approved = current(records, caller).has("contacts")
        records.remove(caller.packageName)
        val revoked = revoked(store) - caller.packageName + (caller.packageName to caller.installedAt)
        save(store, records, revoked.entries.toList().takeLast(MAX_REVOKED).associate { it.toPair() },
            caller.packageName.takeIf { approved })
    }

    @Synchronized fun pendingCancels(store: KeyValueStore): Set<String> {
        check(!failed) { STORAGE_FAILED }
        return strings(JSONArray(store.getString(CANCELS, "[]")!!)).toSet()
    }

    /** Only the node worker drains these. No new queue can run until the acknowledgement is durable. */
    @Synchronized fun cancelWaiting(store: KeyValueStore, name: String, cancel: () -> Boolean): Boolean {
        val pending = pendingCancels(store)
        if (name !in pending) return true
        if (!cancel()) return false
        if (!store.putString(CANCELS, JSONArray(pending - name).toString())) {
            // SharedPreferences may already show the change in memory. Fail closed until restart.
            failed = true
            error(STORAGE_FAILED)
        }
        return true
    }

    /**
     * Order the final grant check and local save with revoke, including a revoke followed by approval.
     * The monitor is held across [save] (the native queue); never add a network wait inside it.
     */
    @Synchronized fun queue(store: KeyValueStore, name: String, save: () -> JSONObject): JSONObject {
        if (name in pendingCancels(store)) return JSONObject().put("ok", false)
            .put("error", "Pathweft is still clearing what this app left earlier. Try again.")
        return save()
    }

    /**
     * Android reported this package removed. [removed] notes that what was kept for it must go, and its approval
     * ends. [installed] is the app that has the name now, if any: the report can come late. A record of that newer
     * installation stays, and once the owner has approved it, also if it was revoked since, what is kept is its own
     * and nothing is cleaned up. If the note cannot be saved, the old record stays too, so that a new installation's
     * request notices it. That request also decides when the records cannot be read and the name is in use now.
     */
    @Synchronized fun forgetUninstalled(
        store: KeyValueStore,
        name: String,
        installed: AppCaller?,
        removed: () -> Unit,
    ) {
        val records = try { load(store) } catch (failure: Exception) {
            if (installed == null) removed()
            throw failure
        }
        val saved = records.optJSONObject(name)?.let { record(name, it) }
        val revoked = revoked(store)
        val recorded = saved?.caller?.installedAt ?: revoked[name]
        val newer = recorded != null && recorded == installed?.installedAt
        if (newer && (saved == null || saved.contacts != null)) return
        removed()
        if (newer || recorded == null) return
        records.remove(name)
        save(store, records, revoked - name)
    }

    /**
     * A contact was deleted (E-66, D-62): no app keeps access to it, so it leaves every grant, also the grant of an app
     * that is not installed any more. Adding the contact again later does not give it back; the owner approves again.
     * Returns how many apps lost it. Nothing is saved when no grant named it.
     */
    @Synchronized fun removeContact(store: KeyValueStore, contact: String): Int {
        val records = load(store)
        var changed = 0
        for (name in records.keys().asSequence().toList()) {
            val value = records.getJSONObject(name)
            val contacts = value.optJSONArray("contacts") ?: continue
            val kept = strings(contacts).filter { it != contact }
            if (kept.size == contacts.length()) continue
            value.put("contacts", JSONArray(kept))
            changed++
        }
        if (changed > 0) save(store, records)
        return changed
    }

    private fun current(records: JSONObject, caller: AppCaller): JSONObject {
        val value = records.optJSONObject(caller.packageName)
        check(value != null && record(caller.packageName, value).caller == caller) {
            "This request changed. Open it again."
        }
        return value
    }

    companion object {
        const val MAX_CONTACTS = 32
        const val MAX_APPS = 16
        const val RECORDS = "records"
        private const val CANCELS = "revoke_cancels"
        const val REVOKED = "revoked"
        const val MAX_REVOKED = 64
        private const val STORAGE_FAILED = "App access storage failed. Restart Pathweft and try again."

        fun summarize(grants: List<AppGrant>): AppAccessSummary {
            var pending = 0
            var approved = 0
            for (grant in grants) {
                if (grant.contacts == null) pending++ else approved++
            }
            return AppAccessSummary(pending, approved)
        }

        fun sortForDisplay(grants: List<AppGrant>): List<AppGrant> =
            grants.sortedWith(compareBy<AppGrant>({ it.contacts != null }, { it.caller.packageName }))
    }
}
