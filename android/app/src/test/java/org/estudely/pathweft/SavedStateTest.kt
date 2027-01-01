package org.estudely.pathweft

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** E-132: the app side of the clean break resets everything that points to contacts, chats, groups or messages. */
class SavedStateTest {
    private class Store {
        val prefs = mutableMapOf<String, FakePrefs>()
        fun get(name: String): FakePrefs = prefs.getOrPut(name) { FakePrefs() }
        fun open(name: String): FakePrefs = get(name)
        val provider: (String) -> FakePrefs = { get(it) }
    }

    private fun legacy(store: Store) {
        store.get("chat_read").map["owner"] = "me"
        store.get("chat_read").map["message_notice"] = "{}"
        store.get("chat_read").map["p:friend"] = "[\"m1\"]"
        store.get("chat_mutes").map["mutes"] = "{}"
        store.get("photo_arrivals").map["rows"] = "{}"
        store.get("safety_code_marks").map["mark:friend"] = "checked"
        store.get("reply_drafts").map["drafts"] = "{}"
        store.get("group_actions").map["blocked_names"] = "{}"
        store.get("group_actions").map["delete_contact"] = "{}"
        store.get("secure_sessions").map["restart_ui"] = "{}"
        store.get("app_access").map["records"] = "{}"
        store.get("app_removals").map["removed_apps"] = "[]"
        store.get("contacts").map["names"] = "{\"key\":\"Friend\"}"
        store.get("contacts").map["own_name"] = "Me"
        store.get("terms").map["agreed"] = Terms.VERSION
        store.get("central").map["enabled"] = false
        store.get("starts_again").map["network"] = true
        store.get("identity").map["marker"] = "kept"
        store.get("internet").map["invite_name:abc"] = "Friend"
        store.get("internet").map["notified_requests"] = 3
        store.get("internet").map["other"] = "kept"
        store.get("nearby").map["met_in_nearby"] = setOf("friend")
        store.get("nearby").map["pending_block_name"] = "Friend"
        store.get("nearby").map["ask_cards"] = "{}"
        store.get("nearby").map["rules"] = 1
        store.get("nearby").map["on"] = true
        store.get("nearby").map["notifications"] = true
        store.get("node").map["settings"] = JSONObject()
            .put("name", "My phone").put("listen", "0.0.0.0:0").put("relay", true)
            .put("contacts", listOf("key")).put("routes", listOf(JSONObject().put("destination", "id")))
            .put("links", listOf(JSONObject().put("address", "127.0.0.1:1")))
            .put("mailbox_client", JSONObject().put("relay", JSONObject()))
            .put("nearby", true).put("discovery", true).toString()
    }

    @Test fun aMissingMarkerResetsPeopleStateAndKeepsSettingsAndOwnName() {
        val store = Store()
        legacy(store)
        assertTrue(SavedState.prepare(store.provider))
        for (name in listOf("chat_read", "chat_mutes", "photo_arrivals", "safety_code_marks",
            "reply_drafts", "group_actions", "secure_sessions", "app_access", "app_removals")) {
            assertTrue("$name is cleared", store.get(name).map.isEmpty())
        }
        assertFalse(store.get("contacts").map.containsKey("names"))
        assertEquals("Me", store.get("contacts").map["own_name"])
        assertEquals(Terms.VERSION, store.get("terms").map["agreed"])
        assertEquals(false, store.get("central").map["enabled"])
        assertEquals(true, store.get("starts_again").map["network"])
        assertEquals("kept", store.get("identity").map["marker"])
        assertFalse(store.get("internet").map.containsKey("invite_name:abc"))
        assertFalse(store.get("internet").map.containsKey("notified_requests"))
        assertEquals("kept", store.get("internet").map["other"])
        assertFalse(store.get("nearby").map.containsKey("met_in_nearby"))
        assertFalse(store.get("nearby").map.containsKey("pending_block_name"))
        assertFalse(store.get("nearby").map.containsKey("ask_cards"))
        assertEquals(1, store.get("nearby").map["rules"])
        assertEquals(true, store.get("nearby").map["on"])
        val settings = JSONObject(store.get("node").map["settings"] as String)
        assertEquals("My phone", settings.getString("name"))
        assertEquals("0.0.0.0:0", settings.getString("listen"))
        assertTrue(settings.getBoolean("nearby"))
        for (key in listOf("contacts", "routes", "links", "mailbox_client")) {
            assertFalse("$key is gone", settings.has(key))
        }
        assertEquals(SavedState.FORMAT, store.get("saved_state").map["format"])
    }

