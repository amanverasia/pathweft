package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Test

/** Unit tests for the Mailbox, Feeds, and Your ID formatters moved to Developer & advanced (E-120 / D-136). */
class DeveloperSettingsModelTest {
    private val id = "7aaabcb2c18c" + "0".repeat(52)
    private val defaults = JSONObject("""{"name":"Android","listen":"0.0.0.0:0","relay":true,"contacts":[],"routes":[]}""")

    private fun status(mailbox: JSONObject = JSONObject().put("configured", false), followed: Int? = 0): JSONObject =
        JSONObject().put("running", true).put("mailbox_client", mailbox)
            .put("feeds", if (followed == null) JSONObject().put("enabled", false) else JSONObject().put("enabled", true).put("followed", followed))

    private fun redeemed(labels: List<String>) = JSONObject().put("configured", true).put("redeemed", true)
        .put("relay", JSONObject().put("public_key", "ab".repeat(64)).put("address", "192.168.0.5:47001"))
        .put("relay_id", "cd".repeat(32)).put("labels", JSONArray(labels))

    @Test fun theMailboxSaysWhetherARelayKeepsMessagesAndWhetherAnybodyCanLeaveOne() {
        fun mailbox(status: JSONObject?) = DeveloperSettingsModel.mailboxSummary(true, defaults, status, SettingsXmlTexts)
        assertEquals("None. A relay can keep messages for you while you are away.", mailbox(status()))
        assertEquals("On. A relay keeps messages for you while you are away.", mailbox(status(redeemed(listOf("a1b2")))))
        assertEquals("On, but nobody can leave messages there yet.", mailbox(status(redeemed(emptyList()))))
        val byHand = JSONObject().put("configured", true).put("redeemed", false)
        assertEquals("Set up in the raw settings.", mailbox(status(byHand)))
    }

    @Test fun withTheNetworkOffTheMailboxIsKnownOnlyWhenItWasSetUpByHand() {
        assertEquals("Shown when Pathweft is on.", DeveloperSettingsModel.mailboxSummary(false, defaults, null, SettingsXmlTexts))
        val settings = JSONObject(defaults.toString()).put("mailbox_client", JSONObject().put("relay", JSONObject()))
        assertEquals("Set up in the raw settings.", DeveloperSettingsModel.mailboxSummary(false, settings, null, SettingsXmlTexts))
        // Running, but no status yet, or a status that failed: nothing is said yet.
        assertEquals("", DeveloperSettingsModel.mailboxSummary(true, defaults, null, SettingsXmlTexts))
        assertEquals("", DeveloperSettingsModel.mailboxSummary(true, defaults, JSONObject().put("running", true).put("error", "busy"), SettingsXmlTexts))
    }

    @Test fun feedsAreCountedFromTheNodesStatus() {
        fun feeds(status: JSONObject?) = DeveloperSettingsModel.feedsSummary(true, status, SettingsXmlTexts)
        assertEquals("None", feeds(status(followed = 0)))
        assertEquals("Following 1 feed", feeds(status(followed = 1)))
        assertEquals("Following 4 feeds", feeds(status(followed = 4)))
        assertEquals("a node without feeds follows none", "None", feeds(status(followed = null)))
        assertEquals("Shown when Pathweft is on.", DeveloperSettingsModel.feedsSummary(false, null, SettingsXmlTexts))
        assertEquals("", feeds(null))
    }

    @Test fun theIdShowsItsStartAndIsSpokenWithoutTheDots() {
        val row = DeveloperSettingsModel.yourId(id, SettingsXmlTexts)
        assertEquals("7aaabcb2c18c… Tap to copy it", row.text)
        assertEquals("Your ID, beginning 7aaabcb2c18c. Tap to copy it.", row.spoken)
        val unknown = DeveloperSettingsModel.yourId("", SettingsXmlTexts)
        assertEquals("Not known yet", unknown.text)
        assertEquals("Your ID, Not known yet", unknown.spoken)
        val short = DeveloperSettingsModel.yourId("abcdef12", SettingsXmlTexts)
        assertEquals("abcdef12 Tap to copy it", short.text)
        assertEquals("Your ID, beginning abcdef12. Tap to copy it.", short.spoken)
    }
}
