package org.estudely.pathweft

import org.json.JSONObject
import java.util.UUID

/** Owner-facing text and controls for the node's per-contact mailbox drop-off status. */
internal object ContactMailboxDrop {
    const val TITLE = "Mailbox drop-off"
    const val START_NETWORK = "Start the network first to view or change mailbox drop-off."
    const val MANUAL_ONLY_WARNING = "Use manual-only if the saved order of mailbox updates was lost " +
        "or rolled back. Replace the affected identity, then save its new public key on the other device " +
        "before returning to automatic drop-off."

    /** One plain-language explanation for each owner-only `reason` code from `mailbox_drop_status`. */
    val REASON_TEXTS: Map<String, String> = mapOf(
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

    enum class Action(val command: String, val title: String, val explanation: String) {
        SET("mailbox_drop_set", "Set manual target", "Use the relay and deposit label you enter."),
        CLEAR("mailbox_drop_clear", "Clear target", "Remove the manual target and pause automatic drop-off."),
        AUTOMATIC("mailbox_drop_automatic", "Use automatic drop-off", "Remove the override and use eligible contact updates."),
        RETRY("mailbox_drop_retry", "Retry last update", "Ask Pathweft to send your latest unconfirmed update again."),
        MANUAL_ONLY("mailbox_drop_manual_only", "Use manual-only mode", MANUAL_ONLY_WARNING),
    }

    data class View(val lines: List<String>, val enabledActions: Set<Action> = emptySet())

    fun status(response: JSONObject?, running: Boolean, protectedLinks: Boolean?): View {
        if (!running) return View(listOf(START_NETWORK))
        val result = response?.optJSONObject("result")
        val source = result?.optString("source")
        val state = result?.optString("state")
        if (response?.optBoolean("ok") != true || result == null || source.isNullOrEmpty() || state.isNullOrEmpty()) {
            return View(listOf(response?.optString("error")?.takeIf { it.isNotEmpty() }
                ?: "Could not read mailbox drop-off status."))
        }

        val saved = result.optJSONObject("saved_target")
        val usable = result.optJSONObject("target")
        val receiveLost = result.optBoolean("receive_ordering_lost")
        val sendLost = result.optBoolean("send_ordering_lost")
        val outbound = result.optString("outbound")
        val hasReasonField = result.has("reason")
        val reason = (result.opt("reason") as? String)?.takeIf { it.isNotEmpty() }
        val reasonText = reason?.let { REASON_TEXTS[it] }
        val receiveOrderingLost = receiveLost || reason == "receive_ordering_lost"
        val contactManualOnly = when {
            reason == "manual_only" -> true
            hasReasonField -> false
            else -> state == "manual_only" && !receiveLost && !sendLost
        }
        val manualOnly = contactManualOnly || receiveOrderingLost ||
            (!hasReasonField && (state == "manual_only" || sendLost))
        val lines = buildList {
            add(when (source) {
                "manual" -> "Source: set by you"
                "learned" -> "Source: learned from this contact"
                "suppressed" -> "Source: none. You paused automatic drop-off."
                "withdrawn" -> "Source: none. This contact withdrew their target."
                "unset" -> "Source: none"
                else -> "Source: unavailable"
            })
            add("Saved target: ${describeTarget(saved)}")
            add("Usable target: ${describeTarget(usable)}")
            if (reasonText != null) {
                add(reasonText)
            } else {
                when (state) {
                    "blocked" -> add("Drop-off is unavailable while this contact is blocked.")
                    "pin_needed" -> add("Save this contact’s public key before setting a target.")
                    "route_or_approval_needed" -> add(when {
                        saved?.optJSONObject("relay")?.isNull("address") != false ->
                            "This relay needs a configured discovery route (a path to the relay using its public key)."
                        protectedLinks == false ->
                            "A learned relay address requires Protected Links, which encrypt the connection to the relay."
                        else ->
                            "The node could not use this address automatically. Addresses that point back to this " +
                                "device (including loopback) or work only on the local link need your approval. " +
                                "To use one, verify the relay and set a manual target."
                    })
                    "manual_only" -> if (source == "learned" && usable == null) {
                        add(if (sendLost && !receiveLost) {
                            "This learned target is unavailable. Check manual-only mode and the relay requirements."
                        } else {
                            "The learned target is unavailable in manual-only mode."
                        })
                    }
                }
            }
            add(when (outbound) {
                "waiting" -> "Latest outgoing update: waiting for confirmation"
                "confirmed" -> "Latest outgoing update: confirmed by this contact"
                "unconfirmed" -> "Latest outgoing update: unconfirmed"
                else -> "Latest outgoing update: none"
            })
            add(when {
                manualOnly -> "Manual-only mode: on"
                state == "blocked" || state == "pin_needed" -> "Manual-only mode: unavailable"
                else -> "Manual-only mode: off"
            })
            if (receiveLost) add("The missing file tracked incoming mailbox updates.")
            if (sendLost) add("The missing file tracked outgoing mailbox updates. This affects outgoing updates only.")
        }

        val actions = buildSet {
            if (state != "pin_needed") {
                add(Action.SET)
                add(Action.CLEAR)
                // Losing only the outgoing file does not itself prevent automatic incoming drop-off.
                if (!receiveOrderingLost && !contactManualOnly) add(Action.AUTOMATIC)
                if (!contactManualOnly && !(receiveOrderingLost && sendLost)) add(Action.MANUAL_ONLY)
                if (outbound == "unconfirmed" && state != "blocked" && !sendLost && !contactManualOnly) {
                    add(Action.RETRY)
                }
            }
        }
        return View(lines, actions)
    }

    private fun describeTarget(target: JSONObject?): String {
        val relay = target?.optJSONObject("relay") ?: return "none"
        val address = if (relay.isNull("address")) "Use a configured discovery route"
        else relay.optString("address")
        return "$address\nRelay public key: ${relay.optString("public_key")}\nDeposit label: ${target.optString("label")}"
    }

    sealed interface ManualTarget {
        data class Valid(val payload: JSONObject) : ManualTarget
        data class Invalid(val message: String) : ManualTarget
    }

    fun manualTarget(publicKey: String, address: String, label: String): ManualTarget {
        val key = publicKey.trim()
        if (!Regex("[0-9a-fA-F]{128}").matches(key)) {
            return ManualTarget.Invalid("Enter the relay’s full public key in hexadecimal.")
        }
        val enteredAddress = address.trim()
        val relay = JSONObject().put("public_key", key)
        if (enteredAddress.isNotEmpty()) {
            val socket = CatchupRelays.normaliseAddress(enteredAddress)
                ?: return ManualTarget.Invalid("Enter a numeric relay address and port. Put IPv6 addresses in brackets.")
            relay.put("address", socket)
        }
        val enteredLabel = label.trim()
        val uuid = try { UUID.fromString(enteredLabel) } catch (_: IllegalArgumentException) { null }
        if (uuid == null || !uuid.toString().equals(enteredLabel, ignoreCase = true) || uuid == UUID(0, 0)) {
            return ManualTarget.Invalid("Enter the full deposit label your contact gave you, including its hyphens.")
        }
        return ManualTarget.Valid(JSONObject().put("relay", relay).put("label", uuid.toString()))
    }
}
