package org.estudely.pathweft.client

import android.content.Context
import android.content.Intent
import org.json.JSONObject
import java.util.concurrent.Executor

/**
 * The main-thread refusal, as its own type so [PathweftClient.callAsync] can tell it apart
 * from an [IllegalStateException] the app's own block throws. Apps see it as the
 * [IllegalStateException] it is.
 */
internal class PathweftMainThreadException(message: String) : IllegalStateException(message)

/**
 * The raw provider call, one request: a method name and its fields (`String`, `Int` or `Long`
 * values), answered with the provider's JSON envelope text, or null when it did not answer.
 * Apps normally use [PathweftClient.create]; this seam exists for tests and fakes.
 */
fun interface PathweftTransport {
    fun call(method: String, fields: Map<String, Any>): String?
}

/** Whether the installed app at a Pathweft package name is the real Pathweft. */
sealed class ProviderCheck {
    /** [packageName] and [authority] name the trusted provider; [signerSha256Hex] are its signers. */
    data class Trusted(
        val packageName: String,
        val authority: String,
        val signerSha256Hex: Set<String>,
    ) : ProviderCheck()

    data class Rejected(val error: PathweftError) : ProviderCheck()
}

fun interface PathweftProviderVerifier {
    fun check(): ProviderCheck
}

/**
 * Which Pathweft builds this client will talk to. By default only the release app signed with
 * the release key. A debug app may also allow the debug builds of Pathweft: pin their signer
 * with [debugSignerSha256Hex] (the SHA-256 fingerprint of the key the debug build was signed
 * with); leave it empty only for local development on a device you control, where any signer
 * of a debug package is accepted. Never ship the empty form.
 *
 * If Pathweft one day rotates its release signing key, this library must be updated with the
 * new fingerprint before it can talk to the new builds; until then it will refuse them as
 * [PathweftError.Kind.INVALID_PROVIDER].
 */
data class PathweftClientOptions(
    val allowDebugBuild: Boolean = false,
    val debugSignerSha256Hex: Set<String> = emptySet(),
    val releaseSignerSha256Hex: Set<String> = setOf(RELEASE_SIGNER_SHA256_HEX),
    /**
     * Name exactly one package to talk to (for tests: e.g. Pathweft's approval-test build),
     * instead of trying release first and then the debug builds. The signer and provider-owner
     * checks still apply in full for that package; this only narrows where to look.
     */
    val allowedPackage: String? = null,
)

/**
 * A thin, blocking client for the Pathweft app provider on the same phone (docs/app-protocol.md).
 *
 * Every call refuses to run on the main thread (it throws [IllegalStateException] there) and
 * otherwise returns a [PathweftResult]: the provider's refusal, a busy or timed-out answer, a
 * missing or impostor Pathweft and an old protocol all become typed errors instead of
 * exceptions. Call from a background thread; use [callAsync] when that is awkward (its answer
 * arrives on the executor's thread).
 *
 * Retrying after a timeout: only [PathweftError.Kind.BUSY] proves that nothing was sent. After
 * [PathweftError.Kind.TIMED_OUT] on `send`, `queue` or `groupSend` the message may still go
 * out, so check `outbox()` or `groupOutbox()` before sending again.
 *
 * Before every operation the client checks that the provider is the real Pathweft (package
 * and signing certificate), that the protocol is version 1, and that the feature for the
 * operation is listed. The answer to `access_status` is cached for those checks; calling
 * [accessStatus] again refreshes it.
 */
