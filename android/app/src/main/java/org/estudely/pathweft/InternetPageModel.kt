package org.estudely.pathweft

/*
 * What the internet page shows (design 4.2): the switch and its state, Set up again when enrollment is missing,
 * what relays see, mobile data, and Advanced (relays, add a relay, forget setup) under a header. Advanced is
 * closed by default, opens by itself when a relay needs attention, and otherwise keeps the owner's choice.
 * No Android types: InternetSettingsActivity only draws the result, and InternetPageModelTest checks every state,
 * with the texts read from the real resources (as SettingsModelTest does for Settings).
 */

/** The colour of the state line under the switch. */
internal enum class InternetPageTone { LIVE, ATTENTION, SOFT }

/** One relay, as the page shows it: the detail text is already resolved by the caller (it holds the checked time). */
internal data class InternetRelayInput(val host: String, val url: String, val detail: String, val custom: Boolean, val verdict: InternetMsg)

/** Everything the page needs, already resolved to plain values. [advancedOpen] null: the owner has not chosen. */
internal data class InternetPageInput(
    val enabled: Boolean,
    val state: String,
    val stateText: String,
    val attention: Boolean,
    val needsEnrollment: Boolean,
    val mobileData: Boolean,
    val customOnly: Boolean,
    val relays: List<InternetRelayInput>,
    val advancedOpen: Boolean? = null,
)

/** Every text of the page. The Android side reads them from `res/values/internet.xml` and `settings.xml`. */
internal enum class InternetPageMsg(val resource: String) {
    TITLE("settings_internet"),
    SWITCH_TITLE("internet_enabled"),
    SWITCH_TEXT("internet_enable_help"),
    SETUP_AGAIN_TEXT("internet_missing"),
    SETUP_AGAIN("internet_reset"),
    RELAYS_SEE_TITLE("internet_relays_see"),
    RELAYS_SEE_TEXT("internet_relays_see_text"),
    HOW("internet_how"),
    MOBILE_TITLE("internet_mobile"),
    MOBILE_TEXT("internet_mobile_help"),
    ADVANCED_TITLE("internet_advanced"),
    ADVANCED_TEXT("internet_advanced_text"),
    RELAYS_CAPTION("internet_relays"),
    ONLY_TITLE("internet_only"),
    ONLY_TEXT("internet_only_help"),
    ADD_TITLE("internet_add"),
    FORGET_TITLE("internet_forget_setup"),
    FORGET_TEXT("internet_forget_setup_text"),
}

internal interface InternetPageTexts {
    fun text(id: InternetPageMsg): String
}

internal sealed interface InternetPageItem {
    val key: String

    data class Switch(override val key: String, val title: String, val text: String, val on: Boolean, val stateText: String, val tone: InternetPageTone) : InternetPageItem
    data class SetupAgain(override val key: String, val text: String, val button: String) : InternetPageItem
    data class RelaysSee(override val key: String, val title: String, val text: String, val link: String) : InternetPageItem
    data class MobileData(override val key: String, val title: String, val text: String, val on: Boolean) : InternetPageItem
    data class AdvancedHeader(override val key: String, val title: String, val text: String, val expanded: Boolean) : InternetPageItem
    data class RelaysCaption(override val key: String, val text: String) : InternetPageItem
    data class Relay(override val key: String, val host: String, val url: String, val detail: String, val custom: Boolean) : InternetPageItem
    data class OnlyRelays(override val key: String, val title: String, val text: String, val on: Boolean) : InternetPageItem
    data class AddRelay(override val key: String, val title: String) : InternetPageItem
    data class Forget(override val key: String, val title: String, val text: String) : InternetPageItem
}

internal object InternetPageModel {
    fun build(input: InternetPageInput, texts: InternetPageTexts): List<InternetPageItem> {
        fun text(id: InternetPageMsg) = texts.text(id)
        val items = mutableListOf<InternetPageItem>()
        val tone = when {
            input.attention -> InternetPageTone.ATTENTION
            input.state == "on" -> InternetPageTone.LIVE
            else -> InternetPageTone.SOFT
        }
        items += InternetPageItem.Switch("switch", text(InternetPageMsg.SWITCH_TITLE), text(InternetPageMsg.SWITCH_TEXT),
            input.enabled, input.stateText, tone)
        if (input.needsEnrollment) items += InternetPageItem.SetupAgain("setup_again",
            text(InternetPageMsg.SETUP_AGAIN_TEXT), text(InternetPageMsg.SETUP_AGAIN))
        items += InternetPageItem.RelaysSee("relays_see", text(InternetPageMsg.RELAYS_SEE_TITLE),
            text(InternetPageMsg.RELAYS_SEE_TEXT), text(InternetPageMsg.HOW))
        items += InternetPageItem.MobileData("mobile_data", text(InternetPageMsg.MOBILE_TITLE),
            text(InternetPageMsg.MOBILE_TEXT), input.mobileData)
        val expanded = input.advancedOpen ?: needsAttention(input)
        items += InternetPageItem.AdvancedHeader("advanced", text(InternetPageMsg.ADVANCED_TITLE),
            text(InternetPageMsg.ADVANCED_TEXT), expanded)
        // Always built, even while collapsed: the page shows and hides this part without rebuilding, so opening
        // or closing Advanced keeps the scroll position and TalkBack focus on the Advanced row.
        items += InternetPageItem.RelaysCaption("relays_caption", text(InternetPageMsg.RELAYS_CAPTION))
        for (relay in input.relays) items += InternetPageItem.Relay("relay:" + relay.url, relay.host, relay.url, relay.detail, relay.custom)
        items += InternetPageItem.OnlyRelays("custom_only", text(InternetPageMsg.ONLY_TITLE),
            text(InternetPageMsg.ONLY_TEXT), input.customOnly)
        items += InternetPageItem.AddRelay("add_relay", text(InternetPageMsg.ADD_TITLE))
        items += InternetPageItem.Forget("forget", text(InternetPageMsg.FORGET_TITLE), text(InternetPageMsg.FORGET_TEXT))
        return items
    }

    /** Advanced opens by itself when a relay needs attention: no relay at all, or a refused relay. */
    fun needsAttention(input: InternetPageInput): Boolean =
        input.state == "no_relay" || input.relays.any { it.verdict == InternetMsg.REFUSED }

    fun advancedExpanded(input: InternetPageInput): Boolean = input.advancedOpen ?: needsAttention(input)
}
