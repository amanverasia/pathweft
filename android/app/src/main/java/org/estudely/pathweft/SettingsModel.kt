package org.estudely.pathweft

import org.json.JSONObject

/*
 * What the Settings place shows (D-56, mine/settings-*.png): four switches, the rows that lead on, and at the end what
 * Google Play asks for and the version. Worked out from the saved settings, the node's status and what was read. No
 * Android types: SettingsPlaceActivity only draws the result, and SettingsModelTest checks every state.
 */

/**
 * The switches of the place. All but [START_BY_ITSELF] and [SHOW_NAMES] are node switches ([NodeSwitches]), saved
 * with the settings; those two are plain app preferences. [SHOW_NAMES] (D-96) is off by default.
 */
internal enum class SettingsSwitch(val nodeKey: String?) {
    START_BY_ITSELF(null),
    FIND_PATHS(NodeSwitches.DISCOVERY),
    PROTECT_LINKS(NodeSwitches.PROTECTED_LINKS),
    CHANGE_KEYS(NodeSwitches.FORWARD_SECRECY),
    SHOW_NAMES(null),
}

/** What Android says about Pathweft in the background. Read by `KeepRunning`; UNKNOWN when it cannot be read. */
internal enum class KeepRunningState { BACKGROUND_RESTRICTED, MAY_PAUSE, ALLOWED, UNKNOWN }

/** Where a row leads. */
// delivery check (D-94): DELIVERY_CHECK_SENT
internal enum class SettingsTarget { BLOCKED_PEOPLE, MAILBOX, INTERNET, FEEDS, YOUR_ID, RAW, GUIDE, REPORT, TERMS, PRIVACY, LICENCES, DELIVERY_CHECK_SENT }

internal data class SettingsInput(
    /** The node runs. */
    val running: Boolean,
    /** The saved settings of the node, as `NodeController.settings()` gives them. */
    val settings: JSONObject,
    /** The node's last `status` while it runs (`NodeController.snapshot`); null with the network off. */
    val status: JSONObject? = null,
    val startByItself: Boolean = true,
    /** What the owner just switched, shown until the change is saved or failed. */
    val pending: Map<SettingsSwitch, Boolean> = emptyMap(),
    /** This phone's node ID; empty while it is not known (not read yet, or an older identity waits). */
    val ownId: String = "",
    /** How many people are blocked; null until the list was read. */
    val blocked: Int? = null,
    val version: String,
    val internetText: String = "",
    /** Internet chat is on. */
    val internetOn: Boolean = false,
    /** A relay needs attention: the Internet chat text is shown in the attention colour. */
    val internetAttention: Boolean = false,
    /** Internet chat is off (not merely unread yet). */
    val internetOff: Boolean = false,
    // delivery check (D-94)
    val deliveryCheck: DeliveryCheckStatus = DeliveryCheckStatus.UNAVAILABLE,
    val deliveryCheckTexts: DeliveryCheckTexts? = null,
    val deliveryCheckNowMs: Long = System.currentTimeMillis(),
    val deliveryCheckTimeZone: java.util.TimeZone = java.util.TimeZone.getDefault(),
    // iroh trial (D-97)
    val directCheck: DirectStatus = DirectStatus.UNAVAILABLE,
    val directCheckTexts: DirectTexts? = null,
    val directCheckFailed: Boolean = false,
    /** "Show names in notifications" (D-96): a plain app preference, off unless the owner turned it on. */
    val showNames: Boolean = false,
    /** What Android says about Pathweft in the background; UNKNOWN until it was read (or when it cannot be). */
    val keepRunning: KeepRunningState = KeepRunningState.UNKNOWN,
)

internal sealed interface SettingsItem {
    val key: String

    data class Toggle(override val key: String, val switch: SettingsSwitch, val title: String, val text: String, val on: Boolean) : SettingsItem

