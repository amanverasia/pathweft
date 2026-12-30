package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject

/**
 * Builds the JSON object returned by `BleTransport.status()`. Kept pure so JVM tests can check
 * the fields (including the `central` object when no central is running). No address or channel
 * number is added beyond the existing per-link fields.
 */
internal fun bleStatusJson(
    listening: Boolean,
    advertising: Boolean,
    psm: Int,
    protectedMode: Boolean,
    error: String?,
    links: List<BleLinkTable.LinkStatus>,
    central: BleCentralStatus?,
    dialled: Int,
    limits: BleLinkLimits = BleLinkLimits.SHIPPED,
    /** E-129: a timer waits to try the start or the advertisement again. */
    retrying: Boolean = false,
): JSONObject {
    val linkArray = JSONArray()
    for (link in links) {
        linkArray.put(
            JSONObject()
                .put("id", link.id)
                .put("address", link.address)
                .put("local", link.local)
                .put("slot", link.slot)
                .put("inbound", link.inbound)
                .put("outbound", link.outbound)
                .put("origin", link.origin.name.lowercase())
                .put("age_ms", link.ageMs)
                .put("in_bytes", link.inboundBytes)
                .put("out_bytes", link.outboundBytes),
        )
    }
    val centralJson = JSONObject()
        .put("running", central?.running ?: false)
        .put("scanning", central?.scanning ?: false)
        .put("mode", central?.mode?.name ?: JSONObject.NULL)
        .put("dialled", central?.dialled ?: dialled)
        .put("dialling", central?.dialling ?: false)
        .put("paused_advertisers", central?.pausedAdvertisers ?: 0)
        .put("backoff_remaining_ms", central?.backoffRemainingMs ?: 0L)
        .put("error", central?.error ?: JSONObject.NULL)
        .put("stack_ceiling", central?.stackCeiling ?: JSONObject.NULL)
    return JSONObject()
        .put("listening", listening)
        .put("advertising", advertising)
        .put("psm", psm)
        .put("protected", protectedMode)
        .put("retrying", retrying)
        .put("error", error ?: JSONObject.NULL)
        .put("links", linkArray)
        .put("max_links", limits.total)
        .put("max_accepted", limits.maxAccepted)
        .put("max_dialled", limits.maxDialled)
        .put("central", centralJson)
}
