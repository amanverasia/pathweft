package org.estudely.pathweft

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
    CELLULAR,
    METERED,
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
    InternetMsg.CELLULAR to R.string.internet_cellular,
    InternetMsg.METERED to R.string.internet_metered,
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

internal fun internetError(code: String) = when (code.removePrefix("internet:")) {
    "busy" -> R.string.internet_busy
    "too_large" -> R.string.internet_too_large
    "default_relay" -> R.string.internet_default_fixed
    "bad_invite" -> R.string.internet_bad_invite
    "own_invite" -> R.string.internet_own_invite
    "blocked_or_conflict" -> R.string.internet_blocked_or_conflict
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
    else -> R.string.internet_failed
}