    @Test fun aSecondStartKeepsEverythingWrittenAfterTheReset() {
        val store = Store()
        legacy(store)
        assertTrue(SavedState.prepare(store.provider))
        store.get("chat_read").map["p:new"] = "[\"m2\"]"
        store.get("contacts").map["names"] = "{\"key\":\"New\"}"
        assertFalse(SavedState.prepare(store.provider))
        assertEquals("[\"m2\"]", store.get("chat_read").map["p:new"])
        assertEquals("{\"key\":\"New\"}", store.get("contacts").map["names"])
        assertEquals("Me", store.get("contacts").map["own_name"])
        assertEquals(Terms.VERSION, store.get("terms").map["agreed"])
        assertEquals("kept", store.get("identity").map["marker"])
        assertEquals(true, store.get("nearby").map["on"])
    }

    @Test fun aStopInTheMiddleRepeatsTheResetAndWritesTheMarkerLast() {
        val store = Store()
        legacy(store)
        // Stopped after some preferences were cleared and before the marker was written.
        store.get("chat_read").map.clear()
        store.get("chat_mutes").map.clear()
        assertTrue(SavedState.prepare(store.provider))
        for (name in listOf("chat_read", "chat_mutes", "photo_arrivals", "safety_code_marks",
            "reply_drafts", "group_actions", "secure_sessions", "app_access", "app_removals")) {
            assertTrue("$name is cleared", store.get(name).map.isEmpty())
        }
        assertEquals(SavedState.FORMAT, store.get("saved_state").map["format"])
    }

    @Test fun aNewInstallNeverShowsTheUpdateNotice() {
        val store = Store()
        assertTrue(SavedState.prepare(store.provider))
        assertFalse(SavedState.noticePending(store.provider))
        assertEquals(SavedState.FORMAT, store.get("saved_state").map["format"])
    }

    @Test fun anUpdateShowsTheNoticeUntilDismissedOrSomeoneIsAdded() {
        val store = Store()
        legacy(store)
        assertTrue(SavedState.prepare(store.provider))
        assertTrue(SavedState.noticePending(store.provider))
        // Remembered across restarts.
        assertFalse(SavedState.prepare(store.provider))
        assertTrue(SavedState.noticePending(store.provider))
        SavedState.clearNotice(store.provider)
        assertFalse(SavedState.noticePending(store.provider))
        assertFalse(SavedState.prepare(store.provider))
        assertFalse(SavedState.noticePending(store.provider))
        assertEquals(SavedState.FORMAT, store.get("saved_state").map["format"])
    }

    @Test fun cleanBreakKeepsTheKeepRunningAskedFlag() {
        // E-147: an ordinary preference, not one of the people/chats preferences, so SavedState leaves it alone.
        val store = Store()
        legacy(store)
        store.get(KeepRunningAsk.PREF).map[KeepRunningAsk.ASKED] = true
        assertTrue(SavedState.prepare(store.provider))
        assertEquals(true, store.get(KeepRunningAsk.PREF).map[KeepRunningAsk.ASKED])
    }

    @Test fun anotherMarkerNumberStartsFreshAgain() {
        val store = Store()
        legacy(store)
        store.get("saved_state").map["format"] = SavedState.FORMAT - 1
        assertTrue(SavedState.prepare(store.provider))
        assertTrue(store.get("chat_read").map.isEmpty())
        assertFalse(store.get("contacts").map.containsKey("names"))
        assertEquals(SavedState.FORMAT, store.get("saved_state").map["format"])
    }
}
