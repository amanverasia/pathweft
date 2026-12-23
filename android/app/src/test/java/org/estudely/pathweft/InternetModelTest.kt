package org.estudely.pathweft

import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test

class InternetModelTest {
    private val fixture = """{
  "state": "on",
  "enabled": true, "mobile_data": false, "custom_only": false, "revision": 8,
  "network": {"known": true, "eligible": true, "reason": "ok"},
  "degraded": false,
  "relays": [{"url":"wss://nos.lol/","host":"nos.lol","source":"default",
              "verdict":"open","reason":null,"checked_at":1797600000,
              "checking":false,"retry_after":null,"in_use":true,"advertised":true}],
  "contacts": [{"contact":"<node id>","public_key":"<key>",
                "state":"active","expires":1800192000}],
  "invites": [{"id":"<64 hex>","expires":1797686400,"requests":1}],
  "requests": 1,
  "relay_changes": 0,
  "messages": {"<message uuid>": "waiting_for_recipient"}
}"""
    private fun fake(command: String): JSONObject {
        check(command == "internet_status")
        return JSONObject().put("ok", true).put("result", JSONObject(fixture))
    }

    @Test fun temporaryPinsNeverReplaceOrDuplicateSavedKeys() {
        val saved = """{"contacts":["local"]}"""
        fun keys(state: String, key: String): List<String> {
            val row = JSONObject(fixture)
            row.getJSONArray("contacts").getJSONObject(0).put("state", state).put("public_key", key)
            val view = JSONObject(InternetModel(row).contactSettings(saved)).getJSONArray("contacts")
            return List(view.length()) { view.getString(it) }
        }
        assertEquals(listOf("local", "remote"), keys("active", "remote"))
        assertEquals(listOf("local"), keys("active", "local"))
        assertEquals(listOf("local"), keys("waiting_for_them", "remote"))
        assertEquals(listOf("local"), keys("setting_up", "remote"))
        assertEquals(listOf("local"), keys("incomplete", "remote"))
        assertEquals(saved, InternetModel().contactSettings(saved))
    }

    /** Owner, 20 Dec 2026 (D-78): only active connections that are not saved yet are saved as contacts. */
    @Test fun onlyActiveUnsavedConnectionsAreSaved() {
        fun model(state: String, key: String) = InternetModel(JSONObject(fixture).also {
            it.getJSONArray("contacts").getJSONObject(0).put("state", state).put("public_key", key)
        })
        assertEquals(listOf("remote"), model("active", "remote").unsaved(setOf("local")))
        assertEquals(emptyList<String>(), model("active", "local").unsaved(setOf("local")))
        for (state in listOf("setting_up", "waiting_for_them", "incomplete"))
            assertEquals(emptyList<String>(), model(state, "remote").unsaved(setOf("local")))
        assertEquals(emptyList<String>(), model("active", "").unsaved(emptySet()))
        assertTrue(model("active", "remote").connected("remote"))
        assertFalse(model("setting_up", "remote").connected("remote"))
        assertFalse(model("active", "remote").connected("other"))
    }

    @Test fun privateRequestNotice() {
        assertEquals(android.app.Notification.VISIBILITY_SECRET, ChatNotifications.PRIVATE_VISIBILITY)
        assertEquals(R.string.internet_notice, ChatNotifications.requestTitle)
        assertEquals(R.string.internet_review_notice, ChatNotifications.requestBody)
    }

    @Test fun contract() {
        val data = fake("internet_status").getJSONObject("result")
        val model = InternetModel(data)
        assertTrue(model.reaches("<node id>"))
        assertNull(model.label)
        assertEquals(1, model.requests)
        assertEquals(InternetMsg.entries.toSet(), INTERNET_STRINGS.keys)
        assertFalse(InternetModel().enabled)
        for (state in listOf("off", "stopped", "needs_enrollment", "checking", "starting", "no_relay")) {
            assertEquals(state.uppercase(), InternetModel(data.put("state", state)).label?.name)
        }
        data.put("state", "waiting_network")
        for (reason in listOf("no_network", "blocked", "captive", "not_validated", "suspended", "roaming", "cellular", "metered")) {
            data.getJSONObject("network").put("reason", reason)
            val waiting = InternetModel(data)
            assertEquals(if (reason == "suspended") "NOT_VALIDATED" else reason.uppercase(), waiting.label?.name)
            assertEquals(reason == "blocked", waiting.attention)
        }
        for (v in listOf("unchecked", "open", "auth_one_key", "refused", "not_stored", "unreadable"))
            assertEquals(v.uppercase(), model.verdict(model.relays.single().put("verdict", v)).name)
        for (state in listOf("active", "setting_up", "waiting_for_them", "incomplete")) {
            model.contacts.values.single().put("state", state)
            assertEquals(state.uppercase(), model.contact("<node id>")?.name)
        }
    }

