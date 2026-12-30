package org.estudely.pathweft

import android.content.Context
import org.json.JSONArray
import org.json.JSONObject
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale

/** Made-up "Help test delivery" and "Test direct connections" states for the on-screen tests. */
internal class DirectFixture {
    @Volatile var deliveryOn = true
    @Volatile var direct: JSONObject = status(on = false)
    @Volatile var testNowOutcome = "started"
    @Volatile var testNowCalls = 0
    val sets = java.util.Collections.synchronizedList(mutableListOf<Boolean>())

    private val delivery = object : DeliveryCheckBridge {
        override fun isRunning(): Boolean = true
        override fun checkStatus(): JSONObject = ok(
            JSONObject()
                .put("available", true)
                .put("on", deliveryOn)
                .put("tester", if (deliveryOn) "7F3K92QD" else JSONObject.NULL)
                .put("tester_display", if (deliveryOn) "7F3K-92QD" else JSONObject.NULL)
                .put("taking_part", JSONArray())
                .put("not_taking_part", JSONArray())
                .put("last_report", JSONObject.NULL)
                .put("delete_pending", false),
        )

        override fun checkSet(payload: JSONObject): JSONObject {
            deliveryOn = payload.optBoolean("on", false)
            if (!deliveryOn) direct = status(on = false)
            return checkStatus()
        }

        override fun checkNextUpload(): JSONObject = ok(JSONObject().put("action", "none"))
        override fun checkUploaded(id: String?, deletion: Boolean, ok: Boolean): JSONObject = checkStatus()
        override fun internetStatus(): JSONObject =
            ok(JSONObject().put("network", JSONObject().put("known", true).put("eligible", true).put("reason", "ok")))
    }

    private val directBridge = object : DirectBridge {
        override fun isRunning(): Boolean = true
        override fun status(): JSONObject = ok(direct)
        override fun set(on: Boolean): JSONObject {
            sets.add(on)
            direct = status(on = on)
            return ok(direct)
        }

        override fun testNow(): JSONObject {
            testNowCalls++
            return ok(JSONObject().put("outcome", testNowOutcome))
        }
    }

    fun install(context: Context) {
        // E-120: the required-mode testing-data row replaces the legacy optional switch.
        TestingTelemetry.requiredForTest = true
        DeliveryCheckKey.appKeyForTest = "0123456789abcdef0123456789abcdef"
        DeliveryCheck.bridgeForTest = delivery
        DeliveryCheck.contactNamesForTest = mapOf("id_bea" to "Bea", "id_dev" to "Dev")
        DirectCheck.bridgeForTest = directBridge
        DirectTrial.shownForTest = true
        Terms.agree(context)
        Guide.markSeen(context)
    }

    fun remove() {
        DirectCheck.bridgeForTest = null
        DirectCheck.debugNowMs = null
        DirectTrial.shownForTest = null
        DeliveryCheck.bridgeForTest = null
        DeliveryCheck.contactNamesForTest = null
        DeliveryCheckKey.appKeyForTest = null
        TestingTelemetry.requiredForTest = null
    }

    private fun ok(result: JSONObject): JSONObject = JSONObject().put("ok", true).put("result", result)

    companion object {
        fun status(
            on: Boolean = true,
            state: String = if (on) "ready" else "off",
            reason: String? = null,
            takingPart: List<String> = listOf("id_bea", "id_dev"),
            run: JSONObject? = null,
            next: List<String> = emptyList(),
            last: JSONObject? = null,
            summary: JSONObject? = null,
        ): JSONObject = JSONObject()
            .put("available", true)
            .put("on", on)
            .put("state", state)
            .put("reason", reason ?: JSONObject.NULL)
            .put("taking_part", JSONArray(if (on) takingPart else emptyList<String>()))
            .put("run", run ?: JSONObject.NULL)
            .put("next", JSONArray(next))
            .put("last", last ?: JSONObject.NULL)
            .put("summary", summary ?: JSONObject.NULL)

        fun run(stage: String, nowMs: Long, forMs: Long = 7_000, role: String = "offer"): JSONObject =
            JSONObject()
                .put("peer", "id_bea")
                .put("role", role)
                .put("stage", stage)
                .put("stage_since_ms", nowMs - forMs)
                .put("ready_ms", if (stage == "asking") JSONObject.NULL else 1_200)
                .put("connect_ms", if (stage == "trying" || stage == "direct_now") 800 else JSONObject.NULL)

        fun last(result: String, atMs: Long): JSONObject {
            val json = JSONObject().put("result", result).put("peer", "id_bea").put("role", "offer").put("at_ms", atMs)
            if (result != "no_answer") json.put("ready_ms", 1_200).put("connect_ms", 800).put("rtt_relay_ms", 210)
            if (result == "direct") json.put("direct_ms", 2_100).put("rtt_direct_ms", 48)
            return json
        }

        fun summary(nowMs: Long): JSONObject = JSONObject()
            .put("day", SimpleDateFormat("yyyy-MM-dd", Locale.US).format(Date(nowMs)))
            .put("total", 6)
            .put("direct", 4)
            .put("direct_median_ms", 2_000)
            .put("relay", 1)
            .put("failed", 0)
            .put("not_counted", 1)
            .put("no_answer", 1)
    }
}