    // delivery check (D-94)
    data class DeliveryCheckToggle(override val key: String, val title: String, val text: String, val on: Boolean) : SettingsItem

    // iroh trial (D-97)
    data class DirectToggle(override val key: String, val title: String, val text: String, val on: Boolean) : SettingsItem

    /**
     * A row that leads on. [text] null: the row has its title only. Empty: not known yet, and the row keeps its room,
     * so that nothing below moves when it comes. [description] is what TalkBack says for the whole row.
     */
    data class Link(override val key: String, val target: SettingsTarget, val title: String, val text: String?, val description: String) : SettingsItem

    /** The "Keep Pathweft running" row: its text is what Android says about Pathweft in the background. */
    data class KeepRunning(override val key: String, val title: String, val text: String, val description: String, val attention: Boolean, val state: KeepRunningState) : SettingsItem

    /** The split Internet chat row: the words open the page, the switch turns internet chat on or off. */
    data class InternetToggle(override val key: String, val title: String, val text: String, val description: String, val on: Boolean, val attention: Boolean) : SettingsItem

    /** Room between the rows of the design and the rows about the app. */
    data class Gap(override val key: String) : SettingsItem

    data class Caption(override val key: String, val text: String) : SettingsItem
}

internal data class SettingsScreen(val title: String, val items: List<SettingsItem>)

/** Every text of the place. The Android side reads them from `res/values/settings.xml`, and the few shared ones from their files. */
internal enum class SettingsMsg(val resource: String) {
    TITLE("settings_title"),
    START_BY_ITSELF("settings_start_by_itself"),
    START_BY_ITSELF_TEXT("settings_start_by_itself_text"),
    FIND_PATHS("settings_find_paths"),
    FIND_PATHS_TEXT("settings_find_paths_text"),
    PROTECT_LINKS("settings_protect_links"),
    PROTECT_LINKS_TEXT("settings_protect_links_text"),
    CHANGE_KEYS("settings_change_keys"),
    CHANGE_KEYS_TEXT("settings_change_keys_text"),
    SHOW_NAMES("settings_show_names"),
    SHOW_NAMES_TEXT("settings_show_names_text"),
    KEEP_RUNNING("settings_keep_running"),
    KEEP_RUNNING_STOPPED("settings_keep_running_stopped"),
    KEEP_RUNNING_MAY_PAUSE("settings_keep_running_may_pause"),
    KEEP_RUNNING_ALLOWED("settings_keep_running_allowed"),
    KEEP_RUNNING_UNKNOWN("settings_keep_running_unknown"),
    KEEP_RUNNING_DIALOG("settings_keep_running_dialog"),
    KEEP_RUNNING_DIALOG_LEGACY("settings_keep_running_dialog_legacy"),
    KEEP_RUNNING_DIALOG_ALLOWED("settings_keep_running_dialog_allowed"),
    KEEP_RUNNING_OPEN("settings_keep_running_open"),
    KEEP_RUNNING_NOT_NOW("settings_keep_running_not_now"),
    KEEP_RUNNING_FAILED("settings_keep_running_failed"),
    BLOCKED("settings_blocked"),
    NONE("settings_none"),
    MAILBOX("settings_mailbox"),
    INTERNET("settings_internet"),
    INTERNET_OFF("settings_internet_off"),
    INTERNET_OPEN_SPOKEN("settings_internet_open_spoken"),
    MAILBOX_NONE("settings_mailbox_none"),
    MAILBOX_ON("settings_mailbox_on"),
    MAILBOX_NO_LABELS("settings_mailbox_no_labels"),
    MAILBOX_RAW("settings_mailbox_raw"),
    FEEDS("settings_feeds"),
    WHEN_ON("settings_when_on"),
    YOUR_ID("settings_your_id"),
    YOUR_ID_TEXT("settings_your_id_text"),
    YOUR_ID_SPOKEN("settings_your_id_spoken"),
    YOUR_ID_UNKNOWN("settings_your_id_unknown"),
    RAW("settings_raw"),
    RAW_TEXT("settings_raw_text"),
    ROW_SPOKEN("settings_row_spoken"),
    LOG_LINK_OPENED("settings_log_link_opened"),
    LOG_LINK_CLOSED("settings_log_link_closed"),
    LOG_OVER_BLUETOOTH("settings_log_over_bluetooth"),
    LOG_OVER_LAN("settings_log_over_lan"),
    LOG_OVER_WIFI_AWARE("settings_log_over_wifi_aware"),
    LOG_OVER_WIFI_DIRECT("settings_log_over_wifi_direct"),
    LOG_OVER_DIRECT_WIFI("settings_log_over_direct_wifi"),
    LOG_OVER_OTHER("settings_log_over_other"),
    REPORT("report_button"),
    GUIDE("guide_show"),
    TERMS("terms_title"),
    PRIVACY("privacy_title"),
    LICENCES("licenses"),
    VERSION("app_version"),
}

