package org.estudely.pathweft

import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test
import java.net.InetAddress

class ContactMailboxDropTest {
    private val key = "a".repeat(128)
    private val label = "11111111-1111-4111-8111-111111111111"
    private val address = requireNotNull(InetAddress.getLoopbackAddress().hostAddress).let {
        if (':' in it) "[$it]:47001" else "$it:47001"
    }

    private fun reply(source: String, state: String = source, outbound: String? = null): JSONObject =
        JSONObject().put("source", source).put("state", state).put("outbound", outbound ?: JSONObject.NULL)

    private fun view(result: JSONObject, protectedLinks: Boolean? = true): ContactMailboxDrop.View =
        ContactMailboxDrop.status(JSONObject().put("ok", true).put("result", result), true, protectedLinks)

    private fun target(address: String? = null) = JSONObject().put("label", label)
        .put("relay", JSONObject().put("public_key", key).put("address", address ?: JSONObject.NULL))

    @Test fun distinguishesEverySourceAndShowsSeparateTargets() {
        val sources = mapOf(
            "manual" to "Source: set by you",
            "learned" to "Source: learned from this contact",
            "suppressed" to "Source: none. You paused automatic drop-off.",
            "withdrawn" to "Source: none. This contact withdrew their target.",
            "unset" to "Source: none",
        )
        for ((source, description) in sources) {
            assertEquals(description, view(reply(source)).lines.first())
        }

        val lines = view(reply("learned").put("saved_target", target(address)).put("target", target())).lines
        assertTrue(lines.any { it.startsWith("Saved target: $address") && it.contains(label) && it.contains(key) })
        assertTrue(lines.any { it.startsWith("Usable target: Use a configured discovery route") })
        assertTrue(view(reply("unset")).lines.contains("Usable target: none"))
    }

    @Test fun explainsUnusableTargetsFromAvailableStatus() {
        val gated = reply("learned", "route_or_approval_needed").put("saved_target", target())
        assertTrue(view(gated).lines.any { it.contains("needs a configured discovery route") })

        gated.put("saved_target", target(address))
        assertTrue(view(gated, protectedLinks = false).lines.any { it.contains("requires Protected Links") })
        assertTrue(view(gated).lines.any { it.contains("need your approval") })
        assertTrue(view(gated).lines.contains("Usable target: none"))
        assertTrue(view(reply("manual", "blocked")).lines.any { it.contains("while this contact is blocked") })
        val unpinned = view(reply("manual", "pin_needed"))
        assertTrue(unpinned.lines.any { it.contains("Save this contact’s public key") })
        assertTrue(unpinned.enabledActions.isEmpty())
    }

    @Test fun mapsEveryReasonCodeToItsPlainLanguageString() {
        val expected = mapOf(
            "blocked" to "Drop-off is unavailable while this contact is blocked.",
            "pin_needed" to "Save this contact’s public key before setting a target.",
            "receive_ordering_lost" to "Automatic drop-off from learned targets is off because the file that " +
                "orders incoming mailbox updates is missing.",
            "manual_only" to "Only a manual target can be used for this contact in manual-only mode.",
            "manual_override" to "You set a manual target, which takes priority over the contact’s learned target.",
            "manual_clear_paused" to "You cleared the target, which paused automatic drop-off. " +
                "Choose Use automatic drop-off to resume automatic drop-off.",
            "withdrawn" to "This contact withdrew their learned target.",
            "protected_links_off" to "A learned relay address requires Protected Links, which encrypt the connection to the relay.",
            "route_needed" to "This relay needs a configured discovery route (a path to the relay using its public key).",
            "address_not_direct" to "The node cannot use this relay address automatically. Addresses that point back to this " +
                "device (including loopback) or work only on the local link need your approval. " +
                "Verify the relay and set a manual target to use one.",
        )
        assertEquals(expected, ContactMailboxDrop.REASON_TEXTS)
        for ((code, text) in expected) {
            val status = view(reply("learned", "route_or_approval_needed")
                .put("saved_target", target()).put("reason", code))
            assertTrue("$code should be shown", status.lines.contains(text))
        }
        val specific = view(reply("learned", "manual_only").put("reason", "manual_only"))
        assertTrue(specific.lines.contains(expected.getValue("manual_only")))
        assertFalse(specific.lines.any { it.contains("learned target is unavailable") })
        val paused = view(reply("suppressed").put("reason", "manual_clear_paused"))
        assertTrue(paused.lines.contains(expected.getValue("manual_clear_paused")))
        // Unknown future codes and a missing or null reason keep the general explanation.
        val unknown = view(reply("learned", "route_or_approval_needed")
            .put("saved_target", target(address)).put("reason", "future_code"), protectedLinks = false)
        assertTrue(unknown.lines.any { it.contains("requires Protected Links") })
        val nullReason = view(reply("learned", "route_or_approval_needed")
            .put("saved_target", target()).put("reason", JSONObject.NULL))
        assertTrue(nullReason.lines.any { it.contains("needs a configured discovery route") })
    }

    @Test fun onlyAnUnconfirmedUpdateCanBeRetried() {
        val retry = ContactMailboxDrop.Action.RETRY
        val states = mapOf(
            null to "none",
            "waiting" to "waiting for confirmation",
            "confirmed" to "confirmed by this contact",
            "unconfirmed" to "unconfirmed",
        )
        for ((outbound, description) in states) {
            val status = view(reply("unset", outbound = outbound))
            assertTrue(status.lines.contains("Latest outgoing update: $description"))
            assertEquals(outbound == "unconfirmed", retry in status.enabledActions)
        }
        assertFalse(retry in view(reply("learned", "blocked", "unconfirmed")).enabledActions)
    }

