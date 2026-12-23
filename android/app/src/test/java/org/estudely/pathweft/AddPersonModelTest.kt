package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.w3c.dom.Element
import java.io.File
import javax.xml.parsers.DocumentBuilderFactory

class AddPersonModelTest {
    private val strings = mutableMapOf<Int, String>()
    private val plurals = mutableMapOf<Int, Map<String, String>>()

    init {
        val parser = DocumentBuilderFactory.newInstance().newDocumentBuilder()
        for (file in listOf("add_person", "network", "settings", "internet")) {
            val nodes = parser.parse(File("src/main/res/values/$file.xml")).documentElement.childNodes
            for (i in 0 until nodes.length) {
                val node = nodes.item(i) as? Element ?: continue
                val name = node.getAttribute("name")
                when (node.tagName) {
                    "string" -> strings[R.string::class.java.getField(name).getInt(null)] = node.textContent
                    "plurals" -> plurals[R.plurals::class.java.getField(name).getInt(null)] = (0 until node.childNodes.length)
                        .mapNotNull { node.childNodes.item(it) as? Element }.associate { it.getAttribute("quantity") to it.textContent }
                }
            }
        }
    }

    private fun plural(id: Int, count: Int) = plurals.getValue(id).getValue(if (count == 1) "one" else "other").format(count)

    private fun screen(model: InternetModel?): List<AddPersonRow> {
        val page = AddPersonModel.build(model, { status ->
            status.label?.let { strings.getValue(INTERNET_STRINGS.getValue(it)) }
                ?: plural(R.plurals.internet_on, status.relays.count { it.optBoolean("in_use") })
        }, strings::getValue, ::plural)
        val rows = page.rows
        assertEquals(AddTarget.TOGETHER, rows.first().target)
        assertEquals("We’re together", rows.first().title)
        assertEquals("Scan each other’s code. The safest way.", rows.first().text)
        assertEquals(AddTarget.FAR_APART, rows[1].target)
        assertEquals("We’re far apart", rows[1].title)
        assertEquals("I got an invite", rows.single { it.target == AddTarget.GOT_INVITE }.title)
        assertEquals("Open the link they sent, or paste their message here.",
            rows.single { it.target == AddTarget.GOT_INVITE }.text)
        assertEquals(AddTarget.INTERNET, rows.last().target)
        for (row in rows) {
            assertEquals("${row.title}, ${row.text}", row.description)
            if (row.target != AddTarget.INTERNET) assertEquals(Tone.NORMAL, row.tone)
        }
        // Step 3 (design 4.4): the far-apart card and I got an invite both name the link.
        val far = rows.single { it.target == AddTarget.FAR_APART }
        assertTrue(far.text.contains("invite link"))
        assertFalse(far.text.contains("paste"))
        return rows
    }

    private fun model(state: String, reason: String? = null, degraded: Boolean = false, requests: Int = 0, invites: Int = 0) =
        InternetModel(JSONObject().put("enabled", state !in listOf("off", "needs_enrollment")).put("state", state)
            .put("network", JSONObject().put("reason", reason)).put("degraded", degraded)
            .put("relays", JSONArray().put(JSONObject().put("in_use", true)).put(JSONObject()))
            .put("requests", requests).put("invites", JSONArray().apply { repeat(invites) { put(JSONObject()) } }))

    @Test fun offOrAbsentStillOffersInviteAndStatus() {
        checkState(model("off"), "Off")
        assertEquals(screen(null), screen(InternetModel()))
        assertEquals(screen(null), screen(model("off", requests = 1, invites = 1)))
    }

    private fun checkState(model: InternetModel, label: String, attention: Boolean = false) {
        val rows = screen(model)
        assertEquals(listOf(AddTarget.TOGETHER, AddTarget.FAR_APART, AddTarget.GOT_INVITE, AddTarget.INTERNET),
            rows.map { it.target })
        val far = rows[1].text
        assertEquals(when (model.state) {
            "on" -> "Send an invite link in any app."
            "off" -> "Send an invite link. Asks to turn on internet chat first."
            else -> "Send an invite link. Works when internet chat shows On."
        }, far)
        assertEquals("Internet chat", rows.last().title)
        assertEquals(label, rows.last().text)
        assertEquals(if (attention) Tone.ATTENTION else Tone.NORMAL, rows.last().tone)
    }