/** The texts that have a number in them: the form follows the number. */
internal enum class SettingsPlural(val resource: String) {
    BLOCKED_PEOPLE("settings_blocked_people"),
    FEEDS_FOLLOWED("settings_feeds_followed"),
}

internal interface SettingsTexts {
    fun text(id: SettingsMsg, vararg args: Any): String
    fun plural(id: SettingsPlural, count: Int, vararg args: Any): String
}

internal object SettingsModel {
    /** So many characters of the ID are shown; the rest is copied. */
    private const val ID_SHOWN = 12

    fun build(input: SettingsInput, texts: SettingsTexts): SettingsScreen {
        val items = mutableListOf<SettingsItem>()
        items += toggles(input, texts)
        // Directly after the four switches, before the delivery check row: what Android says about the background.
        items += keepRunning(input, texts)
        // delivery check (D-94)
        val delivery = DeliveryCheck.settingsItems(input.deliveryCheck, input.deliveryCheckTexts, input.deliveryCheckNowMs, input.deliveryCheckTimeZone)
        items += delivery.take(1)
        // iroh trial (D-97): directly under "Help test delivery".
        items += DirectCheck.settingsItems(input.deliveryCheck, input.directCheck, input.directCheckTexts,
            input.deliveryCheckTexts, input.deliveryCheckNowMs, input.deliveryCheckTimeZone, input.directCheckFailed)
        items += delivery.drop(1)
        // Directly after the four switches, as in picture 01: internet chat is a switch first, a page second.
        items += internetToggle(input, texts)
        items += link(SettingsTarget.BLOCKED_PEOPLE, texts.text(SettingsMsg.BLOCKED), blocked(input.blocked, texts), texts)
        items += link(SettingsTarget.MAILBOX, texts.text(SettingsMsg.MAILBOX), mailbox(input, texts), texts)
        items += link(SettingsTarget.FEEDS, texts.text(SettingsMsg.FEEDS), feeds(input, texts), texts)
        items += yourId(input.ownId, texts)
        items += link(SettingsTarget.RAW, texts.text(SettingsMsg.RAW), texts.text(SettingsMsg.RAW_TEXT), texts)
        items += SettingsItem.Gap("gap")
        items += link(SettingsTarget.GUIDE, texts.text(SettingsMsg.GUIDE), null, texts)
        items += link(SettingsTarget.REPORT, texts.text(SettingsMsg.REPORT), null, texts)
        items += link(SettingsTarget.TERMS, texts.text(SettingsMsg.TERMS), null, texts)
        items += link(SettingsTarget.PRIVACY, texts.text(SettingsMsg.PRIVACY), null, texts)
        items += link(SettingsTarget.LICENCES, texts.text(SettingsMsg.LICENCES), null, texts)
        items += SettingsItem.Caption("version", texts.text(SettingsMsg.VERSION, input.version))
        return SettingsScreen(texts.text(SettingsMsg.TITLE), items)
    }

