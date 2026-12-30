package org.estudely.pathweft

import android.content.res.Resources

internal enum class InternetMsg {
    OFF,
    STOPPED,
    NEEDS_ENROLLMENT,
    CHECKING,
    NO_RELAY,
    STARTING,
    DEGRADED,
    NO_NETWORK,
    NOT_VALIDATED,
    CAPTIVE,
    BLOCKED,
    ROAMING,
    ACTIVE,
    SETTING_UP,
    WAITING_FOR_THEM,
    INCOMPLETE,
    TESTING,
    UNCHECKED,
    CHECK_FAILED,
    OPEN,
    UNUSED,
    AUTH_ONE_KEY,
    REFUSED,
    NOT_STORED,
    UNREADABLE,
    RETRY
}

internal val INTERNET_STRINGS = mapOf(
    InternetMsg.OFF to R.string.internet_off,
    InternetMsg.STOPPED to R.string.internet_stopped,
    InternetMsg.NEEDS_ENROLLMENT to R.string.internet_needs_enrollment,
    InternetMsg.CHECKING to R.string.internet_checking,
    InternetMsg.NO_RELAY to R.string.internet_no_relay,
    InternetMsg.STARTING to R.string.internet_starting,
    InternetMsg.DEGRADED to R.string.internet_degraded,
    InternetMsg.NO_NETWORK to R.string.internet_no_network,
    InternetMsg.NOT_VALIDATED to R.string.internet_not_validated,
    InternetMsg.CAPTIVE to R.string.internet_captive,
    InternetMsg.BLOCKED to R.string.internet_blocked,
    InternetMsg.ROAMING to R.string.internet_roaming,
    InternetMsg.ACTIVE to R.string.internet_active,
    InternetMsg.SETTING_UP to R.string.internet_setting_up,
    InternetMsg.WAITING_FOR_THEM to R.string.internet_waiting_for_them,
    InternetMsg.INCOMPLETE to R.string.internet_incomplete,
    InternetMsg.TESTING to R.string.internet_testing,
    InternetMsg.CHECK_FAILED to R.string.internet_check_failed,
    InternetMsg.UNCHECKED to R.string.internet_unchecked,
    InternetMsg.OPEN to R.string.internet_open,
    InternetMsg.UNUSED to R.string.internet_unused,
    InternetMsg.AUTH_ONE_KEY to R.string.internet_auth_one_key,
    InternetMsg.REFUSED to R.string.internet_refused,
    InternetMsg.NOT_STORED to R.string.internet_not_stored,
    InternetMsg.UNREADABLE to R.string.internet_unreadable,
    InternetMsg.RETRY to R.string.internet_retry,
)

/** The texts of the internet page. A JVM test checks that every entry has its text, under the name it gives. */
internal val INTERNET_PAGE_STRINGS: Map<InternetPageMsg, Int> = mapOf(
    InternetPageMsg.TITLE to R.string.settings_internet,
    InternetPageMsg.SWITCH_TITLE to R.string.internet_enabled,
    InternetPageMsg.SWITCH_TEXT to R.string.internet_enable_help,
    InternetPageMsg.SETUP_AGAIN_TEXT to R.string.internet_missing,
    InternetPageMsg.SETUP_AGAIN to R.string.internet_reset,
    InternetPageMsg.RELAYS_SEE_TITLE to R.string.internet_relays_see,
    InternetPageMsg.RELAYS_SEE_TEXT to R.string.internet_relays_see_text,
    InternetPageMsg.HOW to R.string.internet_how,
    InternetPageMsg.ADVANCED_TITLE to R.string.internet_advanced,
    InternetPageMsg.ADVANCED_TEXT to R.string.internet_advanced_text,
    InternetPageMsg.RELAYS_CAPTION to R.string.internet_relays,
    InternetPageMsg.ONLY_TITLE to R.string.internet_only,
    InternetPageMsg.ONLY_TEXT to R.string.internet_only_help,
    InternetPageMsg.ADD_TITLE to R.string.internet_add,
    InternetPageMsg.FORGET_TITLE to R.string.internet_forget_setup,
    InternetPageMsg.FORGET_TEXT to R.string.internet_forget_setup_text,
)

internal class ResourceInternetPageTexts(private val resources: Resources) : InternetPageTexts {
    override fun text(id: InternetPageMsg): String = resources.getString(INTERNET_PAGE_STRINGS.getValue(id))
}

internal fun internetError(code: String) = when (code.removePrefix("internet:")) {
    "busy" -> R.string.internet_busy
    "too_large" -> R.string.internet_too_large
    "default_relay" -> R.string.internet_default_fixed
    "bad_invite" -> R.string.internet_bad_invite
    "own_invite" -> R.string.internet_own_invite
    "blocked_or_conflict" -> R.string.internet_blocked_or_conflict
    "too_many_contacts" -> R.string.pair_error_too_many_contacts
    "already_connected" -> R.string.internet_already_connected
    "bad_relay_url" -> R.string.internet_bad_relay_url
    "relay_exists" -> R.string.internet_exists
    "too_many_relays" -> R.string.internet_limit
    "settings_newer" -> R.string.internet_newer
    "needs_enrollment" -> R.string.internet_missing
    "stale" -> R.string.internet_stale
    "stopped" -> R.string.internet_start
    "off" -> R.string.internet_turn_on
    "no_network" -> R.string.internet_check_network
    "no_relay" -> R.string.internet_no_relay
    "not_on" -> R.string.internet_not_on
    "unknown_request", "no_relay_change" -> R.string.internet_gone
    "unknown_pending" -> R.string.pair_error_unknown_pending
    "expired", "not_ready", "not_cancellable", "store_unavailable", "not_running", "bad_payload",
    "scan_in_person", "too_many_pairings", "self", "blocked", "internet_off", "store_failed" ->
        pairErrorResource(code)
    else -> R.string.internet_failed
}
