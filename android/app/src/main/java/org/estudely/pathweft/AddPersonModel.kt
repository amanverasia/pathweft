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

internal enum class AddTarget { SCAN, PASTE, CARD, INTERNET, INVITE, REQUESTS, INVITES }

internal data class AddPersonRow(
    val target: AddTarget,
    val title: String,
    val text: String,
    val description: String,
    val tone: Tone,
)

internal data class AddPersonScreen(val nearby: List<AddPersonRow>, val internet: List<AddPersonRow>)

/** Only visible rows take part in equality, so a status poll need not move TalkBack focus. */
internal object AddPersonModel {
    fun build(
        model: InternetModel?,
        internetLabel: (InternetModel) -> String,
        string: (Int) -> String,
        plural: (Int, Int) -> String,
    ): AddPersonScreen {
        val spoken = string(R.string.settings_row_spoken)
        fun row(target: AddTarget, titleId: Int, text: String, tone: Tone = Tone.NORMAL): AddPersonRow {
            val title = string(titleId)
            return AddPersonRow(target, title, text, spoken.format(title, text), tone)
        }

        val nearby = listOf(
            row(AddTarget.SCAN, R.string.add_person_scan_title, string(R.string.add_person_scan_text)),
            row(AddTarget.PASTE, R.string.add_person_paste_title, string(R.string.add_person_paste_text)),
            row(AddTarget.CARD, R.string.add_person_show_card, string(R.string.add_person_card_text)),
        )
        val internet = buildList {
            add(row(AddTarget.INVITE, R.string.internet_invite, string(R.string.add_person_invite_text)))
            add(row(AddTarget.INTERNET, R.string.settings_internet, internetLabel(model ?: InternetModel()),
                tone = if (model?.attention == true) Tone.ATTENTION else Tone.NORMAL))
            if (model == null || model.state == "off") return@buildList
            if (model.requests > 0) add(row(AddTarget.REQUESTS, R.string.add_person_requests,
                plural(R.plurals.internet_waiting, model.requests)))
            val invites = model.data.optJSONArray("invites")?.length() ?: 0
            if (invites > 0) add(row(AddTarget.INVITES, R.string.internet_invites, plural(R.plurals.add_person_invites_text, invites)))
        }
        return AddPersonScreen(nearby, internet)
    }
}
