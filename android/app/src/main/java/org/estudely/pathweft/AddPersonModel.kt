package org.estudely.pathweft

/** A largest invite plus the share sentence around it. */
internal const val MAX_PASTED_CHARS = QrFrameDecoder.MAX_INTERNET_INVITE_CHARS + 1024

/** Keep surrounding share text out of the bridge. Rust still validates the complete token. */
internal fun inviteToken(text: String): String? {
    if (text.length > MAX_PASTED_CHARS) return null
    return text.splitToSequence(' ', '\n', '\r', '\t')
        // Some apps wrap a link in quotes or brackets, or end the sentence after it.
        .map { it.trim('"', '\'', '<', '>', '(', ')', '[', ']', '.', ',', ';', '!', '?', '“', '”') }
        .firstOrNull { it.startsWith(QrFrameDecoder.INTERNET_INVITE_PREFIX) }
        ?.takeIf { it.length <= QrFrameDecoder.MAX_INTERNET_INVITE_CHARS }
}

internal enum class InviteStep { CONSENT, WAIT, CREATE, RETRY }

/** [networkSettling]: Pathweft has just started, and Android has not yet reported a working network to it. */
internal fun inviteStep(state: String, timedOut: Boolean = false, networkSettling: Boolean = false) = when (state) {
    "off" -> InviteStep.CONSENT
    "on" -> InviteStep.CREATE
    "checking", "starting" -> if (timedOut) InviteStep.RETRY else InviteStep.WAIT
    "waiting_network" -> if (networkSettling && !timedOut) InviteStep.WAIT else InviteStep.RETRY
    else -> InviteStep.RETRY
}

internal enum class AddTarget { TOGETHER, FAR_APART, REQUESTS, GOT_INVITE, INVITES, INTERNET }

internal data class AddPersonRow(
    val target: AddTarget,
    val title: String,
    val text: String,
    val description: String,
    val tone: Tone,
)

internal data class AddPersonScreen(val rows: List<AddPersonRow>)

/** Only visible rows take part in equality, so a status poll need not move TalkBack focus. */
internal object AddPersonModel {
    fun build(
        model: InternetModel?,
        internetLabel: (InternetModel) -> String,
        string: (Int) -> String,
        plural: (Int, Int) -> String,
    ): AddPersonScreen {
        val spoken = string(R.string.settings_row_spoken)
        fun row(target: AddTarget, title: String, text: String, tone: Tone = Tone.NORMAL): AddPersonRow =
            AddPersonRow(target, title, text, spoken.format(title, text), tone)

        val state = model?.state ?: "off"
        val farText = string(when {
            state == "on" -> R.string.add_person_far_on_text
            state == "off" -> R.string.add_person_far_off_text
            else -> R.string.add_person_far_wait_text
        })
        val rows = buildList {
            add(row(AddTarget.TOGETHER, string(R.string.add_person_together_title), string(R.string.add_person_together_text)))
            add(row(AddTarget.FAR_APART, string(R.string.add_person_far_title), farText))
            if (model != null && model.state != "off" && model.requests > 0) {
                add(row(AddTarget.REQUESTS,
                    plural(R.plurals.internet_waiting, model.requests), string(R.string.add_person_review)))
            }
            add(row(AddTarget.GOT_INVITE, string(R.string.add_person_got_invite_title), string(R.string.add_person_got_invite_text)))
            if (model != null && model.state != "off") {
                val invites = model.data.optJSONArray("invites")?.length() ?: 0
                if (invites > 0) add(row(AddTarget.INVITES, string(R.string.internet_invites),
                    plural(R.plurals.add_person_invites_text, invites)))
            }
            add(row(AddTarget.INTERNET, string(R.string.settings_internet), internetLabel(model ?: InternetModel()),
                tone = if (model?.attention == true) Tone.ATTENTION else Tone.NORMAL))
        }
        return AddPersonScreen(rows)
    }
}

/**
 * The "Also chat over the internet" switch of the Add sheet (design 4.5, D-95), with no Android types.
 *
 * On here: the switch starts on, and leaving it on needs no further action (the phones set it up by
 * themselves). Turning it off for this person stops internet chat for them after the contact is saved.
 * Off here: the switch starts off; turning it on asks for the Turn on sheet and changes nothing until
 * that sheet's own Turn on tap has answered, so cancelling it leaves the switch off.
 */
internal class AddInternetSwitch(internetOn: Boolean) {
    var internetOnNow = internetOn
        private set
    var on = internetOn
        private set

    enum class Toggle { APPLIED, NEEDS_TURN_ON_SHEET }
    enum class AfterAdd { NOTHING, REVOKE_AFTER_ADD }

    /** Which explanatory text the sheet shows under the switch. */
    enum class TextKind { ON, OFF }
    val textKind: TextKind get() = if (internetOnNow) TextKind.ON else TextKind.OFF

    fun toggle(requested: Boolean): Toggle {
        if (requested && !internetOnNow) return Toggle.NEEDS_TURN_ON_SHEET
        on = requested
        return Toggle.APPLIED
    }

    /** The Turn on sheet was confirmed and internet chat is on now: the switch goes on with it. */
    fun sheetTurnedOn() {
        internetOnNow = true
        on = true
    }

    fun afterAdd(): AfterAdd = if (!on && internetOnNow) AfterAdd.REVOKE_AFTER_ADD else AfterAdd.NOTHING
}
