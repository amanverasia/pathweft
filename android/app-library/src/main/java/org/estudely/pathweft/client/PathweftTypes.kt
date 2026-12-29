package org.estudely.pathweft.client

/** This library's version. The app protocol it wraps is version 1, still `preview` (E-17). */
const val PATHWEFT_LIBRARY_VERSION = "0.1.0-preview"

/** The app-protocol major version this library speaks. A provider answering anything else (or nothing) is too old. */
const val REQUIRED_PROTOCOL_VERSION = 1

/** The release Pathweft app, as installed from Google Play or the owner's signed APK. */
const val RELEASE_PACKAGE = "com.pathweft.app"

/**
 * Test builds of Pathweft under their own names, so they can sit beside the release app.
 * The `.linktest` build is left out on purpose: it is made for radio link tests with other
 * people's phones and must never carry a real app's messages.
 */
val DEBUG_PACKAGES = listOf("com.pathweft.app.debug", "com.pathweft.app.approvaltest")

/**
 * SHA-256 of the release signing certificate (the key of Estudely Ark, docs/release.md, D-59),
 * lowercase hex without colons. Public by design: it is how a client tells the real Pathweft
 * from an impostor that took the same package name.
 */
const val RELEASE_SIGNER_SHA256_HEX = "9cf9432f4270f8c3a54c677b349b319ea2981d93fb227e1f483fa47de680447d"

/** Every call returns one of these. Provider error wording is kept in [PathweftError.message]. */
sealed class PathweftResult<out T> {
    data class Ok<T>(val value: T) : PathweftResult<T>()
    data class Err(val error: PathweftError) : PathweftResult<Nothing>()

    val isOk: Boolean get() = this is Ok
}

data class PathweftError(val kind: Kind, val message: String) {
    enum class Kind {
        /** No Pathweft app is installed. */
        NOT_INSTALLED,

        /** An app with a Pathweft package name is installed, but its signing certificate is not the real one. */
        INVALID_PROVIDER,

        /** The installed Pathweft speaks an older (or a newer, unknown) app protocol than this library. */
        TOO_OLD,

        /** Shown for features this provider does not list; check [AccessStatusInfo.supports] first. */
        FEATURE_UNAVAILABLE,

        /** This app has not asked yet, or the owner has not decided. Ask with `requestAccess`. */
        NOT_APPROVED,

        /** The owner has not approved yet. */
        WAITING_FOR_APPROVAL,

        /** This client saw an approval, and now the access is gone (revoked, or replaced by a new install). */
        REVOKED,

        /** Pathweft is busy, or still clearing an earlier grant. Try again shortly. */
        BUSY,

        /**
         * Pathweft did not answer in time. On `send`, `queue` or `groupSend` the message may
         * still go out — check `outbox()` or `groupOutbox()` before sending again. Only
         * [BUSY] means that nothing was sent.
         */
        TIMED_OUT,

        /** The call itself is wrong (bad id, empty or oversized text, out-of-range lifetime or hops). Nothing was sent. */
        INVALID_REQUEST,

        /** Pathweft answered, but not in the shape the protocol promises. */
        INVALID_RESPONSE,

        /** Pathweft refused for a reason in [message] (outside the grant, node stopped, unknown message, …). */
        REFUSED,
    }

    override fun toString(): String = "$kind: $message"
}

enum class AccessStatus { NONE, PENDING, APPROVED }

/**
 * What `access_status` (and `request_access`) answered. [protocolVersion] is null on a Pathweft
 * older than the protocol statement; such a provider answers the status but no operation.
 * Unknown feature names are kept, so a newer Pathweft never breaks this library.
 */
data class AccessStatusInfo(
    val status: AccessStatus,
    val protocolVersion: Int?,
    val protocolStatus: String?,
    val features: Set<String>,
) {
    fun supports(feature: String): Boolean = feature in features

    val isSupportedProtocol: Boolean get() = protocolVersion == REQUIRED_PROTOCOL_VERSION
}

data class InboxItem(
    val messageId: String,
    val source: String,
    val receivedAtMs: Long,
    val channel: String?,
    val plainAfterSecure: Boolean,
)

data class InboxMessage(
    val messageId: String,
    val source: String,
    val receivedAtMs: Long,
    val text: String,
    val channel: String?,
    val plainAfterSecure: Boolean,
)

/** [expired] counts this app's messages the node deleted for age since it started (reset by a restart). */
data class InboxPage(val entries: List<InboxItem>, val expired: Int)

data class SendReceipt(
    val messageId: String,
    val recipient: String,
    val receiptId: String,
    /** `hello` or `fallback` when forward secrecy started this send; null otherwise. */
    val firstFlight: String?,
)

/**
 * One saved outgoing message. [state] is the provider's word (`queued`, `in_flight`, `unconfirmed`,
 * `delivered`, `expired`, `cancelled` today); a newer Pathweft's state is passed through raw, so
 * switch on the words you know and treat the rest as unknown. Times are ms since the epoch.
 */
data class OutboxEntry(
    val messageId: String,
    val recipient: String,
    val state: String,
    val createdAtMs: Long,
    val expiresAtMs: Long,
    val hops: Int,
    val attempts: Int,
    val lastAttemptMs: Long?,
    val lastError: String?,
    val receiptId: String?,
    val receiptQueries: Int,
    val lastQueryError: String?,
    val redeliveries: Int,
    val lastRedeliveryError: String?,
)

data class GroupSummary(
    val group: String,
    val name: String,
    val ownerIsMember: Boolean,
    val keyApprovalNeeded: Boolean,
)

/** A page of [GroupSummary]; pass [nextStart] back for the next older page until it is null. */
data class GroupStatusPage(val groups: List<GroupSummary>, val nextStart: Long?)

data class GroupDelivery(val member: String, val state: String)

/**
 * One row of a group's history. [kind] is `message` (then [text] and [canRetract] are set) or
 * `retracted` (a placeholder with neither). [deliveries] is present only for the owner's own
 * messages, and absent deliveries never mean "delivered".
 */
data class GroupMessageRow(
    val messageId: String,
    val author: String,
    val seq: Long,
    val receivedAtMs: Long,
    val kind: String,
    val text: String?,
    val canRetract: Boolean,
    val deliveries: List<GroupDelivery>,
)

data class GroupMessagesPage(val messages: List<GroupMessageRow>, val nextStart: Long?)

data class GroupOutboxRecord(
    val messageId: String,
    val kind: String,
    val seq: Long,
    val createdAtMs: Long,
    val expiresAtMs: Long,
    val fanoutCopies: Int,
    val deliveries: List<GroupDelivery>,
    /** Members whose first copy used forward secrecy, as far as recorded. Empty proves nothing. */
    val firstFlightMembers: List<String>,
)

data class GroupOutboxPage(val records: List<GroupOutboxRecord>, val nextStart: Long?)

/**
 * The answer to a group send or retract. When [queued] is false the node saved nothing to send
 * yet; [reason] carries its word (`deferred`/`refused` today). When queued, [msgId] is the
 * message id for reads and delivery calls.
 */
data class GroupSendResult(
    val queued: Boolean,
    val msgId: String?,
    val seq: Long?,
    val fanoutCopies: Int,
    val skippedCount: Int,
    val skippedPendingKeys: List<String>,
    val firstFlightMembers: List<String>,
    val reason: String?,
)
