package org.estudely.pathweft.client

import org.json.JSONArray
import org.json.JSONObject

/** A scripted provider: records every call, answers through [handler]. */
class FakeTransport(
    private val handler: (method: String, fields: Map<String, Any>) -> String?,
) : PathweftTransport {
    val calls = ArrayList<Pair<String, Map<String, Any>>>()

    override fun call(method: String, fields: Map<String, Any>): String? {
        calls.add(method to fields)
        return handler(method, fields)
    }

    fun methods(): List<String> = calls.map { it.first }
}

object FakeJson {
    val alice = "a".repeat(64)
    val bob = "b".repeat(64)
    val group = "c".repeat(64)
    val groupMsg = "d".repeat(64)
    val msgUuid = "11111111-2222-4333-8444-555555555555"
    val rcptUuid = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee"

    val allFeatures = listOf("send", "queue", "outbox_cancel", "outbox_forget", "inbox", "groups", "contacts")

    fun ok(result: JSONObject): String = JSONObject().put("ok", true).put("result", result).toString()

    fun err(message: String): String = JSONObject().put("ok", false).put("error", message).toString()

    fun status(
        status: String = "approved",
        version: Int? = 1,
        protocolStatus: String? = "preview",
        features: List<String> = allFeatures,
    ): String {
        val result = JSONObject().put("status", status).put("features", JSONArray(features))
        if (version != null) result.put("protocol_version", version)
        if (protocolStatus != null) result.put("protocol_status", protocolStatus)
        // A newer Pathweft may add fields and features; neither may break this library.
        result.put("future_field", JSONObject().put("nested", true))
        return ok(result)
    }

    fun sendOk(to: String = alice): String = ok(
        JSONObject()
            .put("status", "delivered")
            .put("message_id", msgUuid)
            .put("recipient", to)
            .put("receipt_id", rcptUuid)
            .put("first_flight", "hello")
            .put("future_field", 7),
    )

    fun outboxEntry(state: String = "queued", messageId: String = msgUuid): JSONObject = JSONObject()
        .put("message_id", messageId)
        .put("recipient", alice)
        .put("state", state)
        .put("created_at_ms", 1700000000000L)
        .put("expires_at_ms", 1700086400000L)
        .put("hops", 8)
        .put("attempts", 2)
        .put("last_attempt_ms", 1700000001000L)
        .put("last_error", "no route yet")
        .put("receipt_id", JSONObject.NULL)
        .put("receipt_queries", 0)
        .put("last_query_error", JSONObject.NULL)
        .put("redeliveries", 0)
        .put("last_redelivery_error", JSONObject.NULL)
        .put("future_field", "ignored")
}

/**
 * The Ark release fingerprint as written in docs/release.md (D-59), spelled out here on
 * purpose: fakes must not feed the library's own constant back to itself, or a wrong
 * constant would pass every test (caught in review, 28 Dec 2026).
 */
const val ARK_FINGERPRINT_LITERAL = "9cf9432f4270f8c3a54c677b349b319ea2981d93fb227e1f483fa47de680447d"

fun trustedVerifier(): PathweftProviderVerifier = PathweftProviderVerifier {
    ProviderCheck.Trusted(RELEASE_PACKAGE, "$RELEASE_PACKAGE.apps", setOf(ARK_FINGERPRINT_LITERAL))
}

fun fakeClient(
    transport: PathweftTransport,
    verifier: PathweftProviderVerifier = trustedVerifier(),
    isMainThread: () -> Boolean = { false },
): PathweftClient = PathweftClient(transport, verifier, isMainThread)

fun <T> PathweftResult<T>.okValue(): T = (this as PathweftResult.Ok).value

fun PathweftResult<*>.errKind(): PathweftError.Kind = (this as PathweftResult.Err).error.kind

fun PathweftResult<*>.errMessage(): String = (this as PathweftResult.Err).error.message