    @Test fun inviteWaitsOnlyForStartupAndRelayChecks() {
        assertEquals(InviteStep.CONSENT, inviteStep("off"))
        for (state in listOf("starting", "checking")) {
            assertEquals(InviteStep.WAIT, inviteStep(state))
            assertEquals(InviteStep.RETRY, inviteStep(state, timedOut = true))
        }
        assertEquals(InviteStep.CREATE, inviteStep("on"))
        // Just after Pathweft starts, Android has not reported the network yet: wait, but not past the deadline.
        assertEquals(InviteStep.WAIT, inviteStep("waiting_network", networkSettling = true))
        assertEquals(InviteStep.RETRY, inviteStep("waiting_network", timedOut = true, networkSettling = true))
        assertEquals(InviteStep.RETRY, inviteStep("waiting_network"))
        for (state in listOf("waiting_network", "no_relay", "stopped", "needs_enrollment", "unknown"))
            assertEquals(InviteStep.RETRY, inviteStep(state))
    }

    @Test fun inviteAlwaysComesFirstAlongsideCurrentStatus() {
        checkState(model("stopped"), "Starts when Pathweft is on")
        checkState(model("needs_enrollment"), "Needs setting up again", attention = true)
        checkState(model("checking"), "Checking relays…")
        checkState(model("starting"), "Starting…")
        checkState(model("no_relay"), "No relay available. Check your relay list or add a relay.", attention = true)
        checkState(model("on"), "On · 1 relay")
        checkState(model("on", degraded = true), "On · some relays did not answer")
    }

    @Test fun waitingExplainsEachNetworkReason() {
        fun waiting(reason: String) = model("waiting_network", reason)
        checkState(waiting("no_network"), "Waiting for internet")
        for (reason in listOf("not_validated", "suspended"))
            checkState(waiting(reason), "Waiting for a working internet connection")
        checkState(waiting("captive"), "Sign in to this Wi-Fi first")
        checkState(waiting("blocked"), "Allow background data for Pathweft in Android settings.", attention = true)
        checkState(waiting("roaming"), "Paused while roaming")
        checkState(waiting("cellular"), "Connect to Wi-Fi or turn on Use mobile data in Internet chat.")
        checkState(waiting("metered"), "Use an unmetered network or turn on Use mobile data in Internet chat.")
    }

    @Test fun requestsAndActiveInvitesAppearIndependentlyInOrder() {
        val both = screen(model("starting", requests = 2, invites = 2))
        assertEquals(listOf(AddTarget.TOGETHER, AddTarget.FAR_APART, AddTarget.REQUESTS, AddTarget.GOT_INVITE,
            AddTarget.INVITES, AddTarget.INTERNET), both.map { it.target })
        assertEquals("2 internet requests are waiting, Review", both[2].description)
        assertEquals("Review", both[2].text)
        assertEquals("Active invites, 2 invites can still be used", both[4].description)
        assertEquals("1 invite can still be used", screen(model("on", invites = 1)).single { it.target == AddTarget.INVITES }.text)
        assertEquals("1 internet request is waiting", screen(model("on", requests = 1)).single { it.target == AddTarget.REQUESTS }.title)
        // Off shows neither, even with counts carried in the snapshot.
        assertEquals(listOf(AddTarget.TOGETHER, AddTarget.FAR_APART, AddTarget.GOT_INVITE, AddTarget.INTERNET),
            screen(model("off", requests = 1, invites = 1)).map { it.target })
    }

    @Test fun shareMessageAndBareInviteGiveTheSameFirstToken() {
        val token = QrFrameDecoder.INTERNET_INVITE_PREFIX + "test"
        val message = strings.getValue(R.string.add_person_share).replace("\\n", "\n").format(token)
        assertTrue(message.startsWith("Chat with me on Pathweft!"))
        assertEquals(token, inviteToken(message))
        assertEquals(token, inviteToken(" \n$token  "))
        assertEquals(token, inviteToken("hello\t$token\r\n${token}2"))
        assertEquals(null, inviteToken("embedded$token"))
        assertEquals(null, inviteToken(QrFrameDecoder.CARD_PREFIX + "test"))
        assertEquals(null, inviteToken(""))
        assertEquals(token, inviteToken("Here: \"$token\"."))
        assertEquals(token, inviteToken("<$token>"))
    }

    @Test fun oversizedInputIsNeverTruncatedIntoAnInvite() {
        val limit = QrFrameDecoder.MAX_INTERNET_INVITE_CHARS
        val token = QrFrameDecoder.INTERNET_INVITE_PREFIX.padEnd(limit, 'a')
        assertEquals(token, inviteToken(token))
        assertEquals(null, inviteToken(token + "b"))
        // The largest invite still works inside the shared message.
        assertEquals(token, inviteToken("Chat with me on Pathweft! Paste this message.\n\n$token"))
        assertEquals(null, inviteToken("a".repeat(MAX_PASTED_CHARS) + " " + token))
    }
}