    /** What a switch shows: the owner's latest choice while it is being saved, otherwise what is saved. */
    fun isOn(switch: SettingsSwitch, input: SettingsInput): Boolean = input.pending[switch] ?: when (switch) {
        SettingsSwitch.START_BY_ITSELF -> input.startByItself
        SettingsSwitch.FIND_PATHS -> NodeSwitches.discovery(input.settings)
        SettingsSwitch.PROTECT_LINKS -> NodeSwitches.protectedLinks(input.settings)
        SettingsSwitch.CHANGE_KEYS -> NodeSwitches.forwardSecrecy(input.settings)
        SettingsSwitch.SHOW_NAMES -> input.showNames
    }

    /** Whether a change the owner made is saved now, so the switch can show the saved value again. */
    fun settled(switch: SettingsSwitch, wanted: Boolean, input: SettingsInput): Boolean =
        isOn(switch, input.copy(pending = emptyMap())) == wanted

    /**
     * E-116: pick the delivery-check and direct-test statuses to show in Settings. While Pathweft
     * is off or still starting (no live status yet), show the saved app preferences instead of
     * dropping the rows.
     */
    fun resolveCheckStatuses(
        running: Boolean,
        liveDelivery: DeliveryCheckStatus,
        liveDirect: DirectStatus,
        hasDeliveryTestBridge: Boolean = false,
        hasDirectTestBridge: Boolean = false,
        appKey: String = DeliveryCheckKey.current(),
    ): Pair<DeliveryCheckStatus, DirectStatus> {
        val delivery = when {
            hasDeliveryTestBridge -> liveDelivery
            !running -> CheckPrefs.deliveryOfflineStatus(appKey)
            liveDelivery.available || liveDelivery.damaged -> liveDelivery
            else -> CheckPrefs.deliveryOfflineStatus(appKey)
        }
        val direct = when {
            hasDirectTestBridge -> liveDirect
            !running -> CheckPrefs.directOfflineStatus(delivery.on)
            liveDirect.available || liveDirect.on || liveDirect.stopped -> liveDirect
            else -> CheckPrefs.directOfflineStatus(delivery.on)
        }
        return delivery to direct
    }

    private fun toggles(input: SettingsInput, texts: SettingsTexts): List<SettingsItem.Toggle> = listOf(
        Triple(SettingsSwitch.START_BY_ITSELF, SettingsMsg.START_BY_ITSELF, SettingsMsg.START_BY_ITSELF_TEXT),
        Triple(SettingsSwitch.FIND_PATHS, SettingsMsg.FIND_PATHS, SettingsMsg.FIND_PATHS_TEXT),
        Triple(SettingsSwitch.PROTECT_LINKS, SettingsMsg.PROTECT_LINKS, SettingsMsg.PROTECT_LINKS_TEXT),
        Triple(SettingsSwitch.CHANGE_KEYS, SettingsMsg.CHANGE_KEYS, SettingsMsg.CHANGE_KEYS_TEXT),
        Triple(SettingsSwitch.SHOW_NAMES, SettingsMsg.SHOW_NAMES, SettingsMsg.SHOW_NAMES_TEXT),
    ).map { (switch, title, text) ->
        SettingsItem.Toggle("switch:" + switch.name.lowercase(), switch, texts.text(title), texts.text(text), isOn(switch, input))
    }

    private fun keepRunning(input: SettingsInput, texts: SettingsTexts): SettingsItem.KeepRunning {
        val title = texts.text(SettingsMsg.KEEP_RUNNING)
        val (message, attention) = when (input.keepRunning) {
            KeepRunningState.BACKGROUND_RESTRICTED -> SettingsMsg.KEEP_RUNNING_STOPPED to true
            KeepRunningState.MAY_PAUSE -> SettingsMsg.KEEP_RUNNING_MAY_PAUSE to false
            KeepRunningState.ALLOWED -> SettingsMsg.KEEP_RUNNING_ALLOWED to false
            KeepRunningState.UNKNOWN -> SettingsMsg.KEEP_RUNNING_UNKNOWN to false
        }
        val text = texts.text(message)
        return SettingsItem.KeepRunning("row:keep_running", title, text,
            texts.text(SettingsMsg.ROW_SPOKEN, title, text), attention, input.keepRunning)
    }

