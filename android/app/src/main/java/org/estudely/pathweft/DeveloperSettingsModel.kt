package org.estudely.pathweft

import org.json.JSONObject

/** Formatted subtitle and TalkBack description for the "Your ID" row in Developer & advanced. */
internal data class YourIdRow(val text: String, val spoken: String)

/**
 * Pure-Kotlin formatters for the rows moved out of Settings into Developer & advanced
 * ([SettingsActivity]) under E-120 / D-136: Mailbox, Feeds, and Your ID.
 */
internal object DeveloperSettingsModel {
    /** So many characters of the Node ID are shown; the rest is copied. */
    const val ID_SHOWN = 12

    /**
     * The mailbox lives in the running node, so with the network off only one set up by hand in the raw settings is
     * known. A redeemed mailbox without deposit labels takes nothing for anybody yet, which the owner must know.
     */
    fun mailboxSummary(running: Boolean, settings: JSONObject, status: JSONObject?, texts: SettingsTexts): String {
        val byHand = settings.optJSONObject("mailbox_client") != null
        if (!running) return texts.text(if (byHand) SettingsMsg.MAILBOX_RAW else SettingsMsg.WHEN_ON)
        // The node's status always names it; a status without it is no status yet (or a failed one).
        val mailboxStatus = status?.takeIf { it.has("mailbox_client") } ?: return ""
        val account = MailboxAccount.parse(mailboxStatus.optJSONObject("mailbox_client"))
        return when {
            !account.configured -> texts.text(SettingsMsg.MAILBOX_NONE)
            !account.redeemed -> texts.text(SettingsMsg.MAILBOX_RAW)
            account.labels.isEmpty() -> texts.text(SettingsMsg.MAILBOX_NO_LABELS)
            else -> texts.text(SettingsMsg.MAILBOX_ON)
        }
    }

    /** The node's status counts the feeds that are followed; without feeds (`"enabled": false`) none can be. */
    fun feedsSummary(running: Boolean, status: JSONObject?, texts: SettingsTexts): String {
        if (!running) return texts.text(SettingsMsg.WHEN_ON)
        val feeds = status?.optJSONObject("feeds") ?: return ""
        val followed = feeds.optInt("followed")
        return if (followed <= 0) texts.text(SettingsMsg.NONE) else texts.plural(SettingsPlural.FEEDS_FOLLOWED, followed, followed)
    }

    /** Formats the Node ID row text and TalkBack description (without the ellipsis spoken). */
    fun yourId(id: String, texts: SettingsTexts): YourIdRow {
        val title = texts.text(SettingsMsg.YOUR_ID)
        if (id.isEmpty()) {
            val unknown = texts.text(SettingsMsg.YOUR_ID_UNKNOWN)
            return YourIdRow(unknown, texts.text(SettingsMsg.ROW_SPOKEN, title, unknown))
        }
        val start = id.take(ID_SHOWN)
        val shown = if (id.length > ID_SHOWN) "$start…" else start
        return YourIdRow(texts.text(SettingsMsg.YOUR_ID_TEXT, shown), texts.text(SettingsMsg.YOUR_ID_SPOKEN, start))
    }
}