    @Test fun manualOnlyShowsBothDirectionsAndPreservesManualControls() {
        val automatic = ContactMailboxDrop.Action.AUTOMATIC
        val manualOnly = ContactMailboxDrop.Action.MANUAL_ONLY
        val incoming = "The missing file tracked incoming mailbox updates."
        val outgoing = "The missing file tracked outgoing mailbox updates. This affects outgoing updates only."
        val only = reply("learned", "manual_only")
        val explicit = view(only)
        assertTrue(explicit.lines.contains("Manual-only mode: on"))
        assertTrue(explicit.lines.any { it.contains("learned target is unavailable") })
        assertTrue(ContactMailboxDrop.Action.SET in explicit.enabledActions)
        assertTrue(ContactMailboxDrop.Action.CLEAR in explicit.enabledActions)
        assertFalse(automatic in explicit.enabledActions)
        assertFalse(manualOnly in explicit.enabledActions)
        assertFalse(incoming in explicit.lines)
        assertFalse(outgoing in explicit.lines)

        val sendLost = view(only.put("send_ordering_lost", true))
        assertTrue(outgoing in sendLost.lines)
        assertFalse(incoming in sendLost.lines)
        assertTrue(automatic in sendLost.enabledActions)

        // An explicit manual_only reason still disables automatic even with outgoing ordering lost.
        val explicitManualOnly = view(only.put("send_ordering_lost", true).put("reason", "manual_only"))
        assertFalse(automatic in explicitManualOnly.enabledActions)
        assertTrue(explicitManualOnly.lines.contains("Manual-only mode: on"))
        // A newer reply with another reason and outgoing ordering lost is not manual-only for incoming.
        val outgoingOnly = view(reply("learned", "protected_links_off")
            .put("send_ordering_lost", true).put("reason", "protected_links_off"))
        assertTrue(outgoing in outgoingOnly.lines)
        assertTrue(outgoingOnly.lines.contains("Manual-only mode: off"))
        assertTrue(automatic in outgoingOnly.enabledActions)
        // A newer reply with no reason code and outgoing ordering lost alone also stays automatic.
        val noReasonOutgoing = view(reply("learned", "manual_only")
            .put("send_ordering_lost", true).put("reason", JSONObject.NULL))
        assertTrue(outgoing in noReasonOutgoing.lines)
        assertTrue(noReasonOutgoing.lines.contains("Manual-only mode: off"))
        assertTrue(automatic in noReasonOutgoing.enabledActions)

        val both = view(only.put("receive_ordering_lost", true))
        assertTrue(incoming in both.lines)
        assertTrue(outgoing in both.lines)
        assertFalse(automatic in both.enabledActions)

        val receiveLost = view(only.put("send_ordering_lost", false))
        assertTrue(incoming in receiveLost.lines)
        assertFalse(outgoing in receiveLost.lines)
        assertFalse(automatic in receiveLost.enabledActions)

        val healthy = view(reply("unset"))
        assertTrue(healthy.lines.contains("Manual-only mode: off"))
        assertTrue(manualOnly in healthy.enabledActions)
        assertTrue(automatic in healthy.enabledActions)
    }

    @Test fun stoppedNetworkAndFailedRepliesHaveNoActions() {
        val response = JSONObject().put("ok", true).put("result", reply("manual", outbound = "unconfirmed"))
        val stopped = ContactMailboxDrop.status(response, running = false, protectedLinks = null)
        assertEquals(listOf(ContactMailboxDrop.START_NETWORK), stopped.lines)
        assertTrue(stopped.enabledActions.isEmpty())

        val failed = ContactMailboxDrop.status(JSONObject().put("ok", false).put("error", "Read failed"), true, true)
        assertEquals(listOf("Read failed"), failed.lines)
        assertTrue(failed.enabledActions.isEmpty())
    }

    @Test fun validatesManualTargetAndUsesNodeRequestShape() {
        val valid = ContactMailboxDrop.manualTarget(" $key ", " $address ", " $label ")
            as ContactMailboxDrop.ManualTarget.Valid
        assertEquals(label, valid.payload.getString("label"))
        assertEquals(key, valid.payload.getJSONObject("relay").getString("public_key"))
        assertEquals(address, valid.payload.getJSONObject("relay").getString("address"))
        val discovery = ContactMailboxDrop.manualTarget(key, "", label) as ContactMailboxDrop.ManualTarget.Valid
        assertFalse(discovery.payload.getJSONObject("relay").has("address"))
        assertTrue(ContactMailboxDrop.manualTarget("bad key", "", label) is ContactMailboxDrop.ManualTarget.Invalid)
        assertTrue(ContactMailboxDrop.manualTarget(key, "invalid", label) is ContactMailboxDrop.ManualTarget.Invalid)
        assertTrue(ContactMailboxDrop.manualTarget(key, "", "1-1-1-1-1") is ContactMailboxDrop.ManualTarget.Invalid)
        assertTrue(ContactMailboxDrop.manualTarget(key, "", java.util.UUID(0, 0).toString())
            is ContactMailboxDrop.ManualTarget.Invalid)
    }
}