class PathweftClient(
    private val transport: PathweftTransport,
    private val verifier: PathweftProviderVerifier,
    private val isMainThread: () -> Boolean = { false },
    private val launchIntentProvider: () -> Intent? = { null },
) {
    @Volatile
    private var lastStatus: AccessStatusInfo? = null

    companion object {
        const val MAX_TEXT_UTF8_BYTES = 512
        const val MIN_LIFETIME_MS = 1_000L
        const val MAX_LIFETIME_MS = 604_800_000L
        const val MIN_HOPS = 1
        const val MAX_HOPS = 8

        /** The client for this app on this phone. [options] decides which Pathweft builds are trusted. */
        fun create(context: Context, options: PathweftClientOptions = PathweftClientOptions()): PathweftClient {
            val appContext = context.applicationContext
            val androidVerifier = AndroidPathweftVerifier(appContext, options)
            val androidTransport = AndroidPathweftTransport(appContext, androidVerifier)
            return PathweftClient(
                transport = androidTransport,
                verifier = androidVerifier,
                isMainThread = { androidIsMainThread() },
                launchIntentProvider = {
                    val check = androidVerifier.check()
                    val packageName = (check as? ProviderCheck.Trusted)?.packageName ?: RELEASE_PACKAGE
                    appContext.packageManager.getLaunchIntentForPackage(packageName)
                },
            )
        }
    }

    /**
     * Runs [block] (any client call) on [executor] and delivers its result to [onResult] —
     * on the executor's thread, not the main thread, so hop with `runOnUiThread` (or your
     * framework's equivalent) before touching views. Calling this from the main thread (a
     * click handler, `onCreate`) is the normal use and is fine; only [block] itself must not
     * run on the main thread.
     *
     * Exceptions from [block] itself: a main-thread refusal (a main-thread executor) is
     * rethrown loudly as [IllegalStateException] and [onResult] does not run. Any other
     * exception the block throws — including one of the app's own — becomes a
     * [PathweftError.Kind.REFUSED] result delivered to [onResult]: an app bug then looks like
     * a Pathweft refusal, so its message is the exception's message, or (when it has none) its
     * simple class name. An [InterruptedException] additionally restores the thread's
     * interrupt flag before the REFUSED result is delivered.
     */
    fun <T> callAsync(
        executor: Executor,
        onResult: (PathweftResult<T>) -> Unit,
        block: () -> PathweftResult<T>,
    ) {
        executor.execute {
            val result = try {
                block()
            } catch (error: PathweftMainThreadException) {
                throw error
            } catch (error: InterruptedException) {
                Thread.currentThread().interrupt()
                PathweftResult.Err(PathweftError(PathweftError.Kind.REFUSED, error.refusedMessage()))
            } catch (error: Exception) {
                PathweftResult.Err(PathweftError(PathweftError.Kind.REFUSED, error.refusedMessage()))
            }
            onResult(result)
        }
    }

    private fun Exception.refusedMessage(): String =
        message?.takeIf { it.isNotBlank() } ?: javaClass.simpleName

    /** The trusted provider on this phone, or why there is none. Says nothing about approval. */
    fun providerInfo(): PathweftResult<ProviderCheck.Trusted> {
        refuseMainThread()
        return when (val check = verifier.check()) {
            is ProviderCheck.Trusted -> PathweftResult.Ok(check)
            is ProviderCheck.Rejected -> PathweftResult.Err(check.error)
        }
    }

    /** An intent that opens Pathweft (for the approval screen), or null when it is not installed. */
    fun openPathweftIntent(): Intent? = launchIntentProvider()

    fun accessStatus(): PathweftResult<AccessStatusInfo> = statusCall("access_status")

    /** Asks the owner for access (the first time only) and answers like [accessStatus]. */
    fun requestAccess(): PathweftResult<AccessStatusInfo> = statusCall("request_access")

    fun contacts(): PathweftResult<List<String>> =
        call("contacts", emptyMap(), "contacts") { PathweftParsing.contacts(it) }

    fun send(to: String, message: String): PathweftResult<SendReceipt> {
        refuseMainThread()
        validateNodeId(to)?.let { return it }
        validateText(message, "message")?.let { return it }
        return call("send", mapOf("to" to to, "message" to message), "send") { PathweftParsing.sendReceipt(it) }
    }

    fun queue(to: String, message: String, lifetimeMs: Long? = null, hops: Int? = null): PathweftResult<OutboxEntry> {
        refuseMainThread()
        validateNodeId(to)?.let { return it }
        validateText(message, "message")?.let { return it }
        validateLifetimeAndHops(lifetimeMs, hops)?.let { return it }
        val fields = queueFields(mapOf("to" to to, "message" to message), lifetimeMs, hops)
        return call("queue", fields, "queue") { PathweftParsing.outboxEntry(it) }
    }

    fun outbox(): PathweftResult<List<OutboxEntry>> =
        call("outbox", emptyMap(), "queue") { PathweftParsing.outboxList(it) }

    fun outboxCancel(messageId: String): PathweftResult<OutboxEntry> {
        refuseMainThread()
        validateUuid(messageId)?.let { return it }
        return call("outbox_cancel", mapOf("message_id" to messageId), "outbox_cancel") { PathweftParsing.outboxEntry(it) }
    }

    fun outboxForget(messageId: String): PathweftResult<String> {
        refuseMainThread()
        validateUuid(messageId)?.let { return it }
        return call("outbox_forget", mapOf("message_id" to messageId), "outbox_forget") { PathweftParsing.forgottenId(it) }
    }

    fun inbox(): PathweftResult<InboxPage> =
        call("inbox", emptyMap(), "inbox") { PathweftParsing.inboxPage(it) }

    /** [source] names the sender; pass it only when two senders used [messageId]. */
    fun inboxRead(messageId: String, source: String? = null): PathweftResult<InboxMessage> {
        refuseMainThread()
        validateUuid(messageId)?.let { return it }
        if (source != null) validateNodeId(source)?.let { return it }
        val fields = if (source == null) mapOf("message_id" to messageId) else mapOf("message_id" to messageId, "source" to source)
        return call("inbox_read", fields, "inbox") { PathweftParsing.inboxRead(it) }
    }

    fun inboxForget(messageId: String, source: String? = null): PathweftResult<String> {
        refuseMainThread()
        validateUuid(messageId)?.let { return it }
        if (source != null) validateNodeId(source)?.let { return it }
        val fields = if (source == null) mapOf("message_id" to messageId) else mapOf("message_id" to messageId, "source" to source)
        return call("inbox_forget", fields, "inbox") { PathweftParsing.forgottenId(it) }
    }

    // Groups. Every group call also needs the owner's separate Groups switch for this app;
    // without it Pathweft refuses with a message naming the switch (kind REFUSED).

    fun groupStatus(start: Long? = null): PathweftResult<GroupStatusPage> {
        refuseMainThread()
        validateStart(start)?.let { return it }
        val fields = if (start == null) emptyMap() else mapOf("start" to start)
        return call("group_status", fields, "groups") { PathweftParsing.groupStatus(it) }
    }

    fun groupCreate(name: String): PathweftResult<String> {
        refuseMainThread()
        if (name.isEmpty() || name.toByteArray(Charsets.UTF_8).size > MAX_TEXT_UTF8_BYTES) {
            return invalidRequest("Group name must be 1 to $MAX_TEXT_UTF8_BYTES UTF-8 bytes")
        }
        return call("group_create", mapOf("name" to name), "groups") { PathweftParsing.groupId(it) }
    }

    fun groupAdd(group: String, contact: String): PathweftResult<Boolean> {
        refuseMainThread()
        validateNodeId(group, "group")?.let { return it }
        validateNodeId(contact, "contact")?.let { return it }
        return call("group_add", mapOf("group" to group, "contact" to contact), "groups") { PathweftParsing.invited(it) }
    }

    fun groupMessages(group: String, start: Long? = null): PathweftResult<GroupMessagesPage> {
        refuseMainThread()
        validateNodeId(group, "group")?.let { return it }
        validateStart(start)?.let { return it }
        val fields = if (start == null) mapOf("group" to group) else mapOf("group" to group, "start" to start)
        return call("group_messages", fields, "groups") { PathweftParsing.groupMessages(it) }
    }

    fun groupMessageRead(group: String, messageId: String): PathweftResult<GroupMessageRow> {
        refuseMainThread()
        validateNodeId(group, "group")?.let { return it }
        validateNodeId(messageId, "message_id")?.let { return it }
        return call(
            "group_message_read",
            mapOf("group" to group, "message_id" to messageId),
            "groups",
        ) { PathweftParsing.groupMessage(it) }
    }

    fun groupSend(
        group: String,
        text: String,
        lifetimeMs: Long? = null,
        hops: Int? = null,
    ): PathweftResult<GroupSendResult> {
        refuseMainThread()
        validateNodeId(group, "group")?.let { return it }
        validateText(text, "text", allowNul = false)?.let { return it }
        validateLifetimeAndHops(lifetimeMs, hops)?.let { return it }
        val fields = queueFields(mapOf("group" to group, "text" to text), lifetimeMs, hops)
        return call("group_send", fields, "groups") { PathweftParsing.groupSend(it) }
    }

    fun groupRetract(
        group: String,
        targetMessageId: String,
        lifetimeMs: Long? = null,
        hops: Int? = null,
    ): PathweftResult<GroupSendResult> {
        refuseMainThread()
        validateNodeId(group, "group")?.let { return it }
        validateNodeId(targetMessageId, "target_msg_id")?.let { return it }
        validateLifetimeAndHops(lifetimeMs, hops)?.let { return it }
        val fields = queueFields(mapOf("group" to group, "target_msg_id" to targetMessageId), lifetimeMs, hops)
        return call("group_retract", fields, "groups") { PathweftParsing.groupSend(it) }
    }

    fun groupMessageForget(group: String, messageId: String): PathweftResult<Boolean> {
        refuseMainThread()
        validateNodeId(group, "group")?.let { return it }
        validateNodeId(messageId, "message_id")?.let { return it }
        return call(
            "group_message_forget",
            mapOf("group" to group, "message_id" to messageId),
            "groups",
        ) { PathweftParsing.forgottenFlag(it) }
    }

    fun groupOutbox(group: String, start: Long? = null): PathweftResult<GroupOutboxPage> {
        refuseMainThread()
        validateNodeId(group, "group")?.let { return it }
        validateStart(start)?.let { return it }
        val fields = if (start == null) mapOf("group" to group) else mapOf("group" to group, "start" to start)
        return call("group_outbox", fields, "groups") { PathweftParsing.groupOutbox(it) }
    }

    fun groupOutboxCancel(group: String, messageId: String): PathweftResult<Int> {
        refuseMainThread()
        validateNodeId(group, "group")?.let { return it }
        validateNodeId(messageId, "message_id")?.let { return it }
        return call(
            "group_outbox_cancel",
            mapOf("group" to group, "message_id" to messageId),
            "groups",
        ) { PathweftParsing.cancelledCount(it) }
    }

    fun groupOutboxForget(group: String, messageId: String): PathweftResult<Boolean> {
        refuseMainThread()
        validateNodeId(group, "group")?.let { return it }
        validateNodeId(messageId, "message_id")?.let { return it }
        return call(
            "group_outbox_forget",
            mapOf("group" to group, "message_id" to messageId),
            "groups",
        ) { PathweftParsing.forgottenFlag(it) }
    }

    private fun refuseMainThread() {
        if (isMainThread()) {
            throw PathweftMainThreadException(
                "Pathweft calls block and must not run on the main thread; use a background thread or callAsync",
            )
        }
    }

    private fun statusCall(method: String): PathweftResult<AccessStatusInfo> {
        refuseMainThread()
        return when (val parsed = call(method, emptyMap(), null) { PathweftParsing.status(it) }) {
            is PathweftResult.Ok -> {
                lastStatus = parsed.value
                parsed
            }
            is PathweftResult.Err -> parsed
        }
    }

    /** The last status the provider gave (cached), fetching it first when never asked. */
    private fun usableStatus(feature: String): PathweftResult<AccessStatusInfo> {
        val status = lastStatus ?: when (val fetched = statusCall("access_status")) {
            is PathweftResult.Ok -> fetched.value
            is PathweftResult.Err -> return fetched
        }
        if (!status.isSupportedProtocol) {
            return PathweftResult.Err(
                PathweftError(
                    PathweftError.Kind.TOO_OLD,
                    "This Pathweft speaks app protocol ${status.protocolVersion ?: "none"}; " +
                        "version $REQUIRED_PROTOCOL_VERSION is needed. Update Pathweft.",
                ),
            )
        }
        if (!status.supports(feature)) {
            return PathweftResult.Err(
                PathweftError(PathweftError.Kind.FEATURE_UNAVAILABLE, "This Pathweft has no '$feature' feature"),
            )
        }
        return PathweftResult.Ok(status)
    }

    private fun <T> call(
        method: String,
        fields: Map<String, Any>,
        feature: String?,
        parse: (JSONObject) -> PathweftResult<T>,
    ): PathweftResult<T> {
        refuseMainThread()
        when (val check = verifier.check()) {
            is ProviderCheck.Rejected -> return PathweftResult.Err(check.error)
            is ProviderCheck.Trusted -> Unit
        }
        if (feature != null) {
            when (val usable = usableStatus(feature)) {
                is PathweftResult.Err -> return usable
                is PathweftResult.Ok -> Unit
            }
        }
        val raw = try {
            transport.call(method, fields)
        } catch (error: PathweftMainThreadException) {
            throw error
        } catch (error: PathweftProviderOwnerException) {
            lastStatus = null
            return PathweftResult.Err(
                PathweftError(PathweftError.Kind.INVALID_PROVIDER, error.message ?: "Not the real Pathweft"),
            )
        } catch (error: Exception) {
            return invalidResponse(error.message ?: "Pathweft did not answer")
        }
        if (raw.isNullOrBlank()) return invalidResponse("Pathweft did not answer")
        val envelope = try {
            JSONObject(raw)
        } catch (_: Exception) {
            return invalidResponse("Invalid response from Pathweft")
        }
        if (!envelope.optBoolean("ok", false)) {
            val message = (envelope.opt("error") as? String)?.takeIf { it.isNotEmpty() }
                ?: "Pathweft request failed"
            return PathweftResult.Err(classify(message))
        }
        val result = envelope.optJSONObject("result")
            ?: return invalidResponse("Missing result from Pathweft")
        return when (val parsed = parse(result)) {
            is PathweftResult.Err ->
                if (parsed.error.kind == PathweftError.Kind.INVALID_RESPONSE) invalidResponse(parsed.error.message) else parsed
            is PathweftResult.Ok -> parsed
        }
    }

    /**
     * A malformed or missing answer drops the cached status: whatever it said no longer
     * describes this provider, so the next operation asks again before trusting it.
     */
    private fun invalidResponse(message: String): PathweftResult.Err {
        lastStatus = null
        return PathweftResult.Err(PathweftError(PathweftError.Kind.INVALID_RESPONSE, message))
    }

    /**
     * Provider error wording is not protocol (app-protocol.md), so this only looks for the
     * phrases today's provider uses for the kinds a caller must tell apart, and keeps the
     * provider's own words in the message for everything else.
     */
    private fun classify(message: String): PathweftError {
        val text = message.lowercase()
        val kind = when {
            "busy" in text || "still clearing" in text -> PathweftError.Kind.BUSY
            "timed out" in text -> PathweftError.Kind.TIMED_OUT
            "not approved" in text -> when (lastStatus?.status) {
                AccessStatus.APPROVED -> PathweftError.Kind.REVOKED
                AccessStatus.PENDING -> PathweftError.Kind.WAITING_FOR_APPROVAL
                else -> PathweftError.Kind.NOT_APPROVED
            }
            else -> PathweftError.Kind.REFUSED
        }
        return PathweftError(kind, message)
    }

    private fun invalidRequest(message: String): PathweftResult.Err =
        PathweftResult.Err(PathweftError(PathweftError.Kind.INVALID_REQUEST, message))

    private fun validateNodeId(id: String, field: String = "to"): PathweftResult.Err? =
        if (PathweftParsing.isValidNodeId(id)) null else invalidRequest("$field must be 64 lowercase hex characters")

    private fun validateUuid(id: String): PathweftResult.Err? =
        if (PathweftParsing.isValidUuid(id)) null else invalidRequest("message_id must be a UUID")

    private fun validateText(text: String, field: String, allowNul: Boolean = true): PathweftResult.Err? = when {
        text.isEmpty() -> invalidRequest("$field must not be empty")
        text.toByteArray(Charsets.UTF_8).size > MAX_TEXT_UTF8_BYTES ->
            invalidRequest("$field exceeds $MAX_TEXT_UTF8_BYTES UTF-8 bytes")
        !allowNul && '\u0000' in text -> invalidRequest("$field must not contain a NUL character")
        else -> null
    }

    private fun validateLifetimeAndHops(lifetimeMs: Long?, hops: Int?): PathweftResult.Err? = when {
        lifetimeMs != null && lifetimeMs !in MIN_LIFETIME_MS..MAX_LIFETIME_MS ->
            invalidRequest("lifetime_ms must be $MIN_LIFETIME_MS..$MAX_LIFETIME_MS")
        hops != null && hops !in MIN_HOPS..MAX_HOPS -> invalidRequest("hops must be $MIN_HOPS..$MAX_HOPS")
        else -> null
    }

    private fun validateStart(start: Long?): PathweftResult.Err? =
        if (start == null || start >= 0) null else invalidRequest("start must not be negative")

    private fun queueFields(base: Map<String, String>, lifetimeMs: Long?, hops: Int?): Map<String, Any> {
        val fields = base.toMutableMap<String, Any>()
        if (lifetimeMs != null) fields["lifetime_ms"] = lifetimeMs
        if (hops != null) fields["hops"] = hops
        return fields
    }
}