    private fun internetToggle(input: SettingsInput, texts: SettingsTexts): SettingsItem.InternetToggle {
        val title = texts.text(SettingsMsg.INTERNET)
        val text = if (input.internetOff || (!input.internetOn && input.internetText.isEmpty()))
            texts.text(SettingsMsg.INTERNET_OFF) else input.internetText
        return SettingsItem.InternetToggle("row:internet", title, text,
            texts.text(SettingsMsg.INTERNET_OPEN_SPOKEN, title, text), input.internetOn, input.internetAttention)
    }

    private fun link(target: SettingsTarget, title: String, text: String?, texts: SettingsTexts, spoken: String? = null) =
        SettingsItem.Link("row:" + target.name.lowercase(), target, title, text,
            spoken ?: if (text.isNullOrEmpty()) title else texts.text(SettingsMsg.ROW_SPOKEN, title, text))

    private fun blocked(count: Int?, texts: SettingsTexts): String = when {
        count == null -> ""
        count <= 0 -> texts.text(SettingsMsg.NONE)
        else -> texts.plural(SettingsPlural.BLOCKED_PEOPLE, count, count)
    }

    /**
     * The mailbox lives in the running node, so with the network off only one set up by hand in the raw settings is
     * known. A redeemed mailbox without deposit labels takes nothing for anybody yet, which the owner must know.
     */
    private fun mailbox(input: SettingsInput, texts: SettingsTexts): String {
        val byHand = input.settings.optJSONObject("mailbox_client") != null
        if (!input.running) return texts.text(if (byHand) SettingsMsg.MAILBOX_RAW else SettingsMsg.WHEN_ON)
        // The node's status always names it; a status without it is no status yet (or a failed one).
        val status = input.status?.takeIf { it.has("mailbox_client") } ?: return ""
        val account = MailboxAccount.parse(status.optJSONObject("mailbox_client"))
        return when {
            !account.configured -> texts.text(SettingsMsg.MAILBOX_NONE)
            !account.redeemed -> texts.text(SettingsMsg.MAILBOX_RAW)
            account.labels.isEmpty() -> texts.text(SettingsMsg.MAILBOX_NO_LABELS)
            else -> texts.text(SettingsMsg.MAILBOX_ON)
        }
    }

    /** The node's status counts the feeds that are followed; without feeds (`"enabled": false`) none can be. */
    private fun feeds(input: SettingsInput, texts: SettingsTexts): String {
        if (!input.running) return texts.text(SettingsMsg.WHEN_ON)
        val feeds = input.status?.optJSONObject("feeds") ?: return ""
        val followed = feeds.optInt("followed")
        return if (followed <= 0) texts.text(SettingsMsg.NONE) else texts.plural(SettingsPlural.FEEDS_FOLLOWED, followed, followed)
    }

    private fun yourId(id: String, texts: SettingsTexts): SettingsItem.Link {
        val title = texts.text(SettingsMsg.YOUR_ID)
        if (id.isEmpty()) return link(SettingsTarget.YOUR_ID, title, texts.text(SettingsMsg.YOUR_ID_UNKNOWN), texts)
        val start = id.take(ID_SHOWN)
        val shown = if (id.length > ID_SHOWN) "$start…" else start
        return link(SettingsTarget.YOUR_ID, title, texts.text(SettingsMsg.YOUR_ID_TEXT, shown), texts,
            texts.text(SettingsMsg.YOUR_ID_SPOKEN, start))
    }
}