    @Test fun relayCheckAgeUsesSecondsAndHandlesClockChanges() {
        assertEquals(RelayAge.UNKNOWN, relayAge(0, 100))
        assertEquals(RelayAge.UNKNOWN, relayAge(101, 100))
        assertEquals(RelayAge.JUST_NOW, relayAge(100, 100))
        assertEquals(RelayAge.JUST_NOW, relayAge(41, 100))
        assertEquals(RelayAge.OLDER, relayAge(40, 100))
    }

    @Test fun failedRecheckKeepsPriorResultUntilCheckingAgain() {
        val model = InternetModel(JSONObject(fixture))
        val row = model.relays.single()
        assertFalse(model.showRetry(row))
        row.put("retry_after", 1797603600)
        assertEquals(InternetMsg.OPEN, model.verdict(row))
        assertTrue(model.showRetry(row))
        assertEquals(R.string.internet_retry, model.retryText(row))
        row.put("suspect", true)
        assertEquals(R.string.internet_recheck, model.retryText(row))
        row.put("checking", true)
        assertEquals(null, model.retryText(row))
        row.put("checking", false)
        row.put("verdict", "unchecked")
        assertEquals(InternetMsg.CHECK_FAILED, model.verdict(row))
        assertFalse(model.showRetry(row))
        row.put("checking", true)
        assertEquals(InternetMsg.TESTING, model.verdict(row))
        assertFalse(model.showRetry(row))
    }

    @Test fun errorsGiveSpecificActionsAndHideUnknownDetails() {
        assertEquals(R.string.internet_turn_on, internetError("internet:off"))
        assertEquals(R.string.internet_busy, internetError("internet:busy"))
        assertEquals(R.string.internet_default_fixed, internetError("internet:default_relay"))
        assertEquals(R.string.internet_check_network, internetError("internet:no_network"))
        assertEquals(R.string.internet_too_large, internetError("internet:too_large"))
        assertEquals(R.string.internet_failed, internetError("internet:unexpected detail"))
    }

    @Test fun onlyNodeReceiptsDeliver() {        val model = InternetModel(JSONObject(fixture))
        val id = "<message uuid>"
        for (state in listOf("queued", "in_flight", "unconfirmed"))
            assertEquals(ChatMsg.INTERNET_LEFT, model.detail(id, state, "other", true))
        val messages = model.data.getJSONObject("messages")
        for (status in listOf("waiting_for_recipient", "delivered", "pending", "no_relay", "size_failure")) {
            messages.put(id, status)
            assertNull(model.detail(id, "delivered", "other", true))
            assertEquals(when (status) {
                "waiting_for_recipient" -> ChatMsg.INTERNET_LEFT
                "no_relay" -> ChatMsg.INTERNET_NONE
                "size_failure" -> ChatMsg.INTERNET_SIZE
                else -> null
            }, model.detail(id, "queued", "other", true))
        }
        messages.remove(id)
        assertEquals(ChatMsg.INTERNET_INVITE, model.detail(id, "queued", "other", true))
        assertNull(model.detail(id, "queued", "other", false))
        model.data.put("state", "waiting_network").getJSONObject("network").put("reason", "cellular")
        assertEquals(ChatMsg.INTERNET_COST, InternetModel(model.data).detail(id, "queued", "other", true))
    }

    /** 5E: the bridge's bounded group delivery map, read per message and member, only while internet chat is on. */
    @Test fun groupDeliveryStatusIsReadPerMessageAndMember() {
        val data = JSONObject(fixture).put("group_deliveries", JSONObject()
            .put("m1", JSONObject().put("<member a>", "waiting_for_recipient").put("<member b>", "no_relay"))
            .put("m2", JSONObject().put("<member a>", "size_failure")))
        val model = InternetModel(data)
        assertEquals("waiting_for_recipient", model.groupDelivery("m1", "<member a>"))
        assertEquals("no_relay", model.groupDelivery("m1", "<member b>"))
        assertEquals("size_failure", model.groupDelivery("m2", "<member a>"))
        assertNull("another message", model.groupDelivery("m2", "<member b>"))
        assertNull("another member", model.groupDelivery("m1", "<member c>"))
        assertNull("no such message", model.groupDelivery("m3", "<member a>"))
        // The field absent, and internet chat off: nothing changes on screen.
        assertNull(InternetModel(JSONObject(fixture)).groupDelivery("m1", "<member a>"))
        data.put("enabled", false)
        assertNull(InternetModel(data).groupDelivery("m1", "<member a>"))
        assertTrue("a binding is known also while internet chat is off", InternetModel(data).bound("<node id>"))
        assertFalse(InternetModel(data).bound("<nobody>"))
    }
}
