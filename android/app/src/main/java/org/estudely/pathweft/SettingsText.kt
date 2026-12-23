package org.estudely.pathweft

import android.content.res.Resources

/** The texts of the Settings place. A JVM test checks that every entry has its text, under the name the entry gives. */
internal val SETTINGS_STRINGS: Map<SettingsMsg, Int> = mapOf(
    SettingsMsg.INTERNET to R.string.settings_internet,
    SettingsMsg.INTERNET_OFF to R.string.settings_internet_off,
    SettingsMsg.INTERNET_OPEN_SPOKEN to R.string.settings_internet_open_spoken,
    SettingsMsg.TITLE to R.string.settings_title,
    SettingsMsg.START_BY_ITSELF to R.string.settings_start_by_itself,
    SettingsMsg.START_BY_ITSELF_TEXT to R.string.settings_start_by_itself_text,
    SettingsMsg.FIND_PATHS to R.string.settings_find_paths,
    SettingsMsg.FIND_PATHS_TEXT to R.string.settings_find_paths_text,
    SettingsMsg.PROTECT_LINKS to R.string.settings_protect_links,
    SettingsMsg.PROTECT_LINKS_TEXT to R.string.settings_protect_links_text,
    SettingsMsg.CHANGE_KEYS to R.string.settings_change_keys,
    SettingsMsg.CHANGE_KEYS_TEXT to R.string.settings_change_keys_text,
    SettingsMsg.BLOCKED to R.string.settings_blocked,
    SettingsMsg.NONE to R.string.settings_none,
    SettingsMsg.MAILBOX to R.string.settings_mailbox,
    SettingsMsg.MAILBOX_NONE to R.string.settings_mailbox_none,
    SettingsMsg.MAILBOX_ON to R.string.settings_mailbox_on,
    SettingsMsg.MAILBOX_NO_LABELS to R.string.settings_mailbox_no_labels,
    SettingsMsg.MAILBOX_RAW to R.string.settings_mailbox_raw,
    SettingsMsg.FEEDS to R.string.settings_feeds,
    SettingsMsg.WHEN_ON to R.string.settings_when_on,
    SettingsMsg.YOUR_ID to R.string.settings_your_id,
    SettingsMsg.YOUR_ID_TEXT to R.string.settings_your_id_text,
    SettingsMsg.YOUR_ID_SPOKEN to R.string.settings_your_id_spoken,
    SettingsMsg.YOUR_ID_UNKNOWN to R.string.settings_your_id_unknown,
    SettingsMsg.RAW to R.string.settings_raw,
    SettingsMsg.RAW_TEXT to R.string.settings_raw_text,
    SettingsMsg.ROW_SPOKEN to R.string.settings_row_spoken,
    SettingsMsg.LOG_LINK_OPENED to R.string.settings_log_link_opened,
    SettingsMsg.LOG_LINK_CLOSED to R.string.settings_log_link_closed,
    SettingsMsg.LOG_OVER_BLUETOOTH to R.string.settings_log_over_bluetooth,
    SettingsMsg.LOG_OVER_LAN to R.string.settings_log_over_lan,
    SettingsMsg.LOG_OVER_WIFI_AWARE to R.string.settings_log_over_wifi_aware,
    SettingsMsg.LOG_OVER_WIFI_DIRECT to R.string.settings_log_over_wifi_direct,
    SettingsMsg.LOG_OVER_DIRECT_WIFI to R.string.settings_log_over_direct_wifi,
    SettingsMsg.LOG_OVER_OTHER to R.string.settings_log_over_other,
    SettingsMsg.GUIDE to R.string.guide_show,
    SettingsMsg.REPORT to R.string.report_button,
    SettingsMsg.TERMS to R.string.terms_title,
    SettingsMsg.PRIVACY to R.string.privacy_title,
    SettingsMsg.LICENCES to R.string.licenses,
    SettingsMsg.VERSION to R.string.app_version,
)

internal val SETTINGS_PLURALS: Map<SettingsPlural, Int> = mapOf(
    SettingsPlural.BLOCKED_PEOPLE to R.plurals.settings_blocked_people,
    SettingsPlural.FEEDS_FOLLOWED to R.plurals.settings_feeds_followed,
)

internal class ResourceSettingsTexts(private val resources: Resources) : SettingsTexts {
    override fun text(id: SettingsMsg, vararg args: Any): String = resources.getString(SETTINGS_STRINGS.getValue(id), *args)
    override fun plural(id: SettingsPlural, count: Int, vararg args: Any): String =
        resources.getQuantityString(SETTINGS_PLURALS.getValue(id), count, *args)
}
